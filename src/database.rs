//! Creating, migrating, and dropping a tenant's database.

use std::sync::PoisonError;

use laravel::Result;
use laravel::config::database::{ConnectionConfig, Source};
use laravel::db::sqlx::AssertSqlSafe;
use laravel::db::{self, AnyConnection, Driver};

use crate::framework::Seeder;
use crate::tenancy::{Isolation, Tenancy, quote, tenant_url};
use crate::tenant::Entry;
use crate::testing::databases;
use crate::{framework, rows, scope};

impl Tenancy {
    /// A connection to the server at `url` that isn't to any tenant's database, for the statements
    /// that create and drop one.
    fn server(&self, url: &str, driver: Driver) -> Result<AnyConnection> {
        let database = match driver {
            Driver::Postgres => "postgres",
            // Every MySQL and MariaDB account can open `information_schema`.
            Driver::MySql | Driver::MariaDb => "information_schema",
            Driver::Sqlite => unreachable!("SQLite has no server"),
        };
        let mut server = ConnectionConfig::new(tenant_url(url, database)?);
        server.max_connections = 1;

        db::manager().connect(server)
    }

    /// In tests, drops the databases that finished test runs left behind, once.
    async fn sweep(&self, driver: Driver) -> Result<()> {
        let Some(configured) = self
            .sweep
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return Ok(());
        };
        if driver == Driver::Sqlite {
            let url = tenant_url(self.central_url()?, "tenant")?;
            let path = url.split('?').next().unwrap_or_default();
            let path = path.strip_prefix("sqlite://").unwrap_or(path);
            if let Some(directory) = laravel::config().app.base_path.join(path).parent() {
                databases::sweep_directory(directory, &configured);
            }

            return Ok(());
        }

        let server = self.server(self.central_url()?, driver)?;
        let swept = databases::sweep_server(&server, &configured).await;
        server.close().await;

        swept
    }

    /// A connection of its own to the central database, for the statements that create and drop
    /// a schema. They mustn't join a transaction the caller has open on the central connection,
    /// which the tenant's own connection couldn't see into.
    fn schemas(&self) -> Result<AnyConnection> {
        let mut central = self.shared_database()?;
        central.max_connections = 1;
        central.read = None;
        central.write = None;

        db::manager().connect(central)
    }

    /// Creates the tenant's database, or its schema. One that already exists is left as it is.
    pub(crate) async fn create_database(&self, tenant: &Entry) -> Result<()> {
        self.prepare().await?;
        let database = self.database(&tenant.key, tenant.database.as_deref())?;
        if self.isolation()? == Isolation::Rows {
            // There's nothing to create. What must be true is that row-level security applies
            // to the role the application connects as.
            return self.bound(tenant).await.map(drop);
        }
        if self.isolation()? == Isolation::Schema {
            let central = self.schemas()?;
            let swept = self
                .sweep
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            let created = async {
                if let Some(configured) = swept {
                    databases::sweep_schemas(&central, &configured).await?;
                }
                let schema = quote(&database, '"');
                let mut statements = Vec::new();
                if self.config.schema_roles {
                    // A role of the tenant's own, which owns its schema. The application's role
                    // is made a member, so its connections can become the tenant's role.
                    let exists = format!(
                        "SELECT 1 FROM pg_roles WHERE rolname = {}",
                        quote(&database, '\'')
                    );
                    if central
                        .query(AssertSqlSafe(exists))
                        .select()
                        .await?
                        .is_empty()
                    {
                        statements.push(format!("CREATE ROLE {schema} NOLOGIN"));
                    }
                    statements.push(format!("GRANT {schema} TO CURRENT_USER"));
                    statements.push(format!(
                        "CREATE SCHEMA IF NOT EXISTS {schema} AUTHORIZATION {schema}"
                    ));
                } else {
                    statements.push(format!("CREATE SCHEMA IF NOT EXISTS {schema}"));
                }
                for sql in statements {
                    central.query(AssertSqlSafe(sql)).statement().await?;
                }
                if self.config.schema_roles {
                    for extra in self.search_path()? {
                        let sql = format!("GRANT USAGE ON SCHEMA {} TO {schema}", quote(extra, '"'));
                        central
                            .query(AssertSqlSafe(sql))
                            .statement()
                            .await
                            .map_err(|error| {
                                error.context(format!(
                                    "the tenant's role couldn't be let into the schema `{extra}` of \
                                     `TENANCY_SEARCH_PATH`: your application's role must own that schema"
                                ))
                            })?;
                    }
                }

                Ok(())
            }
            .await;
            central.close().await;

            return created;
        }
        let url = self.server_url(tenant)?;
        let driver = driver_of(url)?;
        self.sweep(db::connection(&self.central.0)?.driver())
            .await?;

        let sql = match driver {
            Driver::Sqlite => {
                // SQLite creates the file when a connection that may create it first opens.
                let mut config = self.connection_config(tenant)?;
                if let Source::Url(url) = &mut config.source
                    && !url.contains("mode=")
                {
                    url.push_str(if url.contains('?') {
                        "&mode=rwc"
                    } else {
                        "?mode=rwc"
                    });
                }
                let connection = db::manager().connect(config)?;
                let created = connection.query("SELECT 1").statement().await.map(drop);
                connection.close().await;

                return created;
            }
            Driver::Postgres => format!("CREATE DATABASE {}", quote(&database, '"')),
            Driver::MySql | Driver::MariaDb => {
                format!("CREATE DATABASE IF NOT EXISTS {}", quote(&database, '`'))
            }
        };

        let server = self.server(url, driver)?;
        // PostgreSQL has no `IF NOT EXISTS` for databases, so look first.
        let created = if driver == Driver::Postgres && exists(&server, &database).await? {
            Ok(())
        } else {
            match server.query(AssertSqlSafe(sql)).statement().await {
                // Another worker may have created it since the look.
                Err(_) if driver == Driver::Postgres && exists(&server, &database).await? => Ok(()),
                created => created.map(drop),
            }
        };
        server.close().await;

        created
    }

    /// Drops the tenant's database, and closes the application's connections to it first.
    pub(crate) async fn drop_database(&self, tenant: &Entry) -> Result<()> {
        self.prepare().await?;
        let database = self.database(&tenant.key, tenant.database.as_deref())?;
        if self.isolation()? == Isolation::Rows {
            let bound = self.bound(tenant).await?;
            let deleted = scope::enter(bound, rows::delete_all()).await;
            self.disconnect(&tenant.key);

            return deleted;
        }
        self.disconnect(&tenant.key);
        if self.isolation()? == Isolation::Schema {
            let central = self.schemas()?;
            let schema = quote(&database, '"');
            let role = format!(
                "SELECT 1 FROM pg_roles WHERE rolname = {}",
                quote(&database, '\'')
            );
            let has_role = self.config.schema_roles
                && !central
                    .query(AssertSqlSafe(role))
                    .select()
                    .await?
                    .is_empty();
            let statements = if has_role {
                // As the tenant's own role, which owns the schema and everything in it, so this
                // works whether or not the application's role inherits what its roles may do.
                vec![
                    format!("SET ROLE {schema}"),
                    format!("DROP SCHEMA IF EXISTS {schema} CASCADE"),
                    // What the role was granted elsewhere goes too, or PostgreSQL keeps the role.
                    format!("DROP OWNED BY {schema}"),
                    "RESET ROLE".to_owned(),
                    format!("DROP ROLE IF EXISTS {schema}"),
                ]
            } else {
                vec![format!("DROP SCHEMA IF EXISTS {schema} CASCADE")]
            };
            let dropped = async {
                for sql in statements {
                    central.query(AssertSqlSafe(sql)).statement().await?;
                }

                Ok(())
            }
            .await;
            central.close().await;

            return dropped;
        }
        let server = self.server_url(tenant)?;
        let driver = driver_of(server)?;

        let sql = match driver {
            Driver::Sqlite => {
                let url = tenant_url(server, &database)?;
                let path = url.split('?').next().unwrap_or_default();
                let path = path.strip_prefix("sqlite://").unwrap_or(path);
                let file = laravel::config().app.base_path.join(path);
                for suffix in ["", "-journal", "-wal", "-shm"] {
                    let mut file = file.clone().into_os_string();
                    file.push(suffix);
                    match std::fs::remove_file(&file) {
                        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                            return Err(error.into());
                        }
                        _ => {}
                    }
                }

                return Ok(());
            }
            Driver::Postgres => format!(
                "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                quote(&database, '"')
            ),
            Driver::MySql | Driver::MariaDb => {
                format!("DROP DATABASE IF EXISTS {}", quote(&database, '`'))
            }
        };

        let server = self.server(server, driver)?;
        let dropped = server.query(AssertSqlSafe(sql)).statement().await.map(drop);
        server.close().await;

        dropped
    }

    /// Runs the tenant migrations that haven't run on the tenant's database yet, as the tenant, and
    /// returns how many ran.
    pub(crate) async fn migrate(
        &self,
        tenant: &Entry,
        starting: impl FnMut(&str) + Send,
    ) -> Result<usize> {
        if self.isolation()? == Isolation::Rows {
            // Tenants share the central database's tables, which your own migrations build.
            return Ok(0);
        }
        let bound = self.bound(tenant).await?;
        let connection = bound.connection.clone();
        // In a test that uses `refresh_database`, the tenant's connection is kept in one
        // transaction that never commits. On MySQL a statement that creates a table commits the
        // transaction it's in, which that connection can't survive. There, the migrations run on
        // a connection of their own, and the tables they make are there for the test's to see.
        let apart = self.testing
            && matches!(
                db::connection(&connection)?.driver(),
                Driver::MySql | Driver::MariaDb
            );

        scope::enter(bound, async {
            if !apart {
                return framework::migrate(
                    db::connection(&connection)?,
                    &self.migrations,
                    starting,
                )
                .await;
            }
            let mut config = self.connection_config(tenant)?;
            config.max_connections = 1;
            let own = db::manager().connect(config)?;
            let ran = framework::migrate(own.clone(), &self.migrations, starting).await;
            own.close().await;

            ran
        })
        .await
    }

    /// Runs `seeder`, and the seeders it calls, on the tenant's database, as the tenant.
    pub(crate) async fn seed(&self, tenant: &Entry, seeder: &'static Seeder) -> Result<()> {
        scope::enter(self.bound(tenant).await?, framework::seed(seeder)).await
    }
}

/// The driver a database URL names.
fn driver_of(url: &str) -> Result<Driver> {
    match url.split(':').next().unwrap_or_default() {
        "postgres" | "postgresql" => Ok(Driver::Postgres),
        "mysql" => Ok(Driver::MySql),
        "mariadb" => Ok(Driver::MariaDb),
        "sqlite" => Ok(Driver::Sqlite),
        scheme => Err(laravel::abort_with(
            500,
            format!("`{scheme}` isn't a database a tenant can be on"),
        )),
    }
}

async fn exists(server: &AnyConnection, database: &str) -> Result<bool> {
    let name = database.replace('\'', "''");
    let sql = format!("SELECT 1 FROM pg_database WHERE datname = '{name}'");
    let rows = server.query(AssertSqlSafe(sql)).select().await?;

    Ok(!rows.is_empty())
}

//! Creating, migrating, and dropping a tenant's database.

use std::sync::PoisonError;

use laravel::Result;
use laravel::config::database::{ConnectionConfig, Source};
use laravel::db::sqlx::AssertSqlSafe;
use laravel::db::{self, AnyConnection, Driver};

use crate::framework::Seeder;
use crate::tenancy::{Tenancy, tenant_url};
use crate::tenant::Entry;
use crate::testing::databases;
use crate::{framework, scope};

impl Tenancy {
    fn central_url(&self) -> &str {
        match &self.central.1.source {
            Source::Url(url) => url,
            _ => unreachable!(
                "the provider checks the central connection has a URL when the application boots"
            ),
        }
    }

    /// A connection to the central database's server that isn't to any tenant's database, for the
    /// statements that create and drop one.
    fn server(&self, driver: Driver) -> Result<AnyConnection> {
        let database = match driver {
            Driver::Postgres => "postgres",
            // Every MySQL and MariaDB account can open `information_schema`.
            Driver::MySql | Driver::MariaDb => "information_schema",
            Driver::Sqlite => unreachable!("SQLite has no server"),
        };
        let mut server = ConnectionConfig::new(tenant_url(self.central_url(), database)?);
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
            let url = tenant_url(self.central_url(), "tenant")?;
            let path = url.split('?').next().unwrap_or_default();
            let path = path.strip_prefix("sqlite://").unwrap_or(path);
            if let Some(directory) = laravel::config().app.base_path.join(path).parent() {
                databases::sweep_directory(directory, &configured);
            }

            return Ok(());
        }

        let server = self.server(driver)?;
        let swept = databases::sweep_server(&server, &configured).await;
        server.close().await;

        swept
    }

    /// Creates the tenant's database. A database that already exists is left as it is.
    pub(crate) async fn create_database(&self, tenant: &Entry) -> Result<()> {
        let database = self.database(&tenant.key, tenant.database.as_deref())?;
        let driver = db::connection(&self.central.0)?.driver();
        self.sweep(driver).await?;

        let sql = match driver {
            Driver::Sqlite => {
                // SQLite creates the file when a connection that may create it first opens.
                let mut config = self.connection_config(&database)?;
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

        let server = self.server(driver)?;
        // PostgreSQL has no `IF NOT EXISTS` for databases, so look first.
        let created = if driver == Driver::Postgres && exists(&server, &database).await? {
            Ok(())
        } else {
            server.query(AssertSqlSafe(sql)).statement().await.map(drop)
        };
        server.close().await;

        created
    }

    /// Drops the tenant's database, and closes the application's connections to it first.
    pub(crate) async fn drop_database(&self, tenant: &Entry) -> Result<()> {
        let database = self.database(&tenant.key, tenant.database.as_deref())?;
        let central = db::connection(&self.central.0)?;
        let driver = central.driver();
        self.disconnect(&tenant.key);

        let sql = match driver {
            Driver::Sqlite => {
                let url = tenant_url(self.central_url(), &database)?;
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

        let server = self.server(driver)?;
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
        let bound = self.bind_entry(tenant)?;
        let connection = bound.connection.clone();

        scope::enter(bound, async {
            framework::migrate(db::connection(&connection)?, &self.migrations, starting).await
        })
        .await
    }

    /// Runs `seeder`, and the seeders it calls, on the tenant's database, as the tenant.
    pub(crate) async fn seed(&self, tenant: &Entry, seeder: &'static Seeder) -> Result<()> {
        scope::enter(self.bind_entry(tenant)?, framework::seed(seeder)).await
    }
}

async fn exists(server: &AnyConnection, database: &str) -> Result<bool> {
    let name = database.replace('\'', "''");
    let sql = format!("SELECT 1 FROM pg_database WHERE datname = '{name}'");
    let rows = server.query(AssertSqlSafe(sql)).select().await?;

    Ok(!rows.is_empty())
}

fn quote(name: &str, quote: char) -> String {
    let doubled = name.replace(quote, &format!("{quote}{quote}"));

    format!("{quote}{doubled}{quote}")
}

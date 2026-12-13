//! Creating, migrating, and dropping a tenant's database.

use std::sync::PoisonError;
use std::time::Duration;

use laravel::Result;
use laravel::config::database::{ConnectionConfig, Database, Source};
use laravel::db::AssertSqlSafe;
use laravel::db::{self, Connection, DatabaseManager, Driver};

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use crate::framework::Seeder;
use crate::tenancy::{Isolation, Tenancy, quote, tenant_url};
use crate::tenant::Entry;
use crate::testing::databases;
use crate::{framework, rows, scope};

impl Tenancy {
    /// A connection to the server at `url` that isn't to any tenant's database, for the statements
    /// that create and drop one.
    fn server(&self, url: &str, driver: Driver) -> Result<Connection> {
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

    /// A connection to the server at `url`, like [`server`](Self::server), that the application's
    /// query listeners don't hear, for the statements that set a tenant's password.
    ///
    /// MySQL takes no placeholder for a password, so it's written into those statements, and a
    /// listener that logs SQL would log it. A connection of a manager of its own reports to that
    /// manager's listeners, of which there are none.
    fn unheard_server(&self, url: &str) -> Result<(DatabaseManager, Connection)> {
        let mut server = ConnectionConfig::new(tenant_url(url, "information_schema")?);
        server.max_connections = 1;
        let manager = DatabaseManager::new(&Database::default(), &laravel::config().app.base_path);
        let connection = manager.connect(server)?;

        Ok((manager, connection))
    }

    /// With `TENANCY_SCHEMA_USERS`, lets the tenant's role sign in with its password, and makes
    /// its own search path the tenant's, so a connection that resets its settings is still in the
    /// tenant's schema.
    ///
    /// The password is set every time, so it follows a new `APP_KEY`. PostgreSQL is sent a SCRAM
    /// verifier of it, never the password itself, on a connection the application's query
    /// listeners don't hear: a server that logs statements logs nothing anyone can sign in with.
    async fn let_role_sign_in(&self, tenant: &Entry, role: &str) -> Result<()> {
        let schema = quote(role, '"');
        let password = self.schema_password(role, &tenant.id)?;
        let verifier = scram_verifier(&password, laravel::str::random(16).as_bytes())?;
        let mut config = self.shared_database()?;
        config.max_connections = 1;
        config.read = None;
        config.write = None;
        let manager = DatabaseManager::new(&Database::default(), &laravel::config().app.base_path);
        let unheard = manager.connect(config)?;
        let set = async {
            for sql in [
                format!(
                    "ALTER ROLE {schema} LOGIN PASSWORD {}",
                    quote(&verifier, '\'')
                ),
                format!(
                    "ALTER ROLE {schema} SET search_path TO {}",
                    self.schema_path(role)?
                ),
            ] {
                unheard
                    .query(AssertSqlSafe(sql))
                    .statement()
                    .await
                    // The database's own error is left out: the statement carries the role's
                    // password verifier, which no log should hold.
                    .map_err(|_| {
                        laravel::Error::msg(format!(
                            "the PostgreSQL role `{role}` couldn't be let sign in: your application's role \
                             needs the right to change it, such as `CREATEROLE`. The server's error is left out because the statement carries the \
                             role's password verifier"
                        ))
                    })?;
            }

            Ok(())
        }
        .await;
        unheard.close().await;

        set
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
    pub(crate) fn schemas(&self) -> Result<Connection> {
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
        self.refuse_shared(tenant, &database).await?;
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
                    // A role of the tenant's own, which owns its schema, marked as the tenant's.
                    // The application's role is made a member, so it can make the role the
                    // schema's owner, and its connections can become the role. Made and checked
                    // under the role's lock, held until the connection closes, so another
                    // process can't drop or replace it in between.
                    lock_role(&central, &database).await?;
                    if !tenant_role(&central, &database, &tenant.id).await? {
                        statements.push(format!("CREATE ROLE {schema} NOLOGIN"));
                    }
                    statements.push(format!(
                        "COMMENT ON ROLE {schema} IS {}",
                        quote(&role_mark(&tenant.id), '\'')
                    ));
                    statements.push(format!("GRANT {schema} TO CURRENT_USER"));
                    if !self.config.schema_users {
                        // A role that signed in before the setting was turned off doesn't any more.
                        statements.push(format!("ALTER ROLE {schema} NOLOGIN PASSWORD NULL"));
                    }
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
                if self.config.schema_roles && self.config.schema_users {
                    self.let_role_sign_in(tenant, &database).await?;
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

        let user = self.database_user(url, &database)?;
        let server = self.server(url, driver)?;
        let created = async {
            // PostgreSQL has no `IF NOT EXISTS` for databases, so look first.
            if driver != Driver::Postgres || !exists(&server, &database).await? {
                match server.query(AssertSqlSafe(sql)).statement().await {
                    // Another worker may have created it since the look.
                    Err(_) if driver == Driver::Postgres && exists(&server, &database).await? => {}
                    created => {
                        created?;
                    }
                }
            }
            if let Some((user, password)) = user {
                // The password is set every time, so it follows a new `APP_KEY`.
                let (_manager, unheard) = self.unheard_server(url)?;
                let account = format!("{}@'%'", quote(&user, '\''));
                let quoted = quote(&password, '\'');
                // MySQL takes no placeholder for a password, so it's written into the statement.
                // The statement is kept out of any error, which would otherwise show it.
                for sql in [
                    format!("CREATE USER IF NOT EXISTS {account} IDENTIFIED BY {quoted}"),
                    format!("ALTER USER {account} IDENTIFIED BY {quoted}"),
                ] {
                    let set = unheard.query(AssertSqlSafe(sql)).statement().await;
                    if let Err(error) = set {
                        unheard.close().await;
                        return Err(without_password(&error, &user, &password));
                    }
                }
                unheard.close().await;
                let sql = format!(
                    "GRANT ALL PRIVILEGES ON {}.* TO {account}",
                    quote(&granted(&server, &database).await, '`')
                );
                server.query(AssertSqlSafe(sql)).statement().await?;
            }

            Ok(())
        }
        .await;
        server.close().await;

        created
    }

    /// Drops the tenant's database, and closes the application's connections to it first.
    pub(crate) async fn drop_database(&self, tenant: &Entry) -> Result<()> {
        self.prepare().await?;
        let database = self.database(&tenant.key, tenant.database.as_deref())?;
        if self.isolation()? == Isolation::Rows {
            // The work still under way finishes first. Otherwise a transaction that commits after
            // the rows are deleted would leave rows behind, which a new tenant given the key
            // would take for its own.
            self.release(&tenant.key).await?;
            let bound = self.bound(tenant).await?;
            let deleted = scope::enter(bound, rows::delete_all()).await;
            self.disconnect(&tenant.key);

            return deleted;
        }
        // An edited row mustn't get another tenant's database dropped, or your central one, or
        // a copy of it.
        self.refuse_shared(tenant, &database).await?;
        self.refuse_dropping_central(tenant, &database).await?;
        // A connection still in use would otherwise outlive the drop, and could reach a database
        // or schema made later under the same name.
        self.release(&tenant.key).await?;
        if self.isolation()? == Isolation::Schema {
            let central = self.schemas()?;
            let schema = quote(&database, '"');
            let has_role = if self.config.schema_roles {
                match lock_role(&central, &database).await {
                    Ok(()) => tenant_role(&central, &database, &tenant.id).await,
                    Err(error) => Err(error),
                }
            } else {
                Ok(false)
            };
            let has_role = match has_role {
                Ok(has_role) => has_role,
                Err(error) => {
                    central.close().await;
                    return Err(error);
                }
            };
            let statements = if has_role {
                // As the tenant's own role, which owns the schema and everything in it, so this
                // works whether or not the application's role inherits what its roles may do.
                vec![
                    // No connection signs in as the role from here on, and those that did, in
                    // other processes too, are ended before its schema goes.
                    format!("ALTER ROLE {schema} NOLOGIN"),
                    format!(
                        "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity \
                         WHERE usename = {} AND pid <> pg_backend_pid()",
                        quote(&database, '\'')
                    ),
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
                    let ending = sql.contains("pg_terminate_backend");
                    central.query(AssertSqlSafe(sql)).statement().await?;
                    if ending {
                        sessions_ended(&central, &database).await?;
                    }
                }

                Ok(())
            }
            .await;
            // Closing the connection also lets go of the role's lock.
            central.close().await;

            return dropped;
        }
        let server = self.server_url(tenant)?;
        let driver = driver_of(server)?;

        let sql = match driver {
            Driver::Sqlite => {
                let file = sqlite_file(server, &database)?;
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

        let user = self.database_user(server, &database)?;
        let server = self.server(server, driver)?;
        let dropped = async {
            server.query(AssertSqlSafe(sql)).statement().await?;
            if let Some((user, _)) = user {
                let sql = format!("DROP USER IF EXISTS {}@'%'", quote(&user, '\''));
                server.query(AssertSqlSafe(sql)).statement().await?;
            }

            Ok(())
        }
        .await;
        server.close().await;

        dropped
    }

    /// Refuses to drop a tenant's database that has a table with your tenants table's name: your
    /// central database, or a copy of it. One that doesn't exist has nothing to drop, and one that
    /// exists but can't be looked at isn't dropped.
    async fn refuse_dropping_central(&self, tenant: &Entry, database: &str) -> Result<()> {
        if self.isolation()? == Isolation::Schema {
            // Only the tenant's own schema is looked at, so the central tables beside it don't
            // count.
            let central = self.schemas()?;
            let refused = self.refuse_central(tenant, database, Some(&central)).await;
            central.close().await;

            return refused;
        }
        let server = self.server_url(tenant)?;
        let exists = match driver_of(server)? {
            Driver::Sqlite => sqlite_file(server, database)?.exists(),
            Driver::Postgres => {
                let connection = self.server(server, Driver::Postgres)?;
                let found = exists(&connection, database).await;
                connection.close().await;
                found?
            }
            driver @ (Driver::MySql | Driver::MariaDb) => {
                // Asked as the user that drops the database, not the tenant's own, which may not
                // exist yet or may see less. A database that doesn't exist has no tables.
                let connection = self.server(server, driver)?;
                let found = has_tenants_table(&connection, database, self.catalog.table).await;
                connection.close().await;
                if found? {
                    return Err(self.central_copy(tenant));
                }

                return Ok(());
            }
        };
        if !exists {
            return Ok(());
        }

        self.refuse_central(tenant, database, None).await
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

        // A new database is built from the tenant schema dump, when there is one. Only a database
        // of the tenant's own: a dump is of a whole database, which a schema can't hold.
        let dump = match self.isolation()? {
            Isolation::Database => framework::tenant_dump().await?,
            _ => None,
        };

        scope::enter(bound, async {
            if !apart {
                return framework::migrate(
                    db::connection(&connection)?,
                    &self.migrations,
                    dump.as_ref(),
                    starting,
                )
                .await;
            }
            let mut config = self.connection_config(tenant)?;
            config.max_connections = 1;
            let own = db::manager().connect(config)?;
            let ran =
                framework::migrate(own.clone(), &self.migrations, dump.as_ref(), starting).await;
            own.close().await;

            ran
        })
        .await
    }

    /// Writes the schema of the tenant's database to `path`, for new tenants' databases to be
    /// built from.
    pub(crate) async fn dump(&self, tenant: &Entry, path: &std::path::Path) -> Result<()> {
        if self.isolation()? != Isolation::Database {
            return Err(laravel::Error::msg(
                "a tenant schema dump is of a whole database, so it needs `TENANCY_ISOLATION=database`",
            ));
        }
        let bound = self.bound(tenant).await?;
        let connection = db::connection(&bound.connection)?;

        framework::dump(&connection, path).await
    }

    /// Whether the tenant's database is built: there, and every tenant migration run on it. A
    /// database that's missing, or can't be reached, isn't.
    pub(crate) async fn is_built(&self, tenant: &Entry) -> Result<bool> {
        if self.isolation()? == Isolation::Rows {
            // Tenants share the central database's tables, which your own migrations build.
            return Ok(true);
        }
        // A tenant whose database can't be reached, or checked, has nothing built to hand out.
        let Ok(bound) = self.bound(tenant).await else {
            return Ok(false);
        };
        let connection = db::connection(&bound.connection)?;

        Ok(framework::is_migrated(connection, &self.migrations)
            .await
            .unwrap_or(false))
    }

    /// Runs `seeder`, and the seeders it calls, on the tenant's database, as the tenant.
    pub(crate) async fn seed(&self, tenant: &Entry, seeder: &'static Seeder) -> Result<()> {
        scope::enter(self.bound(tenant).await?, framework::seed(seeder)).await
    }
}

/// Takes the lock every process takes before it makes, checks, changes, or drops the PostgreSQL
/// role `name`, so that what one process checked about the role is still true when it acts on
/// it. Held by `connection`'s session until it ends, so `connection` must be a pool of one.
async fn lock_role(connection: &Connection, name: &str) -> Result<()> {
    let sql = format!(
        "SELECT pg_advisory_lock(hashtext({}))::text",
        quote(&format!("tenancy: the role {name}"), '\'')
    );
    connection
        .query(AssertSqlSafe(sql))
        .select()
        .await
        .map(drop)
}

/// Waits until no session signed in as the role `name` is left, after they were told to end,
/// so nothing that signed in as the role outlives its schema.
///
/// # Errors
///
/// Returns an error when sessions are still there after ten seconds.
async fn sessions_ended(connection: &Connection, name: &str) -> Result<()> {
    let sql = format!(
        "SELECT count(*)::text FROM pg_stat_activity WHERE usename = {} AND pid <> pg_backend_pid()",
        quote(name, '\'')
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let rows = connection
            .query(AssertSqlSafe(sql.clone()))
            .select()
            .await?;
        let left = rows
            .first()
            .map(|row| row.try_get::<String>(0))
            .transpose()?;
        if left.as_deref() == Some("0") {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(laravel::Error::msg(format!(
                "connections signed in as the PostgreSQL role `{name}` were still open ten seconds after \
                 they were told to end, so the tenant's schema wasn't dropped"
            )));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// What the package writes in the comment of the PostgreSQL role it makes for the tenant whose
/// primary key is `id`, to know the role for its own later.
pub(crate) fn role_mark(id: &str) -> String {
    format!("tenancy: the role of the tenant {id}")
}

/// Whether the PostgreSQL role `name` of the tenant whose primary key is `id` exists. One that
/// does must be a role the package could have made: one that has no powers of its own and was
/// granted no other role, and that's either marked as this tenant's or, unmarked, looks like one
/// the package made before it marked its roles: it can't sign in, owns the schema named after it
/// in this database, and was granted nothing on a table or sequence outside that schema. A role
/// marked as another tenant's, as one an earlier tenant with the same key left behind would be,
/// is refused too. A tenant's connection becomes its role, its password is set, and dropping the
/// tenant drops all the role owns, so a role that's anyone else's is refused.
pub(crate) async fn tenant_role(central: &Connection, name: &str, id: &str) -> Result<bool> {
    let mark = quote(&role_mark(id), '\'');
    let marks = quote(&role_mark(""), '\'');
    let sql = format!(
        "SELECT ((rolcanlogin AND shobj_description(oid, 'pg_authid') IS DISTINCT FROM {mark}) \
         OR (starts_with(coalesce(shobj_description(oid, 'pg_authid'), ''), {marks}) \
             AND shobj_description(oid, 'pg_authid') <> {mark}) \
         OR (shobj_description(oid, 'pg_authid') IS DISTINCT FROM {mark} AND ( \
             NOT EXISTS (SELECT 1 FROM pg_namespace n \
                 WHERE n.nspname = {name} AND n.nspowner = pg_roles.oid) \
             OR EXISTS (SELECT 1 FROM pg_class c \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 CROSS JOIN LATERAL aclexplode(c.relacl) a \
                 WHERE n.nspname <> {name} AND a.grantee = pg_roles.oid))) \
         OR rolsuper OR rolcreaterole OR rolcreatedb OR rolreplication \
         OR rolbypassrls OR EXISTS (SELECT 1 FROM pg_auth_members WHERE member = pg_roles.oid))::text \
         FROM pg_roles WHERE rolname = {name}",
        name = quote(name, '\'')
    );
    let rows = central.query(AssertSqlSafe(sql)).select().await?;
    let Some(row) = rows.first() else {
        return Ok(false);
    };
    if row.try_get::<String>(0)? != "false" {
        return Err(laravel::Error::msg(format!(
            "the PostgreSQL role `{name}` already exists and isn't one the package made for this tenant: \
                 it can sign in, has powers of its own, was granted another role, or was made for \
                 another tenant, so this tenant may not become it"
        )));
    }

    Ok(true)
}

/// A SCRAM-SHA-256 verifier of `password` with `salt`, which PostgreSQL stores as the role's
/// password as it is. It can check a password, but no one can sign in with it.
fn scram_verifier(password: &str, salt: &[u8]) -> Result<String> {
    const ITERATIONS: u32 = 4096;
    let hmac = |key: &[u8], parts: &[&[u8]]| -> Result<Vec<u8>> {
        let mut mac = Hmac::<Sha256>::new_from_slice(key)
            .map_err(|error| laravel::Error::msg(error.to_string()))?;
        for part in parts {
            mac.update(part);
        }

        Ok(mac.finalize().into_bytes().to_vec())
    };

    // PBKDF2 with HMAC-SHA-256, as RFC 5802 has it.
    let mut block = hmac(password.as_bytes(), &[salt, &1u32.to_be_bytes()])?;
    let mut salted = block.clone();
    for _ in 1..ITERATIONS {
        block = hmac(password.as_bytes(), &[&block])?;
        for (byte, next) in salted.iter_mut().zip(&block) {
            *byte ^= next;
        }
    }
    let client = hmac(&salted, &[b"Client Key"])?;
    let stored = Sha256::digest(&client);
    let server = hmac(&salted, &[b"Server Key"])?;

    Ok(format!(
        "SCRAM-SHA-256${ITERATIONS}:{}${}:{}",
        base64(salt),
        base64(&stored),
        base64(&server)
    ))
}

/// `bytes` in standard base64, with padding.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::new();
    for chunk in bytes.chunks(3) {
        let triple = chunk
            .iter()
            .enumerate()
            .fold(0u32, |triple, (index, byte)| {
                triple | u32::from(*byte) << (16 - 8 * index)
            });
        for index in 0..4 {
            if index <= chunk.len() {
                encoded.push(char::from(
                    ALPHABET[(triple >> (18 - 6 * index)) as usize & 63],
                ));
            } else {
                encoded.push('=');
            }
        }
    }

    encoded
}

/// The driver a database URL names.
fn driver_of(url: &str) -> Result<Driver> {
    match url.split(':').next().unwrap_or_default() {
        "postgres" | "postgresql" => Ok(Driver::Postgres),
        "mysql" => Ok(Driver::MySql),
        "mariadb" => Ok(Driver::MariaDb),
        "sqlite" => Ok(Driver::Sqlite),
        scheme => Err(laravel::Error::msg(format!(
            "`{scheme}` isn't a database a tenant can be on"
        ))),
    }
}

/// The error a statement that set `user`'s password failed with, without the statement, which
/// holds the password. MySQL's own reason is kept, unless it quotes the password.
fn without_password(error: &laravel::Error, user: &str, password: &str) -> laravel::Error {
    let reason = error
        .chain()
        .last()
        .map(ToString::to_string)
        .filter(|reason| !reason.contains(password))
        .unwrap_or_else(|| "MySQL refused it".to_owned());

    laravel::Error::msg(format!(
        "the MySQL user `{user}` for the tenant's database couldn't be set up ({reason}): \
             your application's user needs `CREATE USER`, and the `GRANT OPTION`"
    ))
}

/// `database`'s name as a MySQL `GRANT` must write it to mean that database and no other.
///
/// MySQL reads `_` in a granted database's name as any one character, so a grant on
/// `tenant_a_b` would also cover `tenant_a1b`, another tenant's. Escaped, it covers its own. With
/// MySQL's `partial_revokes` on, names are read as they're written, and nothing is escaped.
async fn granted(server: &Connection, database: &str) -> String {
    // MariaDB has no `partial_revokes`, and always reads `_` as a wildcard.
    let literal = match server
        .query("SELECT @@GLOBAL.partial_revokes")
        .select()
        .await
    {
        Ok(rows) => rows
            .first()
            .and_then(|row| row.try_get::<i64>(0).ok())
            .is_some_and(|on| on == 1),
        Err(_) => false,
    };

    if literal {
        database.to_owned()
    } else {
        database.replace('_', "\\_")
    }
}

/// The file of the SQLite database `database` on `server`.
fn sqlite_file(server: &str, database: &str) -> Result<std::path::PathBuf> {
    let url = tenant_url(server, database)?;
    let path = url.split('?').next().unwrap_or_default();
    let path = path.strip_prefix("sqlite://").unwrap_or(path);

    Ok(laravel::config().app.base_path.join(path))
}

/// Whether the MySQL database `database`, on the server `server` is connected to, has a table
/// named `table`, as far as `server`'s user can see.
async fn has_tenants_table(server: &Connection, database: &str, table: &str) -> Result<bool> {
    let literal = |text: &str| format!("'{}'", text.replace('\\', "\\\\").replace('\'', "''"));
    let sql = format!(
        "SELECT count(*) FROM information_schema.tables WHERE table_schema = {} AND table_name = {}",
        literal(database),
        literal(table)
    );
    let rows = server.query(AssertSqlSafe(sql)).select().await?;
    let row = rows.first().ok_or_else(|| {
        laravel::Error::msg("the database's catalog gave no answer about its tables")
    })?;

    Ok(row.try_get::<i64>(0)? > 0)
}

async fn exists(server: &Connection, database: &str) -> Result<bool> {
    let name = database.replace('\'', "''");
    let sql = format!("SELECT 1 FROM pg_database WHERE datname = '{name}'");
    let rows = server.query(AssertSqlSafe(sql)).select().await?;

    Ok(!rows.is_empty())
}

#[cfg(test)]
mod tests {
    use super::{base64, scram_verifier, without_password};

    #[test]
    fn a_scram_verifier_is_the_one_postgresql_would_make() {
        // Worked out with Python's `hashlib.pbkdf2_hmac`, `hmac`, and `base64`.
        assert_eq!(
            scram_verifier("pencil", b"0123456789abcdef").unwrap(),
            "SCRAM-SHA-256$4096:MDEyMzQ1Njc4OWFiY2RlZg==$nQpbZ77WudtqufPwikHXGRt6g2QJ4zns8bZLw273DRM=:\
             jn2amWP1q1h+jgjy0YTO14S6/F02SV7taipOeB7ef20="
        );
        for (bytes, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
        ] {
            assert_eq!(base64(bytes.as_bytes()), encoded);
        }
    }

    #[test]
    fn a_failed_password_statement_doesnt_show_the_password() {
        let failed = laravel::Error::msg(
            "1064 (42000): syntax error (SQL: ALTER USER 'tenant_acme'@'%' IDENTIFIED BY 'c0ffee')",
        );

        let error = without_password(&failed, "tenant_acme", "c0ffee").to_string();

        assert!(!error.contains("c0ffee"), "{error}");
        assert!(error.contains("tenant_acme"), "{error}");
    }
}

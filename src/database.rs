//! Creating, migrating, and dropping a tenant's database.

use std::sync::PoisonError;
use std::time::Duration;

use laravel::Result;
use laravel::config::database::{ConnectionConfig, Database, Source};
use laravel::db::AssertSqlSafe;
use laravel::db::{self, Connection, DatabaseManager, Driver};

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use crate::events::{Happened, Subject};
use crate::framework::Seeder;
use crate::tenancy::{Isolation, Tenancy, quote, tenant_url};
use crate::tenant::Entry;
use crate::testing::databases;
use crate::{framework, identity, rows, scope};

/// Another participating process is building, migrating or dropping this target.
#[derive(Debug, thiserror::Error)]
#[error("the tenant database is busy with a migration or drop, retry later")]
pub struct MigrationBusy;

/// A concurrent process spawn can temporarily inherit a duplicate file descriptor.
/// Release the lock at the end of the operation even if another descriptor is still open.
pub(crate) struct MigrationLock(std::fs::File);

impl Drop for MigrationLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl Tenancy {
    // Lock the storage name even across changes of tenant, server credentials or URL spelling.
    // Separate servers with the same name contend conservatively. Never unlink the lock file:
    // an opener on the old inode could otherwise run alongside one on its replacement.
    pub(crate) async fn coordinate(
        &self,
        tenant: &Entry,
        allow_missing: bool,
    ) -> Result<Option<MigrationLock>> {
        let Some(file) = self.lock_target(tenant)? else {
            return Ok(None);
        };
        if db::connection(&scope::central_connection())?.in_transaction() {
            return Err(laravel::Error::msg(
                "coordinate tenant database work after committing the central transaction",
            ));
        }
        match (self.catalog.fresh_by_id)(tenant.id.clone()).await? {
            Some(current) if tenant.same_target(&current) && tenant.pending == current.pending => {}
            None if allow_missing => (),
            _ => {
                return Err(laravel::Error::msg(
                    "the tenant changed before its database operation started",
                ));
            }
        }
        Ok(Some(file))
    }

    // Pending handouts validate the row themselves inside the claim transaction.
    pub(crate) fn lock_target(&self, tenant: &Entry) -> Result<Option<MigrationLock>> {
        let Some(directory) = &self.migration_locks else {
            return Ok(None);
        };
        let name = self.database(tenant)?.to_ascii_lowercase();
        let file = std::fs::File::options()
            .create(true)
            .append(true)
            .open(directory.join(format!("{name}.lock")))?;
        match file.try_lock() {
            Ok(()) => (),
            Err(std::fs::TryLockError::WouldBlock) => return Err(MigrationBusy.into()),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        Ok(Some(MigrationLock(file)))
    }

    /// A connection to the server at `url` that isn't to any tenant's database, for the statements
    /// that create and drop one.
    pub(crate) fn server(&self, url: &str, driver: Driver) -> Result<Connection> {
        let database = match driver {
            Driver::Postgres => "postgres",
            // Every MySQL and MariaDB account can open `information_schema`.
            Driver::MySql | Driver::MariaDb => "information_schema",
            Driver::Sqlite => unreachable!("SQLite has no server"),
        };
        let mut server = ConnectionConfig::new(tenant_url(url, database)?);
        server.max_connections = 1;
        server.password_provider = self.password_provider_for(url)?;

        db::manager().connect(single_session(server)?)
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
        server.password_provider = self.password_provider_for(url)?;
        let manager = DatabaseManager::new(&Database::default(), &laravel::config().app.base_path);
        let connection = manager.connect(single_session(server)?)?;

        Ok((manager, connection))
    }

    /// With `TENANCY_SCHEMA_USERS`, lets the tenant's role sign in with its password, and makes
    /// its own search path the tenant's, so a connection that resets its settings is still in the
    /// tenant's schema.
    ///
    /// The password is set every time, so it follows a new `APP_KEY`. PostgreSQL is sent a SCRAM
    /// verifier of it, never the password itself, on a connection the application's query
    /// listeners don't hear: a server that logs statements logs nothing anyone can sign in with.
    async fn let_role_sign_in(
        &self,
        unheard: &Connection,
        tenant: &Entry,
        role: &str,
    ) -> Result<()> {
        let schema = quote(role, '"');
        let password = self.schema_password(role, &tenant.id)?;
        let verifier = scram_verifier(&password, laravel::str::random(16).as_bytes())?;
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
                .map_err(|_| role_password_error(role))?;
        }

        Ok(())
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
            if let Some(directory) = crate::tenancy::sqlite_path(&url).parent() {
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
        db::manager().connect(single_session(self.shared_database()?)?)
    }

    /// Creates the tenant's database, or its schema. One that already exists is left as it is.
    pub(crate) async fn create_database(&self, tenant: &Entry) -> Result<bool> {
        crate::tenant::refuse_mid_rename(tenant)?;
        self.prepare(tenant).await?;
        let database = self.database(tenant)?;
        // A tenant with a teardown never gets a database again: its teardown may have dropped it.
        crate::lifecycle::refuse_retired(self, tenant, "have its database created").await?;
        // With provisioning, a tenant's database is built by its provisioning, and by nothing
        // else until the tenant is ready. Read in the caller's central transaction when there is
        // one, as binding a tenant reads it.
        Box::pin(crate::scope::central_read(crate::provisioning::admit(
            self, tenant,
        )))
        .await??;
        if self.isolation_of(tenant)? == Isolation::Rows {
            // There's nothing to create. What must be true is that row-level security applies
            // to the role the application connects as.
            return self.bound(tenant).await.map(|_| false);
        }
        let _destination = self.lock_destination(tenant, &database).await?;
        self.refuse_shared(tenant, &database).await?;
        if self.isolation_of(tenant)? == Isolation::Schema {
            // Keep password changes on the session that holds the role lock. Its private
            // manager keeps the verifier out of application query logs.
            let central = if self.config.schema_roles && self.config.schema_users {
                private_session(self.shared_database()?)?
            } else {
                self.schemas()?
            };
            let swept = self
                .sweep_schemas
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
                        change_schema_grant(&central, &sql)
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
                    if self.mixed() {
                        crate::mixed::allow_schema_login(&central, &database).await?;
                    }
                    self.let_role_sign_in(&central, tenant, &database).await?;
                }

                self.claim(tenant, &database, false).await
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
                created?;

                return self.claim(tenant, &database, false).await;
            }
            Driver::Postgres => format!("CREATE DATABASE {}", quote(&database, '"')),
            Driver::MySql | Driver::MariaDb => {
                format!("CREATE DATABASE IF NOT EXISTS {}", quote(&database, '`'))
            }
        };

        let user = self.database_user(url, &database, &tenant.id)?;
        // A PostgreSQL role is given the database only once it's known to be the tenant's own,
        // below. A MySQL user is named after the database and nothing else, so it's made here.
        let (role, user) = match driver {
            Driver::Postgres => (user, None),
            _ => (None, user),
        };
        let server = self.server(url, driver)?;
        let created = async {
            // Whether this call made a new PostgreSQL database, copied from a template.
            let mut made = false;
            // PostgreSQL has no `IF NOT EXISTS` for databases, so look first.
            if driver != Driver::Postgres || !exists(&server, &database).await? {
                match server.query(AssertSqlSafe(sql)).statement().await {
                    // Another worker may have created it since the look.
                    Err(_) if driver == Driver::Postgres && exists(&server, &database).await? => {}
                    created => {
                        created?;
                        made = driver == Driver::Postgres;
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

            Ok(made)
        }
        .await;
        server.close().await;
        let made = created?;

        let new = self.claim(tenant, &database, made).await?;
        if let Some((role, password)) = role {
            self.give_role(tenant, url, &database, &role, &password)
                .await?;
        }

        Ok(new)
    }

    /// Creates the tenant's database, when it's missing, and runs the tenant migrations it hasn't
    /// run, then dispatches [`DatabaseCreated`](crate::events::DatabaseCreated) for a new one.
    /// Returns how many migrations ran.
    pub(crate) async fn build(&self, tenant: &Entry) -> Result<usize> {
        self.rebuild(tenant, false).await
    }

    pub(crate) async fn fresh(&self, tenant: &Entry) -> Result<usize> {
        if self.migration_locks.is_none() {
            self.drop_database(tenant).await?;
            return self.build(tenant).await;
        }
        self.rebuild(tenant, true).await
    }

    async fn rebuild(&self, tenant: &Entry, fresh: bool) -> Result<usize> {
        refuse_own_transaction(tenant)?;
        let guard = self.coordinate(tenant, false).await?;
        let dropped = if fresh {
            let subject = self.database_subject(tenant).await?;
            let existed = self.database_exists(tenant).await?;
            self.drop_only(tenant).await?;
            subject.filter(|_| existed)
        } else {
            None
        };
        let built = Box::pin(self.build_locked(tenant)).await;
        drop(guard);
        if let Some(subject) = dropped {
            crate::events::dispatch(subject, Happened::Dropped).await?;
        }
        let (ran, new, subject) = built?;
        Self::announce_migrations(ran, subject.clone()).await?;
        if new && let Some(subject) = subject {
            crate::events::dispatch(subject, Happened::Created).await?;
        }
        Ok(ran)
    }

    async fn build_locked(&self, tenant: &Entry) -> Result<(usize, bool, Option<Subject>)> {
        // Read before anything is built, and kept for both events: a listener of
        // `DatabaseMigrated` may hand a pending tenant out, and a database built for the pool
        // stays the pool's to announce.
        let subject = self.database_subject(tenant).await?;
        // On SQLite, a database is made or claimed only for a tenant that's committed: inside a
        // central transaction, or from work that can't see the tenant's row, such as another
        // tenant's inside the transaction that creates it, only a database that's already the
        // tenant's own is migrated.
        let new = if self.on_sqlite(tenant)?
            && (subject.is_none() || db::connection(&scope::central_connection())?.in_transaction())
        {
            self.confirm_owned_on_sqlite(tenant).await?;
            false
        } else {
            self.create_database(tenant).await?
        };
        // Admitted again once the database is made. A provisioning cancelled, and its database
        // dropped, while this was on its way to making it would otherwise have it made again.
        // What this call made is dropped again only when its own run was cancelled, and announced
        // neither way: a provisioning that became ready meanwhile, or that can't be read, keeps
        // its database.
        let admitted = Box::pin(crate::scope::central_read(crate::provisioning::admit(
            self, tenant,
        )))
        .await
        .and_then(|admitted| admitted);
        if let Err(refused) = admitted {
            if new
                && crate::provisioning::is_cancelled_run(tenant).await
                && let Err(error) = self.drop_only(tenant).await
            {
                laravel::report(error);
            }

            return Err(refused);
        }
        crate::provisioning::own_database(self, tenant, new).await?;
        let ran = Box::pin(self.migrate_only(tenant, |_| {})).await?;
        Ok((ran, new, subject))
    }

    /// With `TENANCY_DATABASE_USERS` on PostgreSQL, makes the tenant's own role, lets it sign in,
    /// and gives it the tenant's database: the right to connect to it, and to make and own what's
    /// in it. What your application's role owns in the database, as in one made before the
    /// setting was turned on, is handed to the tenant's role, but for the record of whose the
    /// database is, which the tenant's role can't read or change.
    ///
    /// The role has no powers of its own, and may connect to no other tenant's database: each
    /// tenant's database is closed to everyone but its own role and your application's.
    async fn give_role(
        &self,
        tenant: &Entry,
        url: &str,
        database: &str,
        role: &str,
        password: &str,
    ) -> Result<()> {
        let quoted = quote(role, '"');
        let mut config = ConnectionConfig::new(tenant_url(url, "postgres")?);
        config.password_provider = self.password_provider_for(url)?;
        let server = private_session(config)?;
        let given = async {
            let version = server
                .query("SELECT current_setting('server_version_num')")
                .select()
                .await?;
            let version: u32 = version
                .first()
                .map(|row| row.try_get::<String>(0))
                .transpose()?
                .and_then(|version| version.parse().ok())
                .unwrap_or_default();
            if version < 150_000 {
                // Before 15, every role may create in every database's `public` schema, the
                // central database's included.
                return Err(laravel::Error::msg(
                    "`TENANCY_DATABASE_USERS` on PostgreSQL needs PostgreSQL 15 or later: before 15, \
                     every role may create objects in the `public` schema of every database, your \
                     central database's included",
                ));
            }
            // A server upgraded from an earlier PostgreSQL, or a dump of one restored, keeps
            // letting every role create in the `public` schema of the databases it had. A
            // tenant's role may connect to those, the central database among them.
            let central = db::connection(&self.central.0)?;
            for (connection, which) in [(&server, "the server's `postgres` database"), (&central, "your central database")] {
                if connection.driver() == Driver::Postgres
                    && open_to_everyone(connection).await?
                {
                    return Err(laravel::Error::msg(format!(
                        "every role may create objects in the `public` schema of {which}, so a \
                         tenant's own role could too. Run `REVOKE CREATE ON SCHEMA public FROM \
                         PUBLIC` there, as PostgreSQL 15 and later do for new databases"
                    )));
                }
            }
            // Made and checked under the role's lock, held until the connection closes, so another
            // process can't drop or replace it in between.
            lock_role(&server, role).await?;
            let mut statements = Vec::new();
            if !tenant_role(&server, role, &tenant.id).await? {
                statements.push(format!("CREATE ROLE {quoted} NOLOGIN"));
            }
            statements.extend([
                format!(
                    "COMMENT ON ROLE {quoted} IS {}",
                    quote(&role_mark(&tenant.id), '\'')
                ),
                // So your application's role can hand the role what it owns, and can reach the
                // tenant's tables if the setting is turned off again.
                format!("GRANT {quoted} TO CURRENT_USER"),
                format!("REVOKE ALL ON DATABASE {} FROM PUBLIC", quote(database, '"')),
                format!(
                    "GRANT CONNECT, TEMPORARY, CREATE ON DATABASE {} TO {quoted}",
                    quote(database, '"')
                ),
            ]);
            for sql in statements {
                server.query(AssertSqlSafe(sql)).statement().await?;
            }
            // PostgreSQL only warns when your application's role may not take a right away or
            // give it, as when it doesn't own the database, so what the statements did is checked.
            let sql = format!(
                "SELECT (NOT has_database_privilege('public', {name}, 'CONNECT') \
                 AND has_database_privilege({role}, {name}, 'CONNECT') \
                 AND has_database_privilege({role}, {name}, 'CREATE'))::text",
                name = quote(database, '\''),
                role = quote(role, '\''),
            );
            let closed: Option<String> = server.query(AssertSqlSafe(sql)).scalar().await?;
            if closed.as_deref() != Some("true") {
                return Err(laravel::Error::msg(format!(
                    "the database `{database}` couldn't be closed to every role but the tenant's \
                     own and your application's: your application's role must own the database"
                )));
            }
            Self::set_role_password(&server, role, password).await
        }
        .await;
        server.close().await;
        given?;

        // Inside the tenant's database, as your application's role.
        let (inside, _) = self.identity_connection(tenant, database)?;
        let sql = format!(
            "DO $tenancy$ DECLARE r record; me oid := (SELECT oid FROM pg_roles WHERE rolname = current_user); \
             BEGIN \
             EXECUTE format('GRANT USAGE, CREATE ON SCHEMA public TO %I', {role}); \
             FOR r IN SELECT n.nspname FROM pg_namespace n WHERE n.nspowner = me \
                 AND n.nspname NOT IN ('pg_catalog', 'information_schema', 'public') \
                 AND n.nspname NOT LIKE 'pg\\_%' LOOP \
                 EXECUTE format('ALTER SCHEMA %I OWNER TO %I', r.nspname, {role}); END LOOP; \
             FOR r IN SELECT c.oid::regclass AS name, c.relkind FROM pg_class c \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE c.relowner = me AND c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S') \
                 AND n.nspname NOT IN ('pg_catalog', 'information_schema') \
                 AND n.nspname NOT LIKE 'pg\\_%' AND c.relname <> {identity} \
                 AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass \
                     AND d.objid = c.oid AND d.deptype IN ('a', 'i')) LOOP \
                 EXECUTE format('ALTER %s %s OWNER TO %I', CASE r.relkind WHEN 'S' THEN 'SEQUENCE' \
                     WHEN 'v' THEN 'VIEW' WHEN 'm' THEN 'MATERIALIZED VIEW' \
                     WHEN 'f' THEN 'FOREIGN TABLE' ELSE 'TABLE' END, r.name, {role}); END LOOP; \
             FOR r IN SELECT p.oid::regprocedure AS name FROM pg_proc p \
                 JOIN pg_namespace n ON n.oid = p.pronamespace WHERE p.proowner = me \
                 AND n.nspname NOT IN ('pg_catalog', 'information_schema') \
                 AND n.nspname NOT LIKE 'pg\\_%' LOOP \
                 EXECUTE format('ALTER ROUTINE %s OWNER TO %I', r.name, {role}); END LOOP; \
             FOR r IN SELECT t.oid::regtype AS name FROM pg_type t \
                 JOIN pg_namespace n ON n.oid = t.typnamespace WHERE t.typowner = me \
                 AND t.typtype IN ('e', 'd', 'r') \
                 AND n.nspname NOT IN ('pg_catalog', 'information_schema') \
                 AND n.nspname NOT LIKE 'pg\\_%' LOOP \
                 EXECUTE format('ALTER TYPE %s OWNER TO %I', r.name, {role}); END LOOP; \
             END $tenancy$",
            role = quote(role, '\''),
            identity = quote(identity::TABLE, '\''),
        );
        let handed = inside.query(AssertSqlSafe(sql)).statement().await.map(drop);
        inside.close().await;

        handed
    }

    /// Lets the PostgreSQL role sign in with `password`. PostgreSQL is sent a SCRAM verifier of it,
    /// never the password itself, on a connection the application's query listeners don't hear.
    async fn set_role_password(unheard: &Connection, role: &str, password: &str) -> Result<()> {
        let verifier = scram_verifier(password, laravel::str::random(16).as_bytes())?;
        let sql = format!(
            "ALTER ROLE {} LOGIN NOINHERIT PASSWORD {}",
            quote(role, '"'),
            quote(&verifier, '\'')
        );
        unheard
            .query(AssertSqlSafe(sql))
            .statement()
            .await
            .map(drop)
            .map_err(|_| role_password_error(role))
    }

    /// Drops the tenant's database, and closes the application's connections to it first.
    pub(crate) async fn drop_database(&self, tenant: &Entry) -> Result<()> {
        let subject = self.database_subject(tenant).await?;

        let guard = self.coordinate(tenant, true).await?;
        self.drop_database_then(tenant, subject, guard).await?
    }

    /// What the events about the tenant's database are about, read from the central database's
    /// writer before the database changes, and before the tenant's row may be deleted. `None` in
    /// `rows` isolation, where there's no database of the tenant's own, and for a tenant whose row
    /// is gone.
    pub(crate) async fn database_subject(&self, tenant: &Entry) -> Result<Option<Subject>> {
        if self.isolation_of(tenant)? == Isolation::Rows {
            return Ok(None);
        }

        crate::events::subject(self, tenant).await
    }

    /// Drops the tenant's database, then dispatches [`DatabaseDropped`](crate::events::DatabaseDropped)
    /// about `subject`, when there was a database to drop. The outer error means the database
    /// wasn't dropped; the inner one, that it was, and a listener of `DatabaseDropped` failed.
    pub(crate) async fn drop_database_then(
        &self,
        tenant: &Entry,
        subject: Option<Subject>,
        guard: Option<MigrationLock>,
    ) -> Result<Result<()>> {
        let existed = match &subject {
            Some(_) => self.database_exists(tenant).await?,
            None => false,
        };
        self.drop_only(tenant).await?;

        drop(guard);
        Ok(match subject {
            Some(subject) if existed => crate::events::dispatch(subject, Happened::Dropped).await,
            _ => Ok(()),
        })
    }

    /// Makes sure the tenant's database, which the server's catalog doesn't list, is really gone.
    /// MySQL leaves a database the central account has no privilege on out of its catalog, so
    /// a missing entry there isn't proof: asking for the database itself is, as MySQL says it's
    /// unknown only to an account that could see it.
    ///
    /// # Errors
    ///
    /// Returns an error when the database is there after all, or its absence can't be shown.
    pub(crate) async fn confirm_absent(&self, tenant: &Entry) -> Result<()> {
        if self.isolation_of(tenant)? != Isolation::Database {
            return Ok(());
        }
        let server = self.server_url(tenant)?;
        let driver = driver_of(server)?;
        if !matches!(driver, Driver::MySql | Driver::MariaDb) {
            return Ok(());
        }
        let database = self.database(tenant)?;
        let connection = self.server(server, driver)?;
        let asked = connection
            .query(AssertSqlSafe(format!(
                "SHOW CREATE DATABASE {}",
                quote(&database, '`')
            )))
            .select()
            .await;
        connection.close().await;
        match asked {
            Err(error) if is_unknown_database(&error) => Ok(()),
            Ok(_) => Err(laravel::Error::msg(format!(
                "the database `{database}` of the tenant `{}` is there, though the server's \
                 catalog doesn't list it to the central account",
                tenant.key
            ))),
            Err(error) => Err(error.context(format!(
                "that the database `{database}` of the tenant `{}` is gone couldn't be shown: \
                 the central account may have no privileges on it",
                tenant.key
            ))),
        }
    }

    /// Whether the tenant's database or schema is there, or for SQLite its file: the target a
    /// teardown drops.
    pub(crate) async fn target_exists(&self, tenant: &Entry) -> Result<bool> {
        self.database_exists(tenant).await
    }

    /// Whether something of the tenant's name outlived its database: a SQLite journal or
    /// write-ahead file, or a PostgreSQL role or MySQL user named for it. A teardown that never
    /// saw the database to be the tenant's doesn't take these for the tenant's own.
    pub(crate) async fn has_residue(&self, tenant: &Entry) -> Result<bool> {
        let database = self.database(tenant)?;
        match self.isolation_of(tenant)? {
            Isolation::Rows => Ok(false),
            Isolation::Schema => {
                if !self.config.schema_roles {
                    return Ok(false);
                }
                let central = self.schemas()?;
                let found = role_exists(&central, &database).await;
                central.close().await;

                found
            }
            Isolation::Database => {
                let server = self.server_url(tenant)?;
                let driver = driver_of(server)?;
                if driver == Driver::Sqlite {
                    let file = sqlite_file(server, &database)?;
                    for suffix in ["-journal", "-wal", "-shm"] {
                        let mut file = file.clone().into_os_string();
                        file.push(suffix);
                        match std::fs::symlink_metadata(&file) {
                            Ok(_) => return Ok(true),
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                            Err(error) => return Err(error.into()),
                        }
                    }

                    return Ok(false);
                }
                let Some((user, _)) = self.database_user(server, &database, &tenant.id)? else {
                    return Ok(false);
                };
                let connection = self.server(server, driver)?;
                let found = if driver == Driver::Postgres {
                    role_exists(&connection, &user).await
                } else {
                    mysql_user_exists(&connection, &user).await
                };
                connection.close().await;

                found
            }
        }
    }

    /// Drops the tenant's database or schema, and its accounts, for its teardown, which has
    /// already closed the tenant and seen its database to be its own. A role of the tenant's
    /// is dropped only when it's marked as this tenant's exactly.
    pub(crate) async fn drop_for_teardown(
        &self,
        tenant: &Entry,
        effects: Effects<'_>,
    ) -> Result<()> {
        let database = self.database(tenant)?;
        let role = match self.isolation_of(tenant)? {
            Isolation::Schema if self.config.schema_roles => {
                Some((self.schemas()?, database.clone()))
            }
            Isolation::Database => {
                let server = self.server_url(tenant)?;
                let driver = driver_of(server)?;
                match self.database_user(server, &database, &tenant.id)? {
                    Some((user, _)) if driver == Driver::Postgres => {
                        Some((self.server(server, driver)?, user))
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some((connection, role)) = role {
            let marked = marked_role(&connection, &role, &tenant.id).await;
            connection.close().await;
            if marked? == Some(false) {
                return Err(laravel::Error::msg(format!(
                    "the PostgreSQL role `{role}` of the tenant `{}` isn't marked as this \
                     tenant's, so its teardown left the account for you to check",
                    tenant.key
                )));
            }
        }

        self.drop_checked(tenant, Some(effects)).await
    }

    async fn drop_only(&self, tenant: &Entry) -> Result<()> {
        self.drop_checked(tenant, None).await
    }

    async fn drop_checked(&self, tenant: &Entry, effects: Option<Effects<'_>>) -> Result<()> {
        let teardown = effects.is_some();
        // Before each statement or file removal that changes something: a teardown renews its
        // hold, and stops if another worker took it over meanwhile.
        let before = async || match &effects {
            Some(effects) => effects.guard.before_effect().await,
            None => Ok(()),
        };
        let gone = async || match &effects {
            Some(effects) => effects.guard.target_gone().await,
            None => Ok(()),
        };
        // A teardown that saw its database gone already cleans up only what's left beside it.
        let accounts_only = effects
            .as_ref()
            .is_some_and(|effects| effects.accounts_only);
        crate::tenant::refuse_mid_rename(tenant)?;
        self.prepare(tenant).await?;
        // A tenant with a teardown is the teardown's to drop: an ordinary drop would leave it
        // without the record of how far it got.
        if !teardown {
            crate::lifecycle::admit(self, tenant)
                .await
                .map_err(|error| {
                    error.context(format!(
                        "the tenant `{}` is being torn down: `tenants:prune` finishes that",
                        tenant.key
                    ))
                })?;
        }
        crate::provisioning::refuse_drop(self, tenant).await?;
        let database = self.database(tenant)?;
        let isolation = self.isolation_of(tenant)?;
        // The drop waits for every piece of bound work, including one between attempts of
        // a query. Work asking for its own drop would be waiting for itself.
        if scope::runs_as(&tenant.key) {
            return Err(laravel::Error::msg(format!(
                "the tenant `{}` can't be deleted from its own work: delete it from central work, \
                 such as a central request, a job that isn't `TenantAware`, or a command",
                tenant.key
            )));
        }
        // No new work binds to the tenant until the drop is over, so nothing starts writing
        // while its data goes.
        let _mark = self.mark_dropping(&tenant.key);
        if isolation == Isolation::Rows {
            // The work still under way finishes first. Otherwise a transaction that commits after
            // the rows are deleted would leave rows behind, which a new tenant given the key
            // would take for its own.
            self.release(&tenant.key).await?;
            let bound = self.bound_to_drop(tenant).await?;
            let deleted = scope::enter(bound, rows::delete_all()).await;
            // The pool opened to delete the rows is closed the same way, once that's done.
            self.release(&tenant.key).await?;

            return deleted;
        }
        // An edited row mustn't get another tenant's database dropped, or your central one, or
        // a copy of it.
        let _destination = self.lock_destination(tenant, &database).await?;
        self.refuse_shared_on_drop(tenant, &database).await?;
        self.refuse_dropping_central(tenant, &database).await?;
        // A connection still in use would otherwise outlive the drop, and could reach a database
        // or schema made later under the same name.
        self.release(&tenant.key).await?;
        if self.isolation_of(tenant)? == Isolation::Schema {
            let central = self.schemas()?;
            let schema = quote(&database, '"');
            let has_role = if self.config.schema_roles {
                match lock_role(&central, &database).await {
                    Ok(()) => {
                        let unmarked = if teardown {
                            refuse_unmarked(&central, &database, &tenant.key, &tenant.id).await
                        } else {
                            Ok(())
                        };
                        match unmarked {
                            Ok(()) => tenant_role(&central, &database, &tenant.id).await,
                            Err(error) => Err(error),
                        }
                    }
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
            let mut statements = Vec::new();
            if has_role {
                // As the tenant's own role, which owns the schema and everything in it, so this
                // works whether or not the application's role inherits what its roles may do.
                // No connection signs in as the role from here on, and those that did, in other
                // processes too, are ended before its schema goes.
                statements.push(format!("ALTER ROLE {schema} NOLOGIN"));
                statements.push(format!(
                    "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity \
                     WHERE usename = {} AND pid <> pg_backend_pid()",
                    quote(&database, '\'')
                ));
                statements.push(format!("SET ROLE {schema}"));
                if !accounts_only {
                    statements.push(format!("DROP SCHEMA IF EXISTS {schema} CASCADE"));
                }
                // What the role was granted elsewhere goes too, or PostgreSQL keeps the role.
                statements.push(format!("DROP OWNED BY {schema}"));
                statements.push("RESET ROLE".to_owned());
                statements.push(format!("DROP ROLE IF EXISTS {schema}"));
            } else if !accounts_only {
                statements.push(format!("DROP SCHEMA IF EXISTS {schema} CASCADE"));
            }
            let dropped = async {
                for sql in statements {
                    let ending = sql.starts_with("SELECT count(pg_terminate_backend(");
                    let switching = sql.starts_with("SET ROLE") || sql == "RESET ROLE";
                    if sql.starts_with("DROP OWNED") && teardown {
                        // Only what the teardown made goes: a role that owns anything else is
                        // left for you to look at.
                        refuse_other_ownership(&central, &database, &tenant.key).await?;
                    }
                    if !switching {
                        before().await?;
                    }
                    central
                        .query(AssertSqlSafe(sql.as_str()))
                        .statement()
                        .await?;
                    if sql.starts_with("DROP SCHEMA") {
                        gone().await?;
                    }
                    if ending {
                        sessions_ended(&central, &database).await?;
                        // Still signed in as the application. DROP OWNED as the tenant can't
                        // revoke the grants we made on central and the extension schemas.
                        for revoke in schema_revocations(&central, &database).await? {
                            before().await?;
                            change_schema_grant(&central, &revoke).await?;
                        }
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
                    if accounts_only && suffix.is_empty() {
                        continue;
                    }
                    let mut file = file.clone().into_os_string();
                    file.push(suffix);
                    if !std::path::Path::new(&file).exists() {
                        continue;
                    }
                    before().await?;
                    match std::fs::remove_file(&file) {
                        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                            return Err(error.into());
                        }
                        _ => {}
                    }
                    if suffix.is_empty() {
                        gone().await?;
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

        let user = self.database_user(server, &database, &tenant.id)?;
        let server = self.server(server, driver)?;
        let dropped = async {
            if driver == Driver::Postgres {
                // The tenant's role goes with its database, if it's the tenant's: one that's
                // anyone else's keeps the database from being dropped.
                let role = match &user {
                    Some((role, _)) => {
                        lock_role(&server, role).await?;
                        if teardown {
                            refuse_unmarked(&server, role, &tenant.key, &tenant.id).await?;
                        }
                        tenant_role(&server, role, &tenant.id)
                            .await?
                            .then_some(role)
                    }
                    None => None,
                };
                if !accounts_only {
                    before().await?;
                    server.query(AssertSqlSafe(sql)).statement().await?;
                    gone().await?;
                }
                if let Some(role) = role {
                    let quoted = quote(role, '"');
                    for sql in [
                        format!("ALTER ROLE {quoted} NOLOGIN"),
                        format!(
                            "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity \
                             WHERE usename = {} AND pid <> pg_backend_pid()",
                            quote(role, '\'')
                        ),
                    ] {
                        before().await?;
                        server.query(AssertSqlSafe(sql)).statement().await?;
                    }
                    sessions_ended(&server, role).await?;
                    if teardown {
                        refuse_other_ownership(&server, role, &tenant.key).await?;
                    }
                    // What the role was granted elsewhere goes too, or PostgreSQL keeps the role.
                    for sql in [
                        format!("DROP OWNED BY {quoted}"),
                        format!("DROP ROLE IF EXISTS {quoted}"),
                    ] {
                        before().await?;
                        server.query(AssertSqlSafe(sql)).statement().await?;
                    }
                }

                return Ok(());
            }
            // The tenant's user first, while its database is still there to say whose it is: a
            // user found without its database is nothing anyone saw to be the tenant's.
            // On a resumed teardown with the database gone, the user was dropped before it was:
            // one of its name there now was made since, so it's left, and finishing stops on it.
            if let Some((user, _)) = user.filter(|_| !accounts_only) {
                if teardown {
                    refuse_wider_grants(&server, &user, &database, &tenant.key).await?;
                }
                let sql = format!("DROP USER IF EXISTS {}@'%'", quote(&user, '\''));
                before().await?;
                server.query(AssertSqlSafe(sql)).statement().await?;
            }
            if !accounts_only {
                before().await?;
                server.query(AssertSqlSafe(sql)).statement().await?;
                gone().await?;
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
        if self.isolation_of(tenant)? == Isolation::Schema {
            // Only the tenant's own schema is looked at, so the central tables beside it don't
            // count.
            let central = self.schemas()?;
            let refused = async {
                self.refuse_central(tenant, database, Some(&central))
                    .await?;
                schema_exists(&central, database).await
            }
            .await;
            central.close().await;
            if !refused? {
                return Ok(());
            }

            return self.confirm_droppable(tenant, database).await;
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
                let found = async {
                    let central =
                        has_tenants_table(&connection, database, self.catalog.table).await?;
                    let exists = mysql_exists(&connection, database).await?;

                    Ok::<_, laravel::Error>((central, exists))
                }
                .await;
                connection.close().await;
                let (central, exists) = found?;
                if central {
                    return Err(self.central_copy(tenant));
                }
                if !exists {
                    return Ok(());
                }

                return self.confirm_droppable(tenant, database).await;
            }
        };
        if !exists {
            return Ok(());
        }

        self.refuse_central(tenant, database, None).await?;
        // A database that isn't the tenant's own, as one a deleted tenant with the key left
        // behind, isn't dropped for it.
        self.confirm_droppable(tenant, database).await
    }

    /// Runs the tenant migrations that haven't run on the tenant's database yet, as the tenant, and
    /// returns how many ran.
    pub(crate) async fn migrate(
        &self,
        tenant: &Entry,
        starting: impl FnMut(&str) + Send,
    ) -> Result<usize> {
        refuse_own_transaction(tenant)?;
        let guard = self.coordinate(tenant, false).await?;
        let subject = self.database_subject(tenant).await?;
        let ran = self.migrate_only(tenant, starting).await?;
        drop(guard);
        Self::announce_migrations(ran, subject).await?;
        Ok(ran)
    }

    /// Whether the central database is SQLite, with tenants that have databases of their own.
    fn on_sqlite(&self, tenant: &Entry) -> Result<bool> {
        if self.isolation_of(tenant)? == Isolation::Rows {
            return Ok(false);
        }

        Ok(db::connection(&scope::central_connection())?.driver() == Driver::Sqlite)
    }

    /// On a central SQLite database, refuses a tenant whose database isn't already its own,
    /// marked with its primary key, rather than create or claim one, while the tenant may not be
    /// committed. The database would outlive a rollback, and SQLite gives a rolled-back row's
    /// primary key to the next row, so the next tenant would be given this database and whatever
    /// was written to it.
    async fn confirm_owned_on_sqlite(&self, tenant: &Entry) -> Result<()> {
        let database = self.database(tenant)?;
        // Looked for before it's opened, which would make an empty file.
        let owned = self.database_exists(tenant).await?
            && self.confirm(tenant, &database, None).await.is_ok();
        if owned {
            return Ok(());
        }

        Err(laravel::Error::msg(format!(
            "the database of the tenant `{}` can't be created until the tenant is committed to the \
             central SQLite database, and not inside a transaction on it: a rollback would give the \
             tenant's primary key, and this database, to the next tenant. Create it once the \
             transaction that creates the tenant commits",
            tenant.key
        )))
    }

    /// Announce completed migrations after releasing the target lock.
    async fn announce_migrations(ran: usize, subject: Option<Subject>) -> Result<()> {
        if ran > 0
            && let Some(subject) = subject
        {
            crate::events::dispatch(subject, Happened::Migrated(ran)).await?;
        }

        Ok(())
    }

    async fn migrate_only(
        &self,
        tenant: &Entry,
        starting: impl FnMut(&str) + Send,
    ) -> Result<usize> {
        if self.isolation_of(tenant)? == Isolation::Rows {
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
        let dump = match self.isolation_of(tenant)? {
            Isolation::Database => framework::tenant_dump().await?,
            _ => None,
        };

        scope::enter(bound, async {
            if !apart {
                let pool = db::connection(&connection)?;
                self.load_dump(tenant, &pool, dump.as_ref()).await?;
                return framework::migrate(pool, &self.migrations, starting).await;
            }
            let database = self.database(tenant)?;
            let mut config = self.pool_config(tenant, &database)?;
            config.max_connections = 1;
            let own = db::manager().connect(config)?;
            let ran = async {
                self.load_dump(tenant, &own, dump.as_ref()).await?;
                framework::migrate(own.clone(), &self.migrations, starting).await
            }
            .await;
            own.close().await;

            ran
        })
        .await
    }

    /// Builds the tenant's database from `dump`, when there is one and no migration has run on
    /// the database yet.
    ///
    /// The dump may make a table with the identity table's name, from the database it was taken
    /// from, so the identity table is taken away while it loads, and written again after. Work
    /// that starts as the tenant meanwhile finds no identity, and is refused.
    async fn load_dump(
        &self,
        tenant: &Entry,
        connection: &Connection,
        dump: Option<&framework::SchemaFile>,
    ) -> Result<()> {
        let Some(dump) = dump else {
            return Ok(());
        };
        if framework::has_run(connection.clone(), &self.migrations).await? {
            return Ok(());
        }
        let database = self.database(tenant)?;
        let (own, place) = self.identity_connection(tenant, &database)?;
        let loaded = async {
            identity::remove(&own, place).await?;
            let loaded = framework::load_schema(connection.clone(), &self.migrations, dump).await;
            // Written again whether or not the load worked, so the database stays the tenant's.
            identity::remove(&own, place).await?;
            identity::write(&own, place, &tenant.id).await?;

            loaded
        }
        .await;
        own.close().await;

        loaded
    }

    /// Writes the schema of the tenant's database to `path`, for new tenants' databases to be
    /// built from.
    pub(crate) async fn dump(&self, tenant: &Entry, path: &std::path::Path) -> Result<()> {
        if self.isolation_of(tenant)? != Isolation::Database {
            return Err(laravel::Error::msg(
                "a tenant schema dump is of a whole database, so choose a tenant with its own database (`TENANCY_ISOLATION=database`)",
            ));
        }
        let bound = self.bound(tenant).await?;
        if self.config.database_users && driver_of(self.server_url(tenant)?)? == Driver::Postgres {
            // `pg_dump` locks every table it dumps, and the tenant's own role may not lock the
            // record of whose the database is, so it's dumped as your application's role.
            let database = self.database(tenant)?;
            // The dump tool opens its own connections and asks for each password. It
            // doesn't hold a role lock or change the database.
            let connection = db::manager().connect(self.identity_config(tenant, &database)?)?;
            let dumped = framework::dump(&connection, path).await;
            connection.close().await;
            drop(bound);

            return dumped;
        }
        let connection = db::connection(&bound.connection)?;

        scope::enter(bound, framework::dump(&connection, path)).await
    }

    /// Whether the tenant's database is built: there, and every tenant migration run on it. A
    /// database that's missing, or can't be reached, isn't.
    pub(crate) async fn is_built(&self, tenant: &Entry) -> Result<bool> {
        self.is_built_with(tenant, false).await
    }

    /// As [`is_built`](Self::is_built), with the tenant's pool checked afresh even when it's
    /// warm, for handing a pending tenant out: a warm pool says where the tenant was a moment
    /// ago, not that the database there is still its own.
    pub(crate) async fn is_built_checked(&self, tenant: &Entry) -> Result<bool> {
        self.is_built_with(tenant, true).await
    }

    async fn is_built_with(&self, tenant: &Entry, fresh: bool) -> Result<bool> {
        if self.isolation_of(tenant)? == Isolation::Rows {
            // Tenants share the central database's tables, which your own migrations build.
            return Ok(true);
        }
        // A database that isn't there isn't built. One that is there but can't be reached or
        // checked is an error, never "not built": provisioning would take that as leave to skip
        // the tenant's synced copies, and leave a detached record in a tenant about to open.
        if !self.database_exists(tenant).await? {
            return Ok(false);
        }
        let bound = if fresh {
            self.bound_checked(tenant).await?
        } else {
            self.bound(tenant).await?
        };
        let connection = db::connection(&bound.connection)?;

        scope::enter(bound, framework::is_migrated(connection, &self.migrations)).await
    }

    /// Whether the tenant's database or schema is there, asked of its server rather than by
    /// connecting to it, which for SQLite would make it.
    async fn database_exists(&self, tenant: &Entry) -> Result<bool> {
        let database = self.database(tenant)?;
        if self.isolation_of(tenant)? == Isolation::Schema {
            let central = self.schemas()?;
            let found = schema_exists(&central, &database).await;
            central.close().await;

            return found;
        }
        let server = self.server_url(tenant)?;
        match driver_of(server)? {
            Driver::Sqlite => Ok(sqlite_file(server, &database)?.exists()),
            Driver::Postgres => {
                let connection = self.server(server, Driver::Postgres)?;
                let found = exists(&connection, &database).await;
                connection.close().await;

                found
            }
            driver @ (Driver::MySql | Driver::MariaDb) => {
                let connection = self.server(server, driver)?;
                let found = mysql_exists(&connection, &database).await;
                connection.close().await;

                found
            }
        }
    }

    /// Runs `seeder`, and the seeders it calls, on the tenant's database, as the tenant.
    pub(crate) async fn seed(&self, tenant: &Entry, seeder: &'static Seeder) -> Result<()> {
        scope::enter(self.bound(tenant).await?, framework::seed(seeder)).await
    }
}

/// What a teardown asks of a drop: whether the database is gone already, so only what's left
/// beside it is removed, and the hold it renews before each change.
pub(crate) struct Effects<'a> {
    pub accounts_only: bool,
    pub guard: &'a dyn EffectGuard,
}

/// Called around each statement or file removal of a teardown's drop.
pub(crate) trait EffectGuard: Sync {
    /// Renews the teardown's hold, or returns an error when it was lost.
    fn before_effect(&self) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + '_>>;

    /// Records that the database, schema or file itself is gone, the moment it is, so a retry
    /// never drops one found under its name later.
    fn target_gone(&self) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + '_>>;
}

/// Refuses to drop the PostgreSQL role `role` while it owns anything in `connection`'s database
/// or across the server, other than what a teardown has dropped by now: `DROP OWNED` would take
/// that with it.
async fn refuse_other_ownership(connection: &Connection, role: &str, key: &str) -> Result<()> {
    let sql = format!(
        "SELECT count(*)::text FROM pg_shdepend d JOIN pg_roles r ON r.oid = d.refobjid \
         WHERE r.rolname = {} AND d.deptype = 'o' \
         AND d.dbid IN (0, (SELECT oid FROM pg_database WHERE datname = current_database()))",
        quote(role, '\'')
    );
    let owned: Option<String> = connection.query(AssertSqlSafe(sql)).scalar().await?;
    if owned.as_deref().unwrap_or("0") != "0" {
        return Err(laravel::Error::msg(format!(
            "the PostgreSQL role `{role}` of the tenant `{key}` owns something its teardown \
             didn't make, so the account was left for you to check: reassign or drop what it \
             owns, then take the teardown up again"
        )));
    }

    Ok(())
}

/// Whether every role may create objects in the `public` schema of `connection`'s database.
async fn open_to_everyone(connection: &Connection) -> Result<bool> {
    let open: Option<String> = connection
        .query(
            "SELECT (to_regnamespace('public') IS NOT NULL \
             AND has_schema_privilege('public', 'public', 'CREATE'))::text",
        )
        .scalar()
        .await?;

    Ok(open.as_deref() == Some("true"))
}

/// Different roles' grants rewrite the same PostgreSQL catalog row. Take turns only for
/// the statement that changes it, on the dedicated session that already holds the role lock.
/// The two-key lock is separate from both the role and destination locks.
pub(crate) async fn change_schema_grant(central: &Connection, sql: &str) -> Result<()> {
    central
        .transaction(async |tx| {
            tx.query("SELECT pg_catalog.pg_advisory_xact_lock(pg_catalog.hashtext('tenancy: schema grants'), 0)::text")
                .select()
                .await?;
            tx.query(AssertSqlSafe(sql)).statement().await?;
            Ok(())
        })
        .await
}

/// The grants we can take back, even if the search path and login settings have changed.
/// Leave other owners' grants alone. PostgreSQL will refuse to drop a role that still has any.
async fn schema_revocations(central: &Connection, role: &str) -> Result<Vec<String>> {
    let grants = central
        .query(
            "WITH tenant AS (SELECT oid FROM pg_catalog.pg_roles WHERE rolname = $1)
             SELECT true, d.datname::text FROM pg_catalog.pg_database d
             CROSS JOIN LATERAL pg_catalog.aclexplode(d.datacl) a
             WHERE d.datname = current_database() AND a.grantee = (SELECT oid FROM tenant)
                 AND a.privilege_type = 'CONNECT' AND pg_catalog.pg_has_role(a.grantor, 'USAGE')
             UNION ALL
             SELECT false, n.nspname::text FROM pg_catalog.pg_namespace n
             CROSS JOIN LATERAL pg_catalog.aclexplode(n.nspacl) a
             WHERE n.nspowner <> (SELECT oid FROM tenant) AND a.grantee = (SELECT oid FROM tenant)
                 AND a.privilege_type = 'USAGE' AND pg_catalog.pg_has_role(a.grantor, 'USAGE')",
        )
        .bind(role.to_owned())
        .select()
        .await?;
    let role = quote(role, '"');
    grants
        .iter()
        .map(|row| {
            let privilege = if row.try_get::<bool>(0)? {
                "CONNECT ON DATABASE"
            } else {
                "USAGE ON SCHEMA"
            };
            let name = quote(&row.try_get::<String>(1)?, '"');
            Ok(format!("REVOKE {privilege} {name} FROM {role}"))
        })
        .collect()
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
                 they were told to end, so dropping the tenant stopped there"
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

/// Refuses work on the tenant's database from inside a transaction on the tenant's own
/// connection, even from code in it that has moved to another connection: migrations run there
/// would commit or roll back with that transaction, after the event said they ran.
fn refuse_own_transaction(tenant: &Entry) -> Result<()> {
    if let Some(held) = scope::held_tenant()
        && scope::same_id(&tenant.id, &held.id, held.ulid)
        && db::connection(&held.connection)?.in_transaction()
    {
        return Err(laravel::Error::msg(format!(
            "the tenant `{}` can't be migrated inside a transaction on its own database: migrate \
             it before the transaction begins, or after it ends",
            tenant.key
        )));
    }

    Ok(())
}

/// The driver a database URL names.
pub(crate) fn driver_of(url: &str) -> Result<Driver> {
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

impl Tenancy {
    /// Whether the tenant's database is a SQLite file that isn't there. Connecting to it would
    /// make it, so what only looks first asks this.
    pub(crate) fn sqlite_file_missing(&self, tenant: &Entry, database: &str) -> Result<bool> {
        if self.isolation_of(tenant)? == Isolation::Schema {
            return Ok(false);
        }
        let server = self.server_url(tenant)?;

        Ok(driver_of(server)? == Driver::Sqlite && !sqlite_file(server, database)?.exists())
    }
}

/// The file of the SQLite database `database` on `server`.
fn sqlite_file(server: &str, database: &str) -> Result<std::path::PathBuf> {
    Ok(crate::tenancy::sqlite_path(&tenant_url(server, database)?))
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

async fn schema_exists(central: &Connection, schema: &str) -> Result<bool> {
    let sql = format!(
        "SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = {}",
        quote(schema, '\'')
    );
    let rows = central.query(AssertSqlSafe(sql)).select().await?;

    Ok(!rows.is_empty())
}

async fn role_exists(connection: &Connection, role: &str) -> Result<bool> {
    let sql = format!(
        "SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = {}",
        quote(role, '\'')
    );
    let rows = connection.query(AssertSqlSafe(sql)).select().await?;

    Ok(!rows.is_empty())
}

/// Whether the PostgreSQL role `role` is marked as the tenant `id`'s exactly: `None` when
/// there's no such role.
/// Refuses, under the role's lock, a teardown of a tenant whose role is there but no longer
/// marked as this tenant's exactly: the mark seen before the lock was waited for may have gone.
async fn refuse_unmarked(connection: &Connection, role: &str, key: &str, id: &str) -> Result<()> {
    if marked_role(connection, role, id).await? == Some(false) {
        return Err(laravel::Error::msg(format!(
            "the PostgreSQL role `{role}` of the tenant `{key}` isn't marked as this tenant's, so \
             its teardown left the account for you to check"
        )));
    }

    Ok(())
}

async fn marked_role(connection: &Connection, role: &str, id: &str) -> Result<Option<bool>> {
    let sql = format!(
        "SELECT (shobj_description(oid, 'pg_authid') IS NOT DISTINCT FROM {})::text \
         FROM pg_catalog.pg_roles WHERE rolname = {}",
        quote(&role_mark(id), '\''),
        quote(role, '\'')
    );
    let rows = connection.query(AssertSqlSafe(sql)).select().await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };

    Ok(Some(row.try_get::<String>(0)? == "true"))
}

/// Refuses to drop a MySQL user its teardown didn't only make: one granted anything beyond its
/// tenant's database (another database, a table, a routine, a role, or a server-wide privilege)
/// is someone's account too, and is left for them to check.
async fn refuse_wider_grants(
    server: &Connection,
    user: &str,
    database: &str,
    key: &str,
) -> Result<()> {
    if !mysql_user_exists(server, user).await? {
        return Ok(());
    }
    let sql = format!("SHOW GRANTS FOR {}@'%'", quote(user, '\''));
    let rows = server
        .query(AssertSqlSafe(sql))
        .select()
        .await
        .map_err(|error| {
            error.context(format!(
                "the teardown of `{key}` couldn't read what the MySQL user `{user}` was granted, \
                 so nothing was dropped: grant the central account SELECT on the `mysql` schema"
            ))
        })?;
    // Only the spelling the package grants with: with `_` escaped where the server reads it as
    // a wildcard, so a grant spelled the other way, which may cover other databases, isn't ours.
    let own = format!("{}.*", quote(&granted(server, database).await, '`'));
    let mut wider = Vec::new();
    for row in &rows {
        let grant = row.try_get::<String>(0)?;
        let allowed = grant
            .strip_prefix("GRANT ")
            .and_then(|rest| rest.split_once(" ON "))
            .and_then(|(privileges, rest)| {
                let (object, _) = rest.split_once(" TO ")?;
                Some((privileges, object))
            })
            .is_some_and(|(privileges, object)| {
                (privileges == "USAGE" && object == "*.*") || object == own
            });
        if !allowed {
            wider.push(grant);
        }
    }
    if !wider.is_empty() {
        return Err(laravel::Error::msg(format!(
            "the MySQL user `{user}` of the tenant `{key}` was granted more than its database \
             ({}), so the account was left for you to check: revoke those grants or drop the \
             user, then take the teardown up again",
            wider.join("; ")
        )));
    }

    Ok(())
}

async fn mysql_user_exists(server: &Connection, user: &str) -> Result<bool> {
    let sql = format!(
        "SELECT 1 FROM mysql.user WHERE user = {} AND host = '%'",
        quote(user, '\'')
    );
    let rows = server.query(AssertSqlSafe(sql)).select().await?;

    Ok(!rows.is_empty())
}

/// Whether MySQL's error says the database is unknown (error 1049), which it says only to an
/// account that would see the database if it were there.
fn is_unknown_database(error: &laravel::Error) -> bool {
    // By its error number, not its text, which names the database and so may hold any digits.
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<laravel::db::DatabaseError>())
        .filter_map(laravel::db::DatabaseError::as_server_error)
        .any(|server| server.mysql_errno == Some(1049))
}

async fn mysql_exists(server: &Connection, database: &str) -> Result<bool> {
    let sql = format!(
        "SELECT 1 FROM information_schema.schemata WHERE schema_name = {}",
        quote(database, '\'')
    );
    let rows = server.query(AssertSqlSafe(sql)).select().await?;

    Ok(!rows.is_empty())
}

async fn exists(server: &Connection, database: &str) -> Result<bool> {
    let name = database.replace('\'', "''");
    let sql = format!("SELECT 1 FROM pg_database WHERE datname = '{name}'");
    let rows = server.query(AssertSqlSafe(sql)).select().await?;

    Ok(!rows.is_empty())
}

/// The server error could include the statement and its password verifier.
fn role_password_error(role: &str) -> laravel::Error {
    laravel::Error::msg(format!(
        "the PostgreSQL role `{role}` couldn't be let sign in: your application's role needs \
         the right to change it, such as `CREATEROLE`. The server's error is left out because \
         the statement carries the role's password verifier"
    ))
}

/// The session that locks and changes a login role must also keep its verifier private.
fn private_session(config: ConnectionConfig) -> Result<Connection> {
    let manager = DatabaseManager::new(&Database::default(), &laravel::config().app.base_path);
    manager.connect(single_session(config)?)
}

/// Keep a sequence of administrative statements on one physical session. A new session would
/// have lost the advisory lock and any SET ROLE. It could also repeat a DROP whose reply was
/// lost after the server committed it. Some statements cannot run inside a transaction.
///
/// Laravel calls the password provider before opening each physical connection, including when
/// it replaces a pool for a retry. Only the first open may proceed, even with a static login.
pub(crate) fn single_session(mut config: ConnectionConfig) -> Result<ConnectionConfig> {
    use std::sync::atomic::{AtomicBool, Ordering};

    let Source::Url(url) = &config.source else {
        return Err(laravel::Error::msg(
            "tenant administration needs a database URL",
        ));
    };
    if url.starts_with("sqlite:") {
        return Ok(config);
    }
    let parsed = url::Url::parse(url)?;
    let mut password = crate::tenancy::percent_decoded(parsed.password().unwrap_or_default());
    if matches!(parsed.scheme(), "postgres" | "postgresql") {
        for (key, value) in parsed.query_pairs() {
            if key == "password" {
                password = value.into_owned();
            }
        }
    }
    let provider = config.password_provider.take();
    let opened = AtomicBool::new(false);
    config.max_connections = 1;
    config.read = None;
    config.write = None;
    config.idle_timeout = None;
    config.max_lifetime = None;
    Ok(config.password_provider(move |request| {
        let replaced = opened.swap(true, Ordering::SeqCst);
        let provider = provider.clone();
        let password = password.clone();
        async move {
            if replaced {
                return Err(laravel::Error::msg(
                    "the database session was lost during tenant administration, so the operation stopped",
                ));
            }
            match provider {
                Some(provider) => provider.password(request).await,
                None => Ok(password),
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn a_duplicate_descriptor_cannot_keep_a_completed_migration_busy() -> std::io::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let guard = super::MigrationLock(file.reopen()?);
        guard.0.try_lock()?;
        let inherited = guard.0.try_clone()?;
        let next = file.reopen()?;
        assert!(matches!(
            next.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        drop(guard);
        next.try_lock()?;
        drop(inherited);
        Ok(())
    }

    use super::{base64, is_unknown_database, scram_verifier, without_password};

    #[test]
    fn an_access_denied_error_naming_a_database_with_1049_in_it_isnt_taken_for_absence() {
        let denied = laravel::Error::msg(
            "1044 (42000): Access denied for user 'app'@'%' to database 'tenant_1049'",
        );
        assert!(!is_unknown_database(&denied));
        let worded = laravel::Error::msg("1049 (42000): Unknown database 'tenant_acme'");
        assert!(
            !is_unknown_database(&worded),
            "only the server's error number counts"
        );
    }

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

//! Which tenant a database belongs to, recorded inside the database itself.
//!
//! A tenant's database is found by its name, and a name can be given to a new tenant: a tenant
//! whose row was deleted without its database being dropped leaves the database behind, and the
//! next tenant given the same key would be handed the old tenant's data. So each tenant's
//! database, or schema, holds the primary key of the tenant it was made for, which no later
//! tenant has, and a tenant runs on it, migrates it, or drops it only when that's its own.

use laravel::Result;
use laravel::config::database::{ConnectionConfig, Source};
use laravel::db::{self, AssertSqlSafe, Connection, Driver};

use crate::tenancy::{Isolation, Tenancy, quote, tenant_url};
use crate::tenant::Entry;

/// The table that holds the primary key of the tenant a database belongs to.
pub(crate) const TABLE: &str = "tenancy_identity";

/// What a database says about whose it is.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Identity {
    /// It belongs to the tenant with this primary key.
    Of(String),
    /// It says nothing, and holds no table: it's new, or was never finished.
    Empty,
    /// It says nothing, and holds tables: it was made before identities were recorded, or by
    /// something other than the package.
    Unmarked,
}

/// Where the identity table is: the connection's own database, or a schema named outright.
#[derive(Clone, Copy)]
pub(crate) enum Place<'a> {
    Current,
    Schema(&'a str),
}

impl Place<'_> {
    fn table(self, driver: Driver) -> String {
        match (self, driver) {
            (Place::Schema(schema), _) => format!("{}.{TABLE}", quote(schema, '"')),
            (Place::Current, Driver::MySql | Driver::MariaDb) => quote(TABLE, '`'),
            // Named outright, never found through the search path: a tenant's own PostgreSQL role
            // may make schemas in its database, and one named after your application's role
            // would come first on its search path, with a record the tenant wrote.
            (Place::Current, Driver::Postgres) => format!("public.{}", quote(TABLE, '"')),
            (Place::Current, Driver::Sqlite) => quote(TABLE, '"'),
        }
    }

    /// The PostgreSQL schemas that count as the database's own.
    fn schemas(self) -> String {
        match self {
            Place::Schema(schema) => format!("= {}", quote(schema, '\'')),
            Place::Current => "NOT IN ('pg_catalog', 'information_schema') \
                 AND n.nspname NOT LIKE 'pg\\_%'"
                .to_owned(),
        }
    }
}

/// How many tables `connection`'s database, or the schema, holds: the identity table, if `marker`,
/// or every other table and view.
async fn count(connection: &Connection, place: Place<'_>, marker: bool) -> Result<i64> {
    let table = quote(TABLE, '\'');
    let comparison = if marker { "=" } else { "<>" };
    let sql = match connection.driver() {
        Driver::Postgres => {
            let schemas = match (place, marker) {
                // The identity table is in the database's `public` schema.
                (Place::Current, true) => "= 'public'".to_owned(),
                _ => place.schemas(),
            };
            format!(
                "SELECT count(*) FROM pg_catalog.pg_class AS c \
                 JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace \
                 WHERE c.relname {comparison} {table} AND c.relkind IN ('r', 'p', 'v', 'm', 'f') \
                 AND n.nspname {schemas}"
            )
        }
        Driver::MySql | Driver::MariaDb => format!(
            "SELECT count(*) FROM information_schema.tables \
             WHERE table_schema = DATABASE() AND table_name {comparison} {table}"
        ),
        Driver::Sqlite => format!(
            "SELECT count(*) FROM sqlite_master WHERE type IN ('table', 'view') \
             AND name {comparison} {table} AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'"
        ),
    };
    let rows = connection
        .query(AssertSqlSafe(sql))
        .use_write_connection()
        .select()
        .await?;
    let row = rows.first().ok_or_else(|| {
        laravel::Error::msg("the database's catalog gave no answer about its tables")
    })?;

    row.try_get::<i64>(0)
}

/// Reads whose `connection`'s database, or the schema, is.
pub(crate) async fn read(connection: &Connection, place: Place<'_>) -> Result<Identity> {
    if count(connection, place, true).await? > 0 {
        let sql = format!("SELECT tenant_id FROM {}", place.table(connection.driver()));
        let rows = connection
            .query(AssertSqlSafe(sql))
            .use_write_connection()
            .select()
            .await?;
        let mut ids = rows
            .iter()
            .map(|row| row.try_get::<String>(0))
            .collect::<Result<Vec<_>>>()?;
        // Two `create_database` calls at once can each write the same tenant's row.
        ids.sort_unstable();
        ids.dedup();
        match ids.as_slice() {
            [id] => return Ok(Identity::Of(id.clone())),
            // A table made by a run that stopped before it wrote the row.
            [] => {}
            _ => {
                return Err(laravel::Error::msg(format!(
                    "the database's `{TABLE}` table names more than one tenant"
                )));
            }
        }
    }
    if count(connection, place, false).await? == 0 {
        return Ok(Identity::Empty);
    }

    Ok(Identity::Unmarked)
}

/// Makes the identity table, if it isn't there yet, and gives its name.
async fn table(connection: &Connection, place: Place<'_>) -> Result<String> {
    let table = place.table(connection.driver());
    let made = connection
        .query(AssertSqlSafe(format!(
            "CREATE TABLE IF NOT EXISTS {table} (tenant_id varchar(255) NOT NULL)"
        )))
        .statement()
        .await;
    // PostgreSQL can refuse a `CREATE TABLE IF NOT EXISTS` that races another for the same name.
    if made.is_err() && count(connection, place, true).await? == 0 {
        made?;
    }

    Ok(table)
}

/// The placeholder for one bound value. Raw SQL isn't translated between databases, and
/// PostgreSQL numbers its placeholders.
fn placeholder(connection: &Connection) -> &'static str {
    match connection.driver() {
        Driver::Postgres => "$1",
        _ => "?",
    }
}

/// Records that `connection`'s database, or the schema, belongs to the tenant whose primary key
/// is `id`, in place of whoever it was recorded for.
pub(crate) async fn write(connection: &Connection, place: Place<'_>, id: &str) -> Result<()> {
    let table = table(connection, place).await?;
    let placeholder = placeholder(connection);
    connection
        .transaction(async |transaction| {
            transaction
                .query(AssertSqlSafe(format!("DELETE FROM {table}")))
                .statement()
                .await?;
            transaction
                .query(AssertSqlSafe(format!(
                    "INSERT INTO {table} (tenant_id) VALUES ({placeholder})"
                )))
                .bind(id.to_owned())
                .statement()
                .await?;

            Ok::<_, laravel::Error>(())
        })
        .await
}

/// Records that `connection`'s database, or the schema, which was found recorded for nobody,
/// belongs to the tenant whose primary key is `id`, unless another tenant recorded it as its own
/// since. Returns whether it's the tenant's.
///
/// Two claims at once each add their row and then read the table. Whichever reads second sees
/// both rows, and takes its own back out, so only one of them is ever told the database is its
/// own, whatever order the statements run in.
async fn add(connection: &Connection, place: Place<'_>, id: &str) -> Result<bool> {
    let table = table(connection, place).await?;
    let placeholder = placeholder(connection);
    connection
        .query(AssertSqlSafe(format!(
            "INSERT INTO {table} (tenant_id) VALUES ({placeholder})"
        )))
        .bind(id.to_owned())
        .statement()
        .await?;
    let rows = connection
        .query(AssertSqlSafe(format!("SELECT tenant_id FROM {table}")))
        .use_write_connection()
        .select()
        .await?;
    let ids = rows
        .iter()
        .map(|row| row.try_get::<String>(0))
        .collect::<Result<Vec<_>>>()?;
    if ids.iter().all(|found| found == id) {
        return Ok(true);
    }
    connection
        .query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE tenant_id = {placeholder}"
        )))
        .bind(id.to_owned())
        .statement()
        .await?;

    Ok(false)
}

/// Removes the identity table, before a schema dump is loaded into the database: the dump may
/// make a table of the same name.
pub(crate) async fn remove(connection: &Connection, place: Place<'_>) -> Result<()> {
    let sql = format!("DROP TABLE IF EXISTS {}", place.table(connection.driver()));
    connection
        .query(AssertSqlSafe(sql))
        .statement()
        .await
        .map(drop)
}

impl Tenancy {
    /// Check the owner on the socket that will run the query. Laravel can replace a lost
    /// connection and retry without running the application's before-query hooks again.
    pub(crate) fn pool_config(&self, tenant: &Entry, database: &str) -> Result<ConnectionConfig> {
        let mut config = self.connection_config(tenant)?;
        let driver = crate::database::driver_of(self.server_url(tenant)?)?;
        // SQL run at connection time takes no bindings. Hex keeps arbitrary text keys out of
        // the SQL and compares them byte for byte, including trailing spaces on MySQL.
        let hex = |text: &str| {
            text.as_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let (column, id) = if tenant.ulid {
            ("lower(tenant_id)", hex(&tenant.id.to_ascii_lowercase()))
        } else {
            ("tenant_id", hex(&tenant.id))
        };
        if driver == Driver::Sqlite {
            // Another process can replace the file while this pool is idle. SQLite takes
            // the first row of a scalar subquery, so let a temporary NOT NULL constraint reject a missing or mismatched owner.
            return Ok(config
                .initialize("CREATE TEMP TABLE tenancy_owner (ours INTEGER NOT NULL)")
                .initialize(AssertSqlSafe(format!(
                    "INSERT INTO temp.tenancy_owner SELECT NULLIF(MIN(CAST({column} AS BLOB) IS X'{id}'), 0) FROM main.{TABLE}"
                )))
                .initialize("DROP TABLE temp.tenancy_owner"));
        }
        let isolation = self.isolation_of(tenant)?;
        let valid = match isolation {
            Isolation::Rows => {
                let table = quote(self.catalog.table, '"');
                let primary = quote(self.catalog.primary_key, '"');
                let key = quote(&tenant.key, '\'');
                // A refresh_database test creates the tenant in an uncommitted transaction
                // that its separate pool can't see.
                let owner = if self.testing && crate::framework::refreshing_database() {
                    "true".to_owned()
                } else {
                    format!(
                        "(SELECT count(*) = 1 AND bool_and(convert_to({column}, 'UTF8') = decode('{id}', 'hex')) \
                             FROM (SELECT {primary}::text AS tenant_id FROM {table} WHERE {route}::text = {key}) t)",
                        route = quote(self.catalog.route_key, '"')
                    )
                };
                format!(
                    "({owner}) AND EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = current_user \
                         AND NOT rolsuper AND NOT rolbypassrls)"
                )
            }
            Isolation::Database if matches!(driver, Driver::MySql | Driver::MariaDb) => {
                format!("(SELECT MIN(CAST({column} AS BINARY) <=> X'{id}') FROM {TABLE})")
            }
            Isolation::Database | Isolation::Schema => {
                let login = if isolation == Isolation::Schema {
                    self.config.schema_roles && self.config.schema_users
                } else {
                    self.config.database_users
                };
                if login {
                    // A tenant's own login needn't be able to read the application's marker.
                    let mark = hex(&crate::database::role_mark(&tenant.id));
                    let role = quote(database, '\'');
                    format!(
                        "EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = current_user \
                        AND rolname = {role} AND convert_to(pg_catalog.shobj_description(oid, 'pg_authid'), 'UTF8') = decode('{mark}', 'hex'))"
                    )
                } else {
                    let place = if isolation == Isolation::Schema {
                        Place::Schema(database)
                    } else {
                        Place::Current
                    };
                    let table = place.table(driver);
                    format!(
                        "(SELECT bool_and(pg_catalog.convert_to({column}, 'UTF8') IS NOT DISTINCT FROM pg_catalog.decode('{id}', 'hex')) FROM {table})"
                    )
                }
            }
        };
        // A scalar subquery with two rows is an error on both servers, even when MySQL
        // is running without strict mode. An empty marker must fail too.
        let check = format!("SELECT (SELECT 1 UNION ALL SELECT 1 WHERE ({valid}) IS NOT TRUE)");
        config = config.initialize(AssertSqlSafe(check));
        if isolation == Isolation::Schema && self.config.schema_roles && !self.config.schema_users {
            // Read the marker as the application, before SET ROLE.
            let last = config.init_sql.len() - 1;
            config.init_sql.swap(last - 1, last);
        }
        Ok(config)
    }

    /// A connection of its own to the tenant's database as the package's own account, never the
    /// tenant's, for reading and writing whose it is. With `schema` isolation, a connection to
    /// the central database, where the tenant's schema is, with where the table is.
    pub(crate) fn identity_connection<'a>(
        &self,
        tenant: &Entry,
        database: &'a str,
    ) -> Result<(Connection, Place<'a>)> {
        if self.isolation_of(tenant)? == Isolation::Schema {
            return Ok((self.schemas()?, Place::Schema(database)));
        }
        let config = self.identity_config(tenant, database)?;
        Ok((
            db::manager().connect(crate::database::single_session(config)?)?,
            Place::Current,
        ))
    }

    /// The application's account on the tenant's database, also used by pg_dump.
    pub(crate) fn identity_config(
        &self,
        tenant: &Entry,
        database: &str,
    ) -> Result<ConnectionConfig> {
        let mut config = self.shared_database()?;
        config.max_connections = 1;
        config.read = None;
        config.write = None;
        let server = self.server_url(tenant)?;
        config.password_provider = self.password_provider_for(server)?;
        config.source = Source::Url(tenant_url(server, database)?);

        Ok(config)
    }

    /// Records that the tenant's database is its own, as `create_database` does: a database that
    /// holds nothing yet becomes the tenant's, and one that's the tenant's already stays so.
    ///
    /// # Errors
    ///
    /// Returns an error for a database that's another tenant's, or that holds tables without
    /// saying whose it is: a database a deleted tenant left behind would otherwise be handed to
    /// the next tenant given its key.
    ///
    /// A database this very call made, `made`, is the tenant's whatever it holds: PostgreSQL copies
    /// a new database from a template, which may hold tables of its own, such as PostGIS's.
    ///
    /// Returns whether the database became the tenant's in this call: a new one.
    pub(crate) async fn claim(&self, tenant: &Entry, database: &str, made: bool) -> Result<bool> {
        let (connection, place) = self.identity_connection(tenant, database)?;
        let claimed = async {
            match read(&connection, place).await? {
                Identity::Of(id) if crate::scope::same_id(&id, &tenant.id, tenant.ulid) => {
                    Ok(false)
                }
                Identity::Empty => self.add(tenant, database, &connection, place).await,
                Identity::Unmarked if made => self.add(tenant, database, &connection, place).await,
                found => Err(self.not_its_own(tenant, database, &found)),
            }
        }
        .await;
        connection.close().await;

        claimed
    }

    /// Adds the tenant's record to a database found recorded for nobody, as [`add`] does, or
    /// refuses it when another tenant got there first.
    async fn add(
        &self,
        tenant: &Entry,
        database: &str,
        connection: &Connection,
        place: Place<'_>,
    ) -> Result<bool> {
        if add(connection, place, &tenant.id).await? {
            return Ok(true);
        }
        let found = read(connection, place).await?;

        Err(self.not_its_own(tenant, database, &found))
    }

    /// Records that the tenant's existing database is its own, whatever it holds, unless it's
    /// another tenant's. Returns whether it wasn't recorded already.
    ///
    /// # Errors
    ///
    /// Returns an error for a database that belongs to another tenant.
    pub(crate) async fn adopt(&self, tenant: &Entry) -> Result<bool> {
        self.prepare(tenant).await?;
        // A torn-down tenant's database is never marked as its own: its teardown drops only a
        // marked one, and refused this one.
        crate::lifecycle::refuse_retired(self, tenant, "have its database adopted").await?;
        if self.isolation_of(tenant)? == Isolation::Rows {
            return Ok(false);
        }
        let database = self.database(tenant)?;
        // An edited row mustn't get another tenant's database, or the central one, adopted.
        let _destination = self.lock_destination(tenant, &database).await?;
        self.refuse_shared(tenant, &database).await?;
        self.refuse_central(tenant, &database, None).await?;
        let (connection, place) = self.identity_connection(tenant, &database)?;
        let adopted = async {
            match read(&connection, place).await? {
                Identity::Of(id) if crate::scope::same_id(&id, &tenant.id, tenant.ulid) => {
                    Ok(false)
                }
                Identity::Of(id) => Err(self.not_its_own(tenant, &database, &Identity::Of(id))),
                Identity::Empty | Identity::Unmarked => {
                    write(&connection, place, &tenant.id).await.map(|()| true)
                }
            }
        }
        .await;
        connection.close().await;
        if adopted.is_ok() {
            // Its pool may have been refused for want of a record, and is checked again.
            self.disconnect(&tenant.key);
        }

        adopted
    }

    /// Refuses a tenant whose database isn't recorded as its own, before it runs. `pool` is the
    /// tenant's open pool, read in a context of its own, or else a connection is made for it.
    ///
    /// # Errors
    ///
    /// Returns an error for a database that's another tenant's, or doesn't say whose it is.
    pub(crate) async fn confirm(
        &self,
        tenant: &Entry,
        database: &str,
        pool: Option<&Connection>,
    ) -> Result<()> {
        let found = match pool {
            // A PostgreSQL role of the tenant's own can't read the record, which belongs to your
            // application's role, so it's read as that role.
            Some(pool)
                if self.isolation_of(tenant)? == Isolation::Database
                    && !(self.config.database_users && pool.driver() == Driver::Postgres) =>
            {
                let check = crate::scope::inspecting(pool.name(), read(pool, Place::Current));
                match laravel::context::Context::current() {
                    Some(context) => Box::pin(crate::framework::fresh(&context).scope(check)).await,
                    None => check.await,
                }
            }
            _ => {
                let (connection, place) = self.identity_connection(tenant, database)?;
                let found = read(&connection, place).await;
                connection.close().await;
                found
            }
        };
        let found = found.map_err(|error| {
            error.context(format!(
                "the database of the tenant `{}` couldn't be checked, so the tenant can't run",
                tenant.key
            ))
        })?;
        match found {
            Identity::Of(id) if crate::scope::same_id(&id, &tenant.id, tenant.ulid) => Ok(()),
            found => Err(self.not_its_own(tenant, database, &found)),
        }
    }

    /// Whether the tenant's database, or schema, holds no table but the record of whose it is.
    pub(crate) async fn holds_only_its_identity(&self, tenant: &Entry) -> Result<bool> {
        let database = self.database(tenant)?;
        let (connection, place) = self.identity_connection(tenant, &database)?;
        let held = count(&connection, place, false).await;
        connection.close().await;

        Ok(held? == 0)
    }

    /// Refuses to drop the tenant's database unless it's the tenant's own, or holds nothing.
    ///
    /// # Errors
    ///
    /// Returns an error for a database that's another tenant's, or holds tables without saying
    /// whose it is.
    pub(crate) async fn confirm_droppable(&self, tenant: &Entry, database: &str) -> Result<()> {
        let (connection, place) = self.identity_connection(tenant, database)?;
        let found = read(&connection, place).await;
        connection.close().await;
        match found.map_err(|error| {
            error.context(format!(
                "the database of the tenant `{}` couldn't be checked, so it wasn't dropped",
                tenant.key
            ))
        })? {
            Identity::Of(id) if crate::scope::same_id(&id, &tenant.id, tenant.ulid) => Ok(()),
            Identity::Empty => Ok(()),
            found => Err(self.not_its_own(tenant, database, &found)),
        }
    }

    fn not_its_own(&self, tenant: &Entry, database: &str, found: &Identity) -> laravel::Error {
        let key = &tenant.key;
        laravel::Error::msg(match found {
            Identity::Of(_) => format!(
                "the database `{database}` belongs to another tenant, not to the tenant `{key}`, \
                 so the tenant can't use it. A tenant that was deleted without its database being \
                 dropped leaves it behind: drop it, or give this tenant another database"
            ),
            Identity::Empty => format!(
                "the database `{database}` of the tenant `{key}` doesn't say whose it is, so the \
                 tenant can't use it: run `create_database()` for the tenant"
            ),
            Identity::Unmarked => format!(
                "the database `{database}` holds tables but doesn't say which tenant it belongs \
                 to, so the tenant `{key}` can't use it. It may be another tenant's, left behind \
                 when that tenant was deleted. If it's this tenant's, made before the package \
                 recorded whose each database is, run `tenants:adopt --tenant {key}`"
            ),
        })
    }
}

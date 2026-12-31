//! A fixed choice of PostgreSQL schema or database on the central tenant row.

use laravel::Result;
use laravel::db::{self, AssertSqlSafe, Transaction};

use crate::Isolation;
use crate::tenancy::{Tenancy, quote};
use crate::tenant::Entry;

/// Add a PostgreSQL isolation column to the central tenants table. Existing tenants and new
/// tenants created without an explicit choice get `default`. Once inserted, the mode can't change.
///
/// ```no_run
/// # use laravel::prelude::*;
/// # use laravel::db::Transaction;
/// # async fn example(tx: &mut Transaction<'_>) -> laravel::Result<()> {
/// tenancy::add_isolation_column(tx, "tenants", "isolation", tenancy::Isolation::Schema).await
/// # }
/// # fn main() {}
/// ```
///
/// # Errors
///
/// Returns an error for shared rows, a qualified table name or a failed statement.
pub async fn add_isolation_column(
    tx: &mut Transaction<'_>,
    table: &str,
    column: &str,
    default: Isolation,
) -> Result<()> {
    if tx.driver() != db::Driver::Postgres {
        return Err(laravel::Error::msg(
            "an isolation column requires PostgreSQL",
        ));
    }
    if default == Isolation::Rows
        || table.is_empty()
        || column.is_empty()
        || table.contains('.')
        || column.contains('.')
        || column.len() > 63
        || table.len() > 63
    {
        return Err(laravel::Error::msg(
            "choose schema or database and unqualified PostgreSQL table and column names",
        ));
    }
    let table = quote(table, '"');
    let column = quote(column, '"');
    // Check the final row, even when another trigger changed it. A model listener would miss
    // updates made by a query, and can run after the change has committed.
    for sql in [
        format!("ALTER TABLE {table} ADD COLUMN {column} varchar(8) NOT NULL DEFAULT '{default}' CHECK ({column} IN ('schema', 'database'))"),
        "CREATE OR REPLACE FUNCTION tenancy_reject_isolation_change() RETURNS trigger
         LANGUAGE plpgsql AS $body$ BEGIN RAISE EXCEPTION 'A tenant cannot change its isolation'; END $body$".to_owned(),
        format!("CREATE TRIGGER tenancy_fixed_isolation AFTER UPDATE ON {table}
                 FOR EACH ROW WHEN (OLD.{column} IS DISTINCT FROM NEW.{column})
                 EXECUTE FUNCTION tenancy_reject_isolation_change()"),
    ] {
        tx.query(AssertSqlSafe(sql)).statement().await?;
    }
    Ok(())
}

impl Tenancy {
    /// A central migration must still be able to run before the column exists, so check on
    /// first use. A model pointing at a different column must never silently redirect a tenant.
    pub(crate) async fn check_isolation_column(&self) -> Result<()> {
        let Some(column) = self.catalog.isolation_column else {
            return Ok(());
        };
        // The WHEN clause makes the trigger depend on the actual column. A replacement
        // column can have the same name while the trigger still guards the old one.
        let found = db::connection(&self.central.0)?
            .query(
                "SELECT 1 FROM pg_catalog.pg_trigger t
                 JOIN pg_catalog.pg_depend d ON d.classid = 'pg_catalog.pg_trigger'::regclass
                     AND d.objid = t.oid AND d.refclassid = 'pg_catalog.pg_class'::regclass
                     AND d.refobjid = t.tgrelid
                 JOIN pg_catalog.pg_attribute a ON a.attrelid = t.tgrelid AND a.attnum = d.refobjsubid
                 WHERE t.tgrelid = pg_catalog.to_regclass($1) AND a.attname = $2
                     AND t.tgname = 'tenancy_fixed_isolation' AND t.tgenabled IN ('O', 'A')",
            )
            .bind(quote(self.catalog.table, '"'))
            .bind(column)
            .use_write_connection()
            .select()
            .await?;
        if found.is_empty() {
            return Err(laravel::Error::msg(format!(
                "the isolation column `{column}` needs the guard installed by `tenancy::add_isolation_column`"
            )));
        }
        let _ = self.isolation_checked.set(());
        Ok(())
    }

    /// PostgreSQL roles span a cluster but advisory locks belong to one database. Serialize
    /// both kinds of administration by name on central, even for aliases of the same server.
    /// Use a separate lock namespace from the role locks taken on the DDL sessions themselves.
    pub(crate) async fn lock_destination(
        &self,
        tenant: &Entry,
        name: &str,
    ) -> Result<Option<db::Connection>> {
        if !self.mixed() {
            return Ok(None);
        }
        let central = self.schemas()?;
        central
            .query("SELECT pg_catalog.pg_advisory_lock(pg_catalog.hashtext('tenancy: destination'), pg_catalog.hashtext($1))::text")
            .bind(name.to_owned())
            .select()
            .await?;
        // A mode changed outside the application mustn't let a migration create an empty
        // second home or reset the existing role's password. Check after taking the lock.
        let sql = match self.isolation_of(tenant)? {
            Isolation::Schema => "SELECT 1 FROM pg_catalog.pg_database WHERE datname = $1",
            Isolation::Database => "SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = $1",
            Isolation::Rows => unreachable!("mixed tenants never use shared rows"),
        };
        if !central
            .query(sql)
            .bind(name.to_owned())
            .select()
            .await?
            .is_empty()
        {
            return Err(laravel::Error::msg(format!(
                "`{name}` already exists in the other isolation mode. Check both the schema and the database before continuing"
            )));
        }
        // The unregistered, single-session connection holds the lock until it is dropped.
        Ok(Some(central))
    }
}

/// A dedicated login shouldn't connect to central. Revoking PUBLIC's default CONNECT there
/// also affects schema logins, so grant those only the connection they actually need.
pub(crate) async fn allow_schema_login(central: &db::Connection, role: &str) -> Result<()> {
    let rows = central
        .query("SELECT current_database()::text, has_database_privilege($1, current_database(), 'CONNECT')")
        .bind(role.to_owned())
        .select()
        .await?;
    let row = rows
        .first()
        .ok_or_else(|| laravel::Error::msg("could not check schema login permissions"))?;
    if !row.try_get::<bool>(1)? {
        let database = row.try_get::<String>(0)?;
        let sql = format!(
            "GRANT CONNECT ON DATABASE {} TO {}",
            quote(&database, '"'),
            quote(role, '"')
        );
        crate::database::change_schema_grant(central, &sql).await?;
        let granted: Option<String> = central
            .query("SELECT has_database_privilege($1, current_database(), 'CONNECT')::text")
            .bind(role.to_owned())
            .scalar()
            .await?;
        if granted.as_deref() != Some("true") {
            return Err(laravel::Error::msg(
                "the application could not grant CONNECT on the central database to the schema login",
            ));
        }
    }
    Ok(())
}

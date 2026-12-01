//! Tenants that share the central database's tables, kept apart by PostgreSQL's row-level security.

use laravel::Result;
use laravel::db::sqlx::AssertSqlSafe;
use laravel::db::{self, AnyConnection, AnyTransaction};

use crate::tenancy::{SETTING, quote};

/// The column that holds the key of the tenant a row belongs to.
const COLUMN: &str = "tenant_id";

/// The name of the policy on every table that belongs to tenants.
const POLICY: &str = "tenancy";

/// Makes the rows of `table` belong to tenants, for an application that keeps every tenant's rows
/// in the same tables with `TENANCY_ISOLATION=rows`.
///
/// Call it in the migration that creates the table:
///
/// ```ignore
/// pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
///     tx.schema()
///         .create("projects", |table| {
///             table.id();
///             table.string("name");
///             table.timestamps();
///         })
///         .await?;
///
///     tenancy::belongs_to_tenant(tx, "projects").await
/// }
/// ```
///
/// The table gets a `tenant_id` column, which PostgreSQL fills in with the tenant that inserts
/// each row, and a row-level security policy. From then on a tenant's queries see and change only
/// the tenant's own rows, without a `where` clause, and your models need no `tenant_id` field.
/// The central context sees every tenant's rows, and can't insert any.
///
/// # Errors
///
/// Returns an error when a statement fails, such as on a database other than PostgreSQL, or on a
/// table that already has rows, which have no tenant to belong to.
pub async fn belongs_to_tenant(tx: &mut AnyTransaction<'_>, table: &str) -> Result<()> {
    let name = quote(table, '"');
    let column = quote(COLUMN, '"');
    let index = quote(&format!("{table}_{COLUMN}_index"), '"');
    let tenant = format!("current_setting('{SETTING}', true)");

    for sql in [
        format!("ALTER TABLE {name} ADD COLUMN {column} varchar(48) NOT NULL"),
        // Set afterwards, because PostgreSQL would work the default out once, here, where there's
        // no tenant, if the column were added with it.
        format!(
            "ALTER TABLE {name} ALTER COLUMN {column} SET DEFAULT current_setting('{SETTING}')"
        ),
        format!("CREATE INDEX {index} ON {name} ({column})"),
        format!("ALTER TABLE {name} ENABLE ROW LEVEL SECURITY"),
        // Without this, the role that owns the table, which is usually the one the application
        // connects as, would be exempt.
        format!("ALTER TABLE {name} FORCE ROW LEVEL SECURITY"),
        format!(
            "CREATE POLICY {POLICY} ON {name} \
             USING (NULLIF({tenant}, '') IS NULL OR {column} = {tenant}) \
             WITH CHECK ({column} = {tenant})"
        ),
    ] {
        tx.query(AssertSqlSafe(sql)).statement().await?;
    }

    Ok(())
}

/// Fails when `central` connects as a role that row-level security doesn't apply to.
pub(crate) async fn check_role(central: &AnyConnection) -> Result<()> {
    let sql = "SELECT rolsuper OR rolbypassrls FROM pg_roles WHERE rolname = current_user";
    let rows = central.query(sql).select().await?;
    let exempt: bool = match rows.first() {
        Some(row) => row.try_get(0)?,
        None => false,
    };
    if exempt {
        return Err(laravel::abort_with(
            500,
            "`TENANCY_ISOLATION=rows` can't keep tenants apart here: the application connects to PostgreSQL \
             as a superuser, or as a role with `BYPASSRLS`, and row-level security doesn't apply to either. \
             Connect as an ordinary role",
        ));
    }

    Ok(())
}

/// Deletes the current tenant's rows from every table that belongs to tenants.
pub(crate) async fn delete_all() -> Result<()> {
    let connection = db::manager().default_connection()?;
    let sql =
        format!("SELECT schemaname, tablename FROM pg_policies WHERE policyname = '{POLICY}'");
    let tables = connection.query(AssertSqlSafe(sql)).select().await?;

    let mut statements = Vec::new();
    for table in tables.iter() {
        let (schema, name): (String, String) = (table.try_get(0)?, table.try_get(1)?);
        // The policy already limits the statement to the tenant's rows. The `where` says so again.
        statements.push(format!(
            "DELETE FROM {}.{} WHERE {} = current_setting('{SETTING}')",
            quote(&schema, '"'),
            quote(&name, '"'),
            quote(COLUMN, '"'),
        ));
    }

    // A table whose rows other tables refer to can't be emptied until they are, so the tables
    // that fail are tried again after the ones that didn't, for as long as that gets anywhere.
    while !statements.is_empty() {
        let mut blocked = Vec::new();
        let mut failure = None;
        for sql in &statements {
            if let Err(error) = connection
                .query(AssertSqlSafe(sql.clone()))
                .statement()
                .await
            {
                blocked.push(sql.clone());
                failure = Some(error);
            }
        }
        if blocked.len() == statements.len()
            && let Some(error) = failure
        {
            return Err(error);
        }
        statements = blocked;
    }

    Ok(())
}

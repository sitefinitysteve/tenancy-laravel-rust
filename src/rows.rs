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
/// The central context, where there's no tenant, sees none of the table's rows and can't add any.
///
/// The table also gets a unique constraint on `tenant_id` and `id` together, for
/// [`foreign_key`] to refer to.
///
/// # Errors
///
/// Returns an error when a statement fails, such as on a database other than PostgreSQL, or on a
/// table that already has rows, which have no tenant to belong to. Returns one, too, when the
/// table has a unique index or a foreign key that would reach across tenants, and says what to
/// use instead.
pub async fn belongs_to_tenant(tx: &mut AnyTransaction<'_>, table: &str) -> Result<()> {
    let name = quote(table, '"');
    let column = quote(COLUMN, '"');
    let index = quote(&format!("{table}_{COLUMN}_index"), '"');
    let tenant = format!("current_setting('{SETTING}', true)");
    let literal = quote(&name, '\'');

    // A unique index without the tenant in it allows one value across every tenant, and its
    // errors tell one tenant what another has.
    let spanning = format!(
        "SELECT i.relname FROM pg_index x JOIN pg_class i ON i.oid = x.indexrelid \
         WHERE x.indrelid = {literal}::regclass AND x.indisunique AND NOT x.indisprimary"
    );
    if let Some(row) = tx.query(AssertSqlSafe(spanning)).select().await?.first() {
        let index: String = row.try_get(0)?;

        return Err(laravel::abort_with(
            500,
            format!(
                "`{table}` has a unique index, `{index}`, that would allow each value once across every tenant: \
                 leave it out of the table, and add it afterwards with `tenancy::rows::unique(tx, \"{table}\", &[..])`"
            ),
        ));
    }
    // PostgreSQL doesn't apply row-level security when it checks a foreign key, so a plain one
    // would let a tenant's row point at another tenant's.
    let crossing = format!(
        "SELECT c.conname, p.relname FROM pg_constraint c JOIN pg_class p ON p.oid = c.confrelid \
         WHERE c.conrelid = {literal}::regclass AND c.contype = 'f' \
         AND EXISTS (SELECT 1 FROM pg_policy o WHERE o.polrelid = c.confrelid AND o.polname = '{POLICY}')"
    );
    if let Some(row) = tx.query(AssertSqlSafe(crossing)).select().await?.first() {
        let (constraint, parent): (String, String) = (row.try_get(0)?, row.try_get(1)?);

        return Err(laravel::abort_with(
            500,
            format!(
                "`{table}` has a foreign key, `{constraint}`, to `{parent}`, whose rows belong to tenants, and \
                 PostgreSQL would let it point at another tenant's row: leave it out of the table, and add it \
                 afterwards with `tenancy::rows::foreign_key(tx, \"{table}\", \"..\", \"{parent}\")`"
            ),
        ));
    }
    let has_id = format!(
        "SELECT 1 FROM pg_attribute WHERE attrelid = {literal}::regclass AND attname = 'id' AND NOT attisdropped"
    );
    let has_id = !tx.query(AssertSqlSafe(has_id)).select().await?.is_empty();

    let mut statements = vec![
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
        // With no tenant, the setting is null, nothing equals null, and so no row is seen or
        // written: a query that strays from its tenant finds nothing, instead of everything.
        format!("CREATE POLICY {POLICY} ON {name} USING ({column} = {tenant})"),
    ];
    if has_id {
        let pair = quote(&format!("{table}_{COLUMN}_id_unique"), '"');
        statements.push(format!(
            "ALTER TABLE {name} ADD CONSTRAINT {pair} UNIQUE ({column}, \"id\")"
        ));
    }
    for sql in statements {
        tx.query(AssertSqlSafe(sql)).statement().await?;
    }

    Ok(())
}

/// Makes the values of `columns` unique within each tenant, on a table that
/// [`belongs_to_tenant`].
///
/// A plain unique index on `users.email` would allow each email once across all your tenants,
/// and its error would tell one tenant that another has that email. This one is on `tenant_id`
/// and the columns together:
///
/// ```ignore
/// tenancy::belongs_to_tenant(tx, "users").await?;
/// tenancy::rows::unique(tx, "users", &["email"]).await
/// ```
///
/// # Errors
///
/// Returns an error when the index can't be created.
pub async fn unique(tx: &mut AnyTransaction<'_>, table: &str, columns: &[&str]) -> Result<()> {
    let index = quote(&format!("{table}_{}_unique", columns.join("_")), '"');
    let listed: Vec<_> = std::iter::once(COLUMN)
        .chain(columns.iter().copied())
        .map(|column| quote(column, '"'))
        .collect();
    let sql = format!(
        "CREATE UNIQUE INDEX {index} ON {} ({})",
        quote(table, '"'),
        listed.join(", ")
    );

    tx.query(AssertSqlSafe(sql)).statement().await.map(drop)
}

/// Makes `column` of `table` refer to the `id` of a row of `parent` that belongs to the same
/// tenant, where both tables [`belongs_to_tenant`].
///
/// PostgreSQL doesn't apply row-level security when it checks a foreign key, so a plain one would
/// accept the `id` of another tenant's row. This one is on `tenant_id` and the column together:
///
/// ```ignore
/// tenancy::belongs_to_tenant(tx, "tasks").await?;
/// tenancy::rows::foreign_key(tx, "tasks", "project_id", "projects").await
/// ```
///
/// # Errors
///
/// Returns an error when the constraint can't be added, such as when `parent` has no `id`.
pub async fn foreign_key(
    tx: &mut AnyTransaction<'_>,
    table: &str,
    column: &str,
    parent: &str,
) -> Result<()> {
    let sql = format!(
        "ALTER TABLE {} ADD CONSTRAINT {} FOREIGN KEY ({tenant}, {}) REFERENCES {} ({tenant}, \"id\")",
        quote(table, '"'),
        quote(&format!("{table}_{column}_foreign"), '"'),
        quote(column, '"'),
        quote(parent, '"'),
        tenant = quote(COLUMN, '"'),
    );

    tx.query(AssertSqlSafe(sql)).statement().await.map(drop)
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

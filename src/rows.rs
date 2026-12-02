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

    if table.contains('.') {
        return Err(laravel::abort_with(
            500,
            format!(
                "`{table}` names a schema: name the table alone, and it's found on the migration's search path"
            ),
        ));
    }

    // A unique index, a primary key, or an exclusion constraint without the tenant in it allows
    // one value across every tenant, and its errors tell one tenant what another has. A primary
    // key on `id` alone is the exception: its values are handed out, never chosen.
    let spanning = format!(
        "SELECT i.relname FROM pg_index x JOIN pg_class i ON i.oid = x.indexrelid \
         WHERE x.indrelid = {literal}::regclass AND (x.indisunique OR x.indisexclusion) \
         AND NOT (x.indisprimary AND x.indnatts = 1 AND EXISTS (\
             SELECT 1 FROM pg_attribute a \
             WHERE a.attrelid = x.indrelid AND a.attnum = x.indkey[0] AND a.attname = 'id'))"
    );
    if let Some(row) = tx.query(AssertSqlSafe(spanning)).select().await?.first() {
        let index: String = row.try_get(0)?;

        return Err(laravel::abort_with(
            500,
            format!(
                "`{table}` has a unique index, primary key, or exclusion constraint, `{index}`, that would allow \
                 each value once across every tenant: give the table an `id` primary key, leave the constraint \
                 out of the table, and add it afterwards with `tenancy::rows::unique(tx, \"{table}\", &[..])`"
            ),
        ));
    }
    // PostgreSQL doesn't apply row-level security when it checks a foreign key, so a plain one
    // would let a tenant's row point at another tenant's. That's a key from this table to itself
    // or to a tenants' table, and a key to this table from a tenants' table.
    let policy = |table: &str| {
        format!(
            "EXISTS (SELECT 1 FROM pg_policy o WHERE o.polrelid = {table} AND o.polname = '{POLICY}')"
        )
    };
    let crossing = format!(
        "SELECT c.conname, child.relname, parent.relname FROM pg_constraint c \
         JOIN pg_class child ON child.oid = c.conrelid JOIN pg_class parent ON parent.oid = c.confrelid \
         WHERE c.contype = 'f' AND (\
             (c.conrelid = {literal}::regclass AND (c.confrelid = c.conrelid OR {to})) \
             OR (c.confrelid = {literal}::regclass AND {from}))",
        to = policy("c.confrelid"),
        from = policy("c.conrelid"),
    );
    if let Some(row) = tx.query(AssertSqlSafe(crossing)).select().await?.first() {
        let (constraint, child, parent): (String, String, String) =
            (row.try_get(0)?, row.try_get(1)?, row.try_get(2)?);

        return Err(laravel::abort_with(
            500,
            format!(
                "`{child}` has a foreign key, `{constraint}`, to `{parent}`, whose rows belong to tenants, and \
                 PostgreSQL would let it point at another tenant's row: leave it out of the table, and once both \
                 tables belong to tenants, add it with `tenancy::rows::foreign_key(tx, \"{child}\", \"..\", \"{parent}\")`"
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

/// Deletes the current tenant's rows from every table that belongs to tenants, or none of them.
pub(crate) async fn delete_all() -> Result<()> {
    let connection = db::manager().default_connection()?;
    let qualified =
        |schema: &str, name: &str| format!("{}.{}", quote(schema, '"'), quote(name, '"'));
    let sql =
        format!("SELECT schemaname, tablename FROM pg_policies WHERE policyname = '{POLICY}'");
    let mut tables = Vec::new();
    for row in connection.query(AssertSqlSafe(sql)).select().await?.iter() {
        let (schema, name): (String, String) = (row.try_get(0)?, row.try_get(1)?);
        tables.push(qualified(&schema, &name));
    }
    // Which table refers to which, so that each is emptied before the tables it refers to.
    let sql = "SELECT cn.nspname, child.relname, pn.nspname, parent.relname FROM pg_constraint c \
               JOIN pg_class child ON child.oid = c.conrelid JOIN pg_namespace cn ON cn.oid = child.relnamespace \
               JOIN pg_class parent ON parent.oid = c.confrelid JOIN pg_namespace pn ON pn.oid = parent.relnamespace \
               WHERE c.contype = 'f' AND c.conrelid <> c.confrelid";
    let mut refers = Vec::new();
    for row in connection.query(sql).select().await?.iter() {
        let (child_schema, child, parent_schema, parent): (String, String, String, String) = (
            row.try_get(0)?,
            row.try_get(1)?,
            row.try_get(2)?,
            row.try_get(3)?,
        );
        refers.push((
            qualified(&child_schema, &child),
            qualified(&parent_schema, &parent),
        ));
    }

    let mut ordered = Vec::new();
    while !tables.is_empty() {
        // Free to empty: no table still waiting refers to it.
        let free = tables.iter().position(|table| {
            !refers
                .iter()
                .any(|(child, parent)| parent == table && tables.contains(child))
        });
        // Tables that refer to each other in a circle have no such order. They're tried as they
        // come, and when PostgreSQL refuses, nothing is deleted.
        ordered.push(tables.remove(free.unwrap_or(0)));
    }

    // In one transaction, so a tenant is never left half deleted.
    db::transaction(async |_| {
        for table in &ordered {
            // The policy already limits the statement to the tenant's rows. The `where` says so
            // again.
            let sql = format!(
                "DELETE FROM {table} WHERE {} = current_setting('{SETTING}')",
                quote(COLUMN, '"'),
            );
            connection.query(AssertSqlSafe(sql)).statement().await?;
        }

        Ok(())
    })
    .await
}

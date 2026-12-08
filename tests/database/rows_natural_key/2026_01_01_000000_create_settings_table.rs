use laravel::db::Transaction;

/// A primary key whose values the application chooses, so two tenants would collide on one.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query("CREATE TABLE settings (name varchar(64) PRIMARY KEY, value text)")
        .statement()
        .await?;

    tenancy::rows::belongs_to_tenant(tx, "settings").await
}

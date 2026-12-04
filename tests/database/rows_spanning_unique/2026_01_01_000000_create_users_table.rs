use laravel::db::AnyTransaction;

/// A unique index made with the table spans every tenant.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("users", |table| {
            table.id();
            table.string("email").unique();
        })
        .await?;

    tenancy::rows::belongs_to_tenant(tx, "users").await
}

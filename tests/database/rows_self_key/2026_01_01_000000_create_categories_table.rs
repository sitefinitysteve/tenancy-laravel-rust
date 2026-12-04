use laravel::db::AnyTransaction;

/// A table that refers to itself with a plain foreign key.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query(
        "CREATE TABLE categories (id bigserial PRIMARY KEY, parent_id bigint REFERENCES categories (id))",
    )
    .statement()
    .await?;

    tenancy::rows::belongs_to_tenant(tx, "categories").await
}

use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // Each tenant's own domains, for loading with the tenant through `find_with`.
    tx.schema()
        .create("domains", |table| {
            table.id();
            table.big_integer("tenant_id");
            table.string("domain").unique();
            table.timestamps();
        })
        .await
}

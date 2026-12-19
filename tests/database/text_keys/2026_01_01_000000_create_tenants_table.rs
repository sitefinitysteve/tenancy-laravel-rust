use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("tenants", |table| {
            table.string("id").length(255).primary();
            table.string("slug").unique();
            table.string("state").nullable();
            table.timestamp("closes_at").nullable();
            table.timestamps();
        })
        .await
}

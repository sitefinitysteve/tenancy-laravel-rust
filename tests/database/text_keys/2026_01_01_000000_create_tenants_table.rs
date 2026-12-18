use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("tenants", |table| {
            table.string("id").length(64).primary();
            table.string("slug").unique();
            table.timestamps();
        })
        .await
}

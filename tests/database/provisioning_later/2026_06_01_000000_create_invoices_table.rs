use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("invoices", |table| {
            table.id();
            table.string("number");
            table.timestamps();
        })
        .await
}

use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    crate::before_receipts().await?;
    tx.schema()
        .create("receipts", |table| {
            table.id();
        })
        .await
}

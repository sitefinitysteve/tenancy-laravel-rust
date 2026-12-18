use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("plan_copies", |table| {
            table.id();
            table.string("plan_id").length(64).unique();
            table.string("name");
            table.timestamps();
        })
        .await
}

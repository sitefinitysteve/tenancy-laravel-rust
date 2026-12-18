use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("plans", |table| {
            table.string("id").length(64).primary();
            table.string("name");
            table.timestamps();
        })
        .await?;
    // The central database has a table with the same name as the tenants' copies, so a copy
    // written to the central database by mistake is found there, instead of failing unseen.
    tx.schema()
        .create("plan_copies", |table| {
            table.id();
            table.string("plan_id").length(64).unique();
            table.string("name");
            table.timestamps();
        })
        .await
}

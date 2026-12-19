/// The tables of a central `database` cache store that only the scheduler uses, for its overlap
/// locks in strict mode. They match Laravel's own cache tables.
pub async fn migrate(tx: &mut laravel::db::Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("scheduler_cache", |table| {
            table.string("key").primary();
            table.medium_text("value");
            table.timestamp("expiration").index();
        })
        .await?;

    tx.schema()
        .create("scheduler_cache_locks", |table| {
            table.string("key").primary();
            table.string("owner");
            table.timestamp("expiration").index();
        })
        .await
}

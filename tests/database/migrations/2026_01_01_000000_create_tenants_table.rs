use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("tenants", |table| {
            table.id();
            table.string("slug").unique();
            table.string("name");
            table.string("database").nullable();
            table.timestamp("closes_at").nullable();
            table.timestamps();
        })
        .await?;
    // The central database has a table with the same name as a tenant's, as an application with a
    // central `users` table would. A query that strays to the central database then finds rows,
    // where it would otherwise fail and hide nothing.
    tx.schema()
        .create("projects", |table| {
            table.id();
            table.string("name");
            table.timestamps();
        })
        .await
}

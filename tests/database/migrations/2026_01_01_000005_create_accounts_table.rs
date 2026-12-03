use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("accounts", |table| {
            table.id();
            table.string("name");
            table.string("email");
            table.string("plan").default("free");
            table.timestamps();
        })
        .await?;
    // The central database has a table with the same name as the tenants' copies, so a copy
    // written to the central database by mistake is found there, instead of failing unseen.
    tx.schema()
        .create("members", |table| {
            table.id();
            table.big_integer("account_id");
            table.unique("account_id");
            table.string("name");
            table.string("email");
            table.string("role").default("member");
            table.timestamps();
        })
        .await
}

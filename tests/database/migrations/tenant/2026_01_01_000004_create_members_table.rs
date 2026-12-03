use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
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

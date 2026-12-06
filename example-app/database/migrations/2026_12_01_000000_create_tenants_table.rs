use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("tenants", |table| {
            table.id();
            table.string("slug").unique();
            table.string("name");
            // The database's name, when it isn't named after the slug. A workspace built ahead of
            // time keeps its database when a customer claims it and gives it their own address.
            table.string("database").nullable().unique();
            // Set while the tenant waits, database built, for a customer to claim it.
            table.timestamp("pending_since").nullable();
            table.foreign_id("creator_id").nullable().references("users").null_on_delete();
            // Set by `tenants:down`, cleared by `tenants:up`.
            table.timestamp("down_since").nullable();
            table.timestamps();
        })
        .await
}

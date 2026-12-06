use laravel::db::AnyTransaction;

// The tenant's copy of each user attached to it. `name` and `email` are kept in step with the
// central user, and `role` belongs to the tenant.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("members", |table| {
            table.id();
            table.big_integer("user_id").unique();
            table.string("name");
            table.string("email");
            table.string("role").default("member");
            table.timestamps();
        })
        .await
}

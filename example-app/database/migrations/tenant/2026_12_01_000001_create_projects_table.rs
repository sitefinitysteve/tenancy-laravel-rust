use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("projects", |table| {
            table.id();
            table.string("name");
            // Kept when the member leaves, so removing someone never deletes their work.
            table.foreign_id("member_id").nullable().references("members").null_on_delete();
            table.timestamps();
        })
        .await
}

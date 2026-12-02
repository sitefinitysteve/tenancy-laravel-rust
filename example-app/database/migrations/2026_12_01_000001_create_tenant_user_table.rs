use laravel::db::AnyTransaction;

// Which users belong to which tenants. A user's membership is what lets them open a tenant.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("tenant_user", |table| {
            table.foreign_id("tenant_id").constrained().cascade_on_delete();
            table.foreign_id("user_id").constrained().cascade_on_delete();

            table.unique(["tenant_id", "user_id"]);
        })
        .await
}

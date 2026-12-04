use laravel::db::AnyTransaction;

/// A plain foreign key to a table whose rows belong to tenants.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query("CREATE TABLE projects (id bigserial PRIMARY KEY)")
        .statement()
        .await?;
    tenancy::rows::belongs_to_tenant(tx, "projects").await?;
    tx.query(
        "CREATE TABLE tasks (id bigserial PRIMARY KEY, project_id bigint NOT NULL REFERENCES projects (id))",
    )
    .statement()
    .await?;

    tenancy::rows::belongs_to_tenant(tx, "tasks").await
}

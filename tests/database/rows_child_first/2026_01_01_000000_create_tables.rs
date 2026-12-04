use laravel::db::AnyTransaction;

/// The table that refers is given to tenants before the table it refers to.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query("CREATE TABLE projects (id bigserial PRIMARY KEY)")
        .statement()
        .await?;
    tx.query(
        "CREATE TABLE tasks (id bigserial PRIMARY KEY, project_id bigint NOT NULL REFERENCES projects (id))",
    )
    .statement()
    .await?;

    tenancy::rows::belongs_to_tenant(tx, "tasks").await?;
    tenancy::rows::belongs_to_tenant(tx, "projects").await
}

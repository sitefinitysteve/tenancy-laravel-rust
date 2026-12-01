use laravel::db::AnyTransaction;

/// Sorts before `projects` by name, and refers to it, so deleting a tenant's rows table by table
/// in that order fails until `tasks` is empty.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query(
        "CREATE TABLE assignments (\
         id bigserial PRIMARY KEY, \
         project_id bigint NOT NULL REFERENCES projects (id), \
         title varchar(255) NOT NULL)",
    )
    .statement()
    .await?;
    tx.query(
        "CREATE TABLE zz_notes (\
         id bigserial PRIMARY KEY, \
         assignment_id bigint NOT NULL REFERENCES assignments (id))",
    )
    .statement()
    .await?;

    tenancy::belongs_to_tenant(tx, "assignments").await?;
    tenancy::belongs_to_tenant(tx, "zz_notes").await
}

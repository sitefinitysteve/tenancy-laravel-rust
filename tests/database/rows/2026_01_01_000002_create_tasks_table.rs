use laravel::db::AnyTransaction;

/// Tables that refer to each other, so a tenant's rows can't be deleted in just any order, and
/// `users`, whose emails are unique within each tenant.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query(
        "CREATE TABLE assignments (\
         id bigserial PRIMARY KEY, \
         project_id bigint NOT NULL, \
         title varchar(255) NOT NULL)",
    )
    .statement()
    .await?;
    tx.query("CREATE TABLE zz_notes (id bigserial PRIMARY KEY, assignment_id bigint NOT NULL)")
        .statement()
        .await?;
    tx.query("CREATE TABLE users (id bigserial PRIMARY KEY, email varchar(255) NOT NULL)")
        .statement()
        .await?;

    tenancy::belongs_to_tenant(tx, "assignments").await?;
    tenancy::rows::foreign_key(tx, "assignments", "project_id", "projects").await?;
    tenancy::belongs_to_tenant(tx, "zz_notes").await?;
    tenancy::rows::foreign_key(tx, "zz_notes", "assignment_id", "assignments").await?;
    tenancy::belongs_to_tenant(tx, "users").await?;
    tenancy::rows::unique(tx, "users", &["email"]).await
}

use laravel::db::AnyTransaction;

/// Tables that refer to each other, so a tenant's rows can't be deleted in just any order, and
/// `users`, whose emails are unique within each tenant, and `comments`, which outlive the
/// assignment they were on.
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
    tx.query("CREATE TABLE comments (id bigserial PRIMARY KEY, assignment_id bigint)")
        .statement()
        .await?;
    tx.query("CREATE TABLE users (id bigserial PRIMARY KEY, email varchar(255) NOT NULL)")
        .statement()
        .await?;

    tenancy::rows::belongs_to_tenant(tx, "assignments").await?;
    tenancy::rows::foreign(tx, "assignments", "project_id").on("projects").await?;
    tenancy::rows::belongs_to_tenant(tx, "zz_notes").await?;
    tenancy::rows::foreign(tx, "zz_notes", "assignment_id").on("assignments").await?;
    tenancy::rows::belongs_to_tenant(tx, "comments").await?;
    tenancy::rows::foreign(tx, "comments", "assignment_id")
        .on("assignments")
        .null_on_delete()
        .await?;
    tenancy::rows::belongs_to_tenant(tx, "users").await?;
    tenancy::rows::unique(tx, "users", "email").await
}

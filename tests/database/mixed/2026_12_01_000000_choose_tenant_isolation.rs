use laravel::db::Transaction;
use tenancy::Isolation;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tenancy::add_isolation_column(tx, "tenants", "isolation", Isolation::Schema).await
}

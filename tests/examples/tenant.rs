use laravel::model::{create, model, update};
use laravel::time::Timestamp;
use tenancy::{HasPending, TenantOperations as _, Tenantable};

#[model(connection = "central", route_key = "slug")]
pub struct Tenant {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub database: Option<String>,
    pub database_server: Option<String>,
    pub pending_since: Option<Timestamp>,
    pub down_since: Option<Timestamp>,
    pub closes_at: Option<Timestamp>,
}

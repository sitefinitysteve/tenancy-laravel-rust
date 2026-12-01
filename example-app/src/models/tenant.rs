use laravel::model::model;
use laravel::time::Timestamp;
use tenancy::Tenantable;

/// A customer of the application, with a database of its own.
#[model(connection = "postgres", route_key = "slug")]
pub struct Tenant {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Tenantable for Tenant {}

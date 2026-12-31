//! Multi-tenancy for Laravel Rust applications.
//!
//! A community package, inspired by Tenancy for Laravel. It isn't an official Laravel package.

pub mod broadcast;
pub mod cache;
mod check;
mod closing;
mod commands;
mod config;
pub mod console;
mod database;
pub mod events;
mod framework;
pub mod handoff;
pub mod http;
mod identity;
pub mod impersonation;
pub mod lifecycle;
pub mod mail;
mod mixed;
mod provider;
pub mod provisioning;
pub mod queue;
pub mod redis;
pub mod rows;
mod run;
mod scope;
pub mod settings;
pub mod slugs;
mod sqlite_guard;
pub mod storage;
pub mod sync;
mod tenancy;
mod tenant;
pub mod testing;
pub mod url;
pub mod validation;
pub mod workflow;

pub use self::config::{Isolation, PostgresConfig, TenancyConfig};
pub use self::database::MigrationBusy;
pub use self::mixed::add_isolation_column;
pub use self::provider::TenancyServiceProvider;
pub use self::scope::{central, defer, id, key};
pub use self::settings::current as settings;
pub use self::sync::Synced;
pub use self::tenancy::{PoolCounts, is_reserved, pool_counts};
pub use self::tenant::{
    Database, DatabaseName, HasPending, MaintenanceMode, TenantOperations, Tenantable,
};

/// The traits and types a handler or a route file uses most, in one import:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
/// # impl Tenantable for Tenant {}
/// # #[laravel::model::model]
/// # pub struct Project { pub id: i64, pub name: String }
/// # type Settings = String;
/// use tenancy::prelude::*;
///
/// pub async fn show(tenant: Current<Tenant>) -> laravel::Result<Json<Settings>> {
///     let count = tenant.run(async { Project::query().count().await }).await?;
///     Ok(Json("configured".to_owned()))
/// }
/// # fn main() {}
/// ```
pub mod prelude {
    pub use crate::TenantOperations as _;
    pub use crate::http::Current;
}

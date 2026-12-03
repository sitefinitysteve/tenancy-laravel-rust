//! Multi-tenancy for Laravel Rust applications.
//!
//! A community package, inspired by Tenancy for Laravel. It isn't an official Laravel package.

pub mod broadcast;
pub mod cache;
mod commands;
mod config;
mod database;
mod framework;
pub mod http;
pub mod impersonation;
mod provider;
pub mod queue;
pub mod redis;
pub mod rows;
mod scope;
pub mod storage;
pub mod sync;
mod tenancy;
mod tenant;
pub mod testing;
pub mod validation;

pub use self::config::TenancyConfig;
pub use self::http::Current;
pub use self::provider::TenancyServiceProvider;
pub use self::rows::belongs_to_tenant;
pub use self::scope::{central, key};
pub use self::sync::{Synced, resync};
pub use self::tenancy::{Tenancy, is_reserved};
pub use self::tenant::Tenantable;

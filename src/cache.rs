//! Keeping tenants apart in the cache.

use crate::scope;

/// Returns `key` with the current tenant's key in front of it, and unchanged in the central
/// context.
///
/// A cache store that every tenant shares, such as Redis, holds one value for each key, so two
/// tenants that cache `"report"` would share it. Name the tenant in the key:
///
/// ```ignore
/// use laravel::cache;
///
/// let report: Option<Report> = cache::get(&tenancy::cache::key("report")).await?;
/// ```
///
/// The `database` store doesn't need this: it keeps each tenant's values in that tenant's own
/// database.
///
/// # Panics
///
/// Panics outside the application, such as in a task spawned with `tokio::spawn`, where there's
/// no telling which tenant the work belongs to.
#[must_use]
pub fn key(key: &str) -> String {
    match scope::key_in("tenancy::cache::key()") {
        Some(tenant) => format!("tenant:{tenant}:{key}"),
        None => key.to_owned(),
    }
}

//! Keeping tenants apart in Redis.

use crate::scope;

/// Returns `key` with the current tenant's key in front of it, and unchanged in the central
/// context.
///
/// Every tenant shares your Redis server, which holds one value for each key, so two tenants
/// that store `"visits"` would share it. Name the tenant in the key:
///
/// ```ignore
/// use laravel::redis;
///
/// redis::incr(&tenancy::redis::key("visits"), 1).await?;
/// ```
///
/// Inside the `acme` tenant, the key is `tenant:acme:visits`, as [`cache::key`](crate::cache::key)
/// names a cache key. Use it for every key a tenant's data goes in, including the names of lists,
/// sets, and channels.
///
/// # Panics
///
/// Panics outside the application, such as in a task spawned with `tokio::spawn`, where there's
/// no telling which tenant the work belongs to.
#[must_use]
pub fn key(key: &str) -> String {
    match scope::key_in("tenancy::redis::key()") {
        Some(tenant) => format!("tenant:{tenant}:{key}"),
        None => key.to_owned(),
    }
}

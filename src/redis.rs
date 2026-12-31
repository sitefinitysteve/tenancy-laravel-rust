//! Keeping tenants apart in Redis.

use crate::scope;

/// Returns `key` with the current tenant's key and primary key in front of it, and unchanged in
/// the central context.
///
/// Every tenant shares your Redis server, which holds one value for each key, so two tenants
/// that store `"visits"` would share it. Name the tenant in the key:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # #[cfg(feature = "redis")]
/// # async fn example() -> laravel::Result<()> {
/// use laravel::redis;
///
/// redis::incr(&tenancy::redis::key("visits"), 1).await?;
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
///
/// Inside the `acme` tenant whose primary key is `7`, the key is `tenant:acme:7:visits`, as [`cache::key`](crate::cache::key)
/// names a cache key. Use it for every key a tenant's data goes in, including the names of lists,
/// sets, and channels.
///
/// # Panics
///
/// Panics outside the application, such as in a task spawned with `tokio::spawn`, where there's
/// no telling which tenant the work belongs to, and when the tenant's primary key has anything
/// but ASCII letters, digits, `-`, and `_` in it.
#[must_use]
pub fn key(key: &str) -> String {
    match scope::tenant_in("tenancy::redis::key()") {
        Some((tenant, id)) => format!("tenant:{tenant}:{id}:{key}"),
        None => key.to_owned(),
    }
}

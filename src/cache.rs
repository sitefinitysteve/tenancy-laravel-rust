//! Keeping tenants apart in the cache.

use crate::scope;

/// Returns `key` with the current tenant's key and primary key in front of it, and unchanged in
/// the central context.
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
/// Inside the `acme` tenant whose primary key is `7`, the key is `tenant:acme:7:report`. The
/// primary key keeps a later tenant given the key `acme` from reading what the first one left.
///
/// The `database` store doesn't need this: it keeps each tenant's values in that tenant's own
/// database.
///
/// # Panics
///
/// Panics outside the application, such as in a task spawned with `tokio::spawn`, where there's
/// no telling which tenant the work belongs to, and when the tenant's primary key has anything
/// but ASCII letters, digits, `-`, and `_` in it.
#[must_use]
pub fn key(key: &str) -> String {
    match scope::tenant_in("tenancy::cache::key()") {
        Some((tenant, id)) => format!("tenant:{tenant}:{id}:{key}"),
        None => key.to_owned(),
    }
}

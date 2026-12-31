//! Keeping tenants apart in the cache.

mod database;
#[cfg(feature = "redis")]
mod redis;
mod store;

pub use store::TenantStore;

#[cfg(not(feature = "redis"))]
use laravel::cache::MemoryStore;

use crate::scope;

/// The name of the package's memory store, and of its driver.
pub(crate) const MEMORY: &str = "tenant-memory";

/// The name of the package's store on the central database's cache tables, and of its driver.
pub(crate) const DATABASE: &str = "tenant-database";

/// The name of the package's store on Redis, and of its driver. It needs the `redis` feature.
pub(crate) const REDIS: &str = "tenant-redis";

/// Every name the package's stores and drivers take, whether or not this build can use it, so no
/// application store can take one and pass for a tenant store.
pub(crate) const RESERVED: &[&str] = &[MEMORY, DATABASE, REDIS];

/// The package's stores the application can use, by name, which are also their drivers' names.
#[cfg(feature = "redis")]
pub(crate) const STORES: &[&str] = &[MEMORY, DATABASE, REDIS];
#[cfg(not(feature = "redis"))]
pub(crate) const STORES: &[&str] = &[MEMORY, DATABASE];

/// Whether `driver` is one of the package's tenant store drivers, whether or not this build can
/// use it.
pub(crate) fn is_tenant_driver(driver: &str) -> bool {
    RESERVED
        .iter()
        .any(|name| driver.eq_ignore_ascii_case(name))
}

/// Whether `driver` is a tenant store driver that keeps its entries outside the process, which
/// needs a cache prefix of its own.
pub(crate) fn is_persistent_driver(driver: &str) -> bool {
    driver.eq_ignore_ascii_case(DATABASE) || driver.eq_ignore_ascii_case(REDIS)
}

/// The `tenant-database` store named `store`, on the central connection's cache tables.
pub(crate) fn database_store(
    config: &laravel::config::Config,
    store: &str,
) -> laravel::Result<TenantStore<database::DatabaseStore>> {
    let prefix = &config.cache.prefix;
    persistent_prefix(prefix, store)?;
    let inner =
        database::DatabaseStore::new(config.database.default.clone(), &store::head(prefix, store))?;

    Ok(TenantStore::packaged(inner, prefix, store))
}

/// The `tenant-redis` store named `store`, on the connections of the application's `redis`
/// cache store.
#[cfg(feature = "redis")]
pub(crate) fn redis_store(
    config: &laravel::config::Config,
    store: &str,
) -> laravel::Result<TenantStore<redis::RedisStore>> {
    let prefix = &config.cache.prefix;
    persistent_prefix(prefix, store)?;
    let (connection, lock_connection) = redis_connections(config, store)?;

    Ok(TenantStore::packaged(
        redis::RedisStore::new(connection, lock_connection),
        prefix,
        store,
    ))
}

/// Without the `redis` feature, the `tenant-redis` driver only explains how to turn it on, so
/// the store is never left to an unknown driver or a plain Redis store.
#[cfg(not(feature = "redis"))]
pub(crate) fn redis_store(
    _config: &laravel::config::Config,
    _store: &str,
) -> laravel::Result<TenantStore<MemoryStore>> {
    Err(missing_redis_feature())
}

/// The error for a `tenant-redis` store in a build without tenancy's `redis` feature.
pub(crate) fn missing_redis_feature() -> laravel::Error {
    laravel::Error::msg(
        "the `tenant-redis` cache store needs tenancy's `redis` feature: enable it in Cargo.toml \
         with `features = [\"redis\"]`",
    )
}

#[cfg(feature = "redis")]
/// The value and lock connections `tenant-redis` uses: those of the application's `redis` cache
/// store, which must name Redis connections the application has.
pub(crate) fn redis_connections(
    config: &laravel::config::Config,
    store: &str,
) -> laravel::Result<(String, String)> {
    use laravel::config::cache::StoreConfig;

    let Some(StoreConfig::Redis(redis)) = config.cache.stores.get("redis") else {
        return Err(laravel::Error::msg(format!(
            "the cache store `{store}` uses the connections of your `redis` cache store, but \
             there's no `redis` store with the `redis` driver: define one"
        )));
    };
    for connection in [&redis.connection, &redis.lock_connection] {
        if !config.redis.connections.contains_key(connection) {
            return Err(laravel::Error::msg(format!(
                "the cache store `{store}` uses the Redis connection `{connection}`, which isn't \
                 configured"
            )));
        }
    }

    Ok((redis.connection.clone(), redis.lock_connection.clone()))
}

/// Refuses an empty cache prefix for a store whose backend other installations can share,
/// since the prefix is what keeps one installation's central flush off another's entries.
pub(crate) fn persistent_prefix(prefix: &str, store: &str) -> laravel::Result<()> {
    if prefix.is_empty() {
        return Err(laravel::Error::msg(format!(
            "the cache store `{store}` needs a cache prefix of its own, so another application \
             sharing its backend never shares its entries: set `CACHE_PREFIX`"
        )));
    }

    Ok(())
}

/// Returns `key` with the current tenant's key and primary key in front of it, and unchanged in
/// the central context.
///
/// A cache store that every tenant shares, such as Redis, holds one value for each key, so two
/// tenants that cache `"report"` would share it. Name the tenant in the key:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # type Report = String;
/// # async fn example() -> laravel::Result<()> {
/// use laravel::cache;
///
/// let report: Option<Report> = cache::get(&tenancy::cache::key("report")).await?;
/// # Ok(())
/// # }
/// # fn main() {}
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

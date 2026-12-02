# Cache

Whether tenants share cached values depends on where your cache keeps them.

## The database store

With `CACHE_STORE=database`, and a database or a schema for each tenant, there's nothing to do. The store keeps its values in the `cache` table of the default connection, and inside a tenant's request, that's the tenant's database or schema. Each tenant has a cache of its own, and so does the central application.

::: warning With shared tables, the database store is shared too
With `TENANCY_ISOLATION=rows`, every tenant uses your central database, so they use one `cache` table. Treat it as a [store every tenant shares](#stores-every-tenant-shares), and name the tenant in your keys.
:::

Add the cache tables to your tenant migrations, the same way your application's own migration does:

```rust
// database/migrations/tenant/2026_12_01_000001_create_cache_table.rs
laravel::cache::tables!();
```

Leave `DB_CACHE_CONNECTION` and `DB_CACHE_LOCK_CONNECTION` unset. Setting them sends every tenant's values to one database.

## Stores every tenant shares

Redis, and the other stores that aren't a database, hold one value for each key. Two tenants that cache `"report"` would share it. Put the tenant in the key with `tenancy::cache::key`:

```rust
use laravel::cache;

let key = tenancy::cache::key("report");

let report: Option<Report> = cache::get(&key).await?;
```

Inside the `acme` tenant, the key is `tenant:acme:report`. In the central context, it's `report`, unchanged. Use it for [atomic lock](https://laravel.com/rust/docs/cache#atomic-locks) names in the same way.

::: warning This one is on you
Nothing stops a key without `tenancy::cache::key` from being shared between tenants on these stores. If every tenant must have a cache of its own without any code remembering to ask, use the database store.
:::

## Redis

Redis is the same: every tenant shares your server, and a key holds one value. When you use `laravel::redis` yourself, put the tenant in each key with `tenancy::redis::key`:

```rust
use laravel::redis;

redis::incr(&tenancy::redis::key("visits"), 1).await?;
```

Inside the `acme` tenant, the key is `tenant:acme:visits`. In the central context, it's `visits`, unchanged. Use it for the names of lists, sets, and channels too.

::: warning This one is on you
Laravel Rust has no way for a package to put a prefix on every Redis command, so a key without `tenancy::redis::key` is shared between tenants.
:::

## What Laravel keeps in the cache for you

Some of Laravel's own features keep their state in your default cache store, under keys that don't name the tenant. On a store every tenant shares, they're shared too:

- **Password resets.** A reset token is kept under the user's ID. Where two tenants each have a user `1`, a token issued at one tenant is accepted at the other.
- **Rate limits and debounced jobs**, unless you put the tenant in their keys. For routes, the package's [`Throttle`](/guide/central#rate-limits) does it for you.

With the database store these are kept in each tenant's own database, so use it when tenants have users of their own.

`laravel::cache::memo()` remembers what it reads for the rest of the request. A value a global middleware reads before the tenant is identified is the central one, and the tenant's handler gets it back. Don't read the memoized cache in a global middleware.

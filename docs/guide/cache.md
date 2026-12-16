# Cache

Whether cached values are isolated automatically depends on which cache driver you use.

## The database store

With `CACHE_STORE=database` in `database` or `schema` isolation mode, caching is isolated automatically. The database cache store uses the `cache` table on the default connection, which points to the active tenant's database or schema during tenant requests. Each tenant gets its own cache, and the central app gets its own as well.

::: warning With shared tables, the database store is shared too
In `TENANCY_ISOLATION=rows` mode, every tenant shares the central database and therefore shares one `cache` table. Treat it like a [shared cache store](#stores-every-tenant-shares) and prefix your keys with `tenancy::cache::key`.
:::

Add the cache tables to your tenant migrations the same way you do in your central migrations:

```rust
// database/migrations/tenant/2026_12_01_000001_create_cache_table.rs
laravel::cache::tables!();
```

Leave `DB_CACHE_CONNECTION` and `DB_CACHE_LOCK_CONNECTION` unset. Setting them routes every tenant's cache entries to a single database.

## Stores every tenant shares

Redis and other non-database cache stores share one keyspace across all tenants. If two tenants both cache `"report"`, they will overwrite each other. Prefix keys with `tenancy::cache::key`:

```rust
use laravel::cache;

let key = tenancy::cache::key("report");

let report: Option<Report> = cache::get(&key).await?;
```

Inside the `acme` tenant whose primary key is `7`, this returns `tenant:acme:7:report`. In the central context, it returns `report` unchanged. Use the same helper for [atomic lock](https://laravel.com/rust/docs/cache#atomic-locks) names.

These stores aren't prefixed for you. A store that prefixed every key on its own would have to wrap your Redis or memory store, and Laravel Rust 0.4 gives a package no way to wrap another store with its locks intact. Worse, `cache::memo()` remembers values by the key you pass, before any store sees it: with the prefix only in the store, a value memoized on one side of tenant identification would be handed to the other side, central to tenant or tenant to central. `tenancy::cache::key` puts the tenant in the key you pass, so a memo never crosses. Call it yourself.

The primary key is in the name so that a new tenant given a deleted tenant's key starts with an empty cache, instead of reading what the old tenant left behind.

::: warning This one is on you
Any cache key written without `tenancy::cache::key` is shared across all tenants on shared stores. If you want automatic isolation without remembering to prefix keys, use the database cache store.
:::

## Redis

Direct `laravel::redis` commands share one Redis instance across all tenants. Prefix keys with `tenancy::redis::key`:

```rust
use laravel::redis;

redis::incr(&tenancy::redis::key("visits"), 1).await?;
```

Inside the `acme` tenant whose primary key is `7`, this returns `tenant:acme:7:visits`. In the central context, it returns `visits` unchanged. Use it for lists, sets, and pub/sub channels too.

::: warning This one is on you
Laravel Rust does not currently let packages attach an automatic prefix to every Redis command, so keys written without `tenancy::redis::key` are shared between tenants.
:::

## What Laravel keeps in the cache for you

A few built-in Laravel features store state in your default cache store using keys that do not include a tenant prefix. On a shared store, those keys collide across tenants:

- Password reset tokens are keyed by user ID. If two tenants both have a user with ID `1`, a reset token issued for one tenant would be accepted by the other.
- Rate limits and debounced jobs share counters unless you prefix their keys. For route rate limiting, use the package's [`Throttle`](/guide/central#rate-limits) middleware, which handles this automatically.
- Login throttles (`auth.attempt(..).throttle(..)`) count by email and IP alone, so a login at one tenant clears the count at another. See [Login attempts](/guide/central#login-attempts).
- Unique jobs lock by job name and `unique_id` alone. See [Unique jobs](/guide/queues#unique-jobs).

Because the database cache store keeps these tables inside each tenant's own database, use `CACHE_STORE=database` whenever tenants have their own `users` table.

Note on `laravel::cache::memo()`: memoized reads last for the entire request, on both sides of tenant identification. If prepended global middleware reads a memoized key before identification, the tenant's handler gets that central value; if the handler reads one, prepended middleware gets the tenant's value after the response. Laravel Rust gives packages no way to clear the memos when the tenant is identified, so never read the same `cache::memo()` key in global middleware that runs around identification and in the tenant's handlers.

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

Leave `DB_CACHE_CONNECTION` unset. Setting it routes every tenant's cache entries to a single database. In `schema` isolation, give `DB_CACHE_TABLE` a name without a schema too: `shared.cache` would be one table for every tenant. `DB_CACHE_LOCK_CONNECTION` does the same for locks: [unique jobs](/guide/queues#unique-jobs) need it set to your central connection, and every tenant's locks then share one set of names, so name your own locks with `tenancy::cache::key`.

## Stores every tenant shares

Redis and other non-database cache stores share one keyspace across all tenants. If two tenants both cache `"report"`, they will overwrite each other. Prefix keys with `tenancy::cache::key`:

```rust
use laravel::cache;

let key = tenancy::cache::key("report");

let report: Option<Report> = cache::get(&key).await?;
```

Inside the `acme` tenant whose primary key is `7`, this returns `tenant:acme:7:report`. In the central context, it returns `report` unchanged. Use the same helper for [atomic lock](https://laravel.com/rust/docs/cache#atomic-locks) names.

Build the key inside the tenant's work, where you use it. A key built centrally, such as in `tenancy::central` before `run`, is the central key, and the tenant's work then reads and writes what every tenant shares. With [strict mode](/guide/central#strict-mode) on, building a key outside both a tenant's work and `tenancy::central` panics instead.

```rust
// Shared by every tenant: the key was built centrally.
let key = tenancy::central(async { tenancy::cache::key("report") }).await;
acme.run(async { cache::put(&key, &report, ttl).await }).await?;
```

```rust
// Kept to acme.
acme.run(async { cache::put(&tenancy::cache::key("report"), &report, ttl).await }).await?;
```

These stores aren't prefixed for you. A store that prefixed every key on its own would have to wrap your Redis or memory store, and Laravel Rust 0.4 gives a package no way to wrap another store with its locks intact. Worse, `cache::memo()` remembers values by the key you pass, before any store sees it: with the prefix only in the store, a value memoized on one side of tenant identification would be handed to the other side, central to tenant or tenant to central. `tenancy::cache::key` puts the tenant in the key you pass, so a memo never crosses. Call it yourself.

The primary key is in the name so that a new tenant given a deleted tenant's key starts with an empty cache, instead of reading what the old tenant left behind.

::: warning This one is on you
Any cache key written without `tenancy::cache::key` is shared across all tenants on shared stores. If you want automatic isolation without remembering to prefix keys, use the database cache store.
:::

### Flushing

`cache::flush()` empties the whole store. On a shared store, a tenant's work that flushes the cache clears every tenant's entries and the central app's too. The prefix doesn't help here. To clear one tenant's values, `forget` its keys, or use the database store in `database` or `schema` isolation, with no `DB_CACHE_CONNECTION` and, in `schema` isolation, a `DB_CACHE_TABLE` that doesn't name its schema. A tenant's flush then empties only its own `cache` table.

With a failover store, `flush()` and `forget()` reach only the first store that's working. A value written to a later store while the first was down can come back in the next outage, as Laravel's [failover store](https://github.com/laravel/rust-framework/blob/0.x/docs/cache.md#failing-over) explains.

### `tenants:check` warns about shared stores

[`tenants:check`](/guide/commands#tenants-check) looks at your default cache store, and at each store it fails over to, and warns about:

- `cache-shared`: a store every tenant shares, such as memory, Redis or a custom store, or the database store in `rows` mode.
- `cache-pinned`: a database store that keeps every tenant's entries in one place: with `DB_CACHE_CONNECTION` set, or in `schema` isolation with a `DB_CACHE_TABLE` that names its schema, such as `shared.cache`. If you unset `DB_CACHE_CONNECTION`, the store's locks move with it, so set `DB_CACHE_LOCK_CONNECTION` to your central connection to keep [unique jobs](/guide/queues#unique-jobs) working.
- `cache-locks-pinned`: a database store that keeps every tenant's locks under one set of names: with `DB_CACHE_LOCK_CONNECTION` set, or in `schema` isolation with a `DB_CACHE_LOCK_TABLE` that names its schema. Unique jobs need their locks on your central connection, so keep `DB_CACHE_LOCK_CONNECTION` set to it, and name your locks with `tenancy::cache::key`. Naming the lock table's schema alone doesn't pick a connection: with strict mode on, a worker can't release a unique job's lock outside the tenant's work, and the job isn't dispatched again until the lock expires.
- `cache-failover-shared`: a failover store that falls back from a tenant's own database store to a shared one, so values written while the database is down are shared.

Laravel keeps a failover store's locks in its first store only, so the lock warnings, and the mention of unique-job locks, are about that store.

The settings named here are the ones Laravel reads for its `database` store. For a database store you define yourself, such as `DatabaseStore::new().connection("central")`, the warning names the store and the call to change instead.

They're warnings: a shared store is fine when every key goes through `tenancy::cache::key` and your tenants don't have users of their own. They don't change the exit code.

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

- Password reset tokens are kept under a key made from the user's ID alone. If two tenants both have a user with ID `1`, a reset asked for at one tenant replaces the other tenant's outstanding link, or is held back for a minute because the other tenant just sent one. A link from one tenant also works at the other when that user has the same email address at both.
- Rate limits and debounced jobs share counters unless you prefix their keys. For route rate limiting, use the package's [`Throttle`](/guide/central#rate-limits) middleware, which handles this automatically.
- Login throttles (`auth.attempt(..).throttle(..)`) count by email and IP alone, so a login at one tenant clears the count at another. See [Login attempts](/guide/central#login-attempts).
- Unique jobs lock by job name and `unique_id` alone. See [Unique jobs](/guide/queues#unique-jobs).

Because the database cache store keeps these tables inside each tenant's own database, use `CACHE_STORE=database` whenever tenants have their own `users` table.

Note on `laravel::cache::memo()`: memoized reads last for the entire request, on both sides of tenant identification. If prepended global middleware reads a memoized key before identification, the tenant's handler gets that central value; if the handler reads one, prepended middleware gets the tenant's value after the response. Laravel Rust gives packages no way to clear the memos when the tenant is identified, so never read the same `cache::memo()` key in global middleware that runs around identification and in the tenant's handlers.

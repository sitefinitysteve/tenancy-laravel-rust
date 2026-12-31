# Cache

Pick one of the package's tenant stores as your cache store, and every value and lock is kept apart by tenant without a prefix of your own:

```ini
CACHE_STORE=tenant-database
CACHE_PREFIX=acme_production_
```

```rust
use laravel::cache;

// Inside acme's request, job or `run` block: acme's report, and no one else's.
let report: Option<Report> = cache::get("report").await?;
```

::: warning Check your unique and debounced jobs first
On stock Laravel with a tenant store as your default, a queued job marked `unique` that a tenant dispatches stays locked for good once it has run, so later dispatches of it are dropped. One marked `unique_for` stays locked until the lock expires, and `debounce_for` may not hold any job back. Read [Queued jobs](#queued-jobs) before you switch.
:::

## Tenant stores

The package registers three cache stores. Each works like the Laravel store it's named after, but each name it's given is kept under the work that uses it: the tenant's key and primary key in a tenant's work, and `central` in central work. Two tenants that cache `"report"`, and the central app, each get their own. `put_many`, `many`, `remember`, counters and the rest of the `laravel::cache` calls work the same way.

| Store | Keeps its entries | Use it for |
| --- | --- | --- |
| `tenant-memory` | In this process only, as `memory` does | One server, or values each process can rebuild |
| `tenant-database` | In the `cache` and `cache_locks` tables on your central connection | Every server sharing one cache, without Redis |
| `tenant-redis` | In Redis, on your `redis` cache store's connections | Every server sharing one cache, on Redis. Needs the [`redis` feature](#tenant-redis) |

[Atomic locks](https://github.com/laravel/rust-framework/blob/0.x/docs/cache.md#atomic-locks) are kept apart the same way. A lock taken as acme is acme's: globex taking a lock of the same name gets its own, and a lock token from acme, restored as globex with `cache::restore_lock`, can't refresh or release acme's lock. A lock and a value with the same name don't touch each other.

The primary key is in the name so that a new tenant given a deleted tenant's key starts with an empty cache and no locks, instead of what the old tenant left behind.

Use a tenant store by name too, with your own default left as it is:

```rust
let local = cache::store("tenant-memory")?;
local.put("report", &report, ttl).await?;
```

Don't define a store of your own under one of these three names, or register a driver under one: the application refuses to boot with a store of the same name, and Laravel lets a driver of your own replace the package's without an error.

### `tenant-database`

`tenant-database` keeps every tenant's entries, and central's, in your central database, so every server and worker shares them. It works in every [isolation mode](/guide/isolation-modes), `rows` included. Add Laravel's cache tables to your central migrations, in `database/migrations`:

```rust
// database/migrations/2026_12_01_000001_create_cache_table.rs
laravel::cache::tables!();
```

It always uses the `cache` and `cache_locks` tables on your central connection, and ignores the `DB_CACHE_*` settings that Laravel's own `database` store reads. Keep those tables for this store: Laravel's `database` store on the same tables would share them, and flushing it would empty them.

On PostgreSQL and MySQL, locks are written on a connection of their own, outside any transaction your work has open, as Laravel's `database` store does, so other work sees a lock as soon as it's taken. Work that takes a lock inside a transaction holds two pooled connections for a moment, so leave your central connection's pool some room beyond the transactions you run at once.

Names are stored so you can read them: acme's `report` is `acme_production_:tenant-database:tenant:acme:7:value:report`. Upper case letters, spaces, accents and other characters are written as `~` and two hex digits, so every database tells `Report`, `report` and `report ` apart, whatever its collation. A name longer than 255 characters once stored is refused with an error, and a `put_many` with one writes nothing. Laravel Rust 0.7 hashes long names in its own `database` store. The `tenant-database` limit still applies.

### `tenant-redis`

`tenant-redis` needs the package's `redis` feature, which turns on Laravel's Redis support too:

```toml
tenancy = { package = "tenancy-laravel-rust", version = "0.25", features = ["redis"] }
```

It uses the value and lock connections of your `redis` cache store, so its entries go wherever your Redis cache settings send them. The application refuses to boot when `tenant-redis` is in use without the feature, without a `redis` cache store, or with a connection your Redis settings don't define.

When you call `cache::many`, the store sends up to 64 individual `GET` commands at a time over Laravel's shared connection. You get the values in the order you asked for them, including duplicates and misses. An error fails the whole read. The commands can use different Redis Cluster slots. The batch is not an atomic snapshot.

For large values or a slow connection, use smaller groups of keys so the replies fit within the connection's response timeout. Measure with your own payloads. The package still sends one command per key.

A lifetime is kept to the millisecond. A lock held for good, as a [unique job's](/guide/queues#unique-jobs) is, gets no expiry. `tenant-redis` can't be [flushed](#flushing), even centrally, and pruning it does nothing, since Redis expires keys itself.

Its keys sit in the same Redis databases as your `redis` store's. Laravel's `redis` store flushes with `FLUSHDB`, so `cache::store("redis")?.flush()` deletes every tenant's `tenant-redis` values, along with anything else in that database. When values and locks share a database, as they do with `REDIS_CACHE_LOCK_CONNECTION=cache`, it deletes every lock too. Give the `redis` cache connection a Redis database of its own with `REDIS_CACHE_DB` (database 1 by default), keep everything else out of it, and flush the `redis` store only when you mean to clear every tenant's values. A database number in `REDIS_URL`, such as `redis://redis.internal:6379/0`, overrides `REDIS_CACHE_DB` and puts both connections in that database, so leave it out of the URL:

```ini
REDIS_URL=redis://redis.internal:6379
REDIS_DB=0
REDIS_CACHE_DB=1
```

### A cache prefix of your own

`tenant-database` and `tenant-redis` need a `CACHE_PREFIX` that no other application on the same database or Redis uses. Their names start with it, and it's what keeps one application's central flush off another's entries. The application refuses to boot without one when either store is in use.

### Where you can use it

A tenant store works out whose entries to use on every call, from the work making it. It never guesses. It returns an error instead of reading central entries when the work is neither a tenant's nor central:

- A queued job that carries a tenant, before its `TenantAware` middleware runs. Use the cache in the job's handler.
- Work with [strict mode](/guide/central#strict-mode) on, outside a tenant's work and `tenancy::central`. Wrap central cache work in `tenancy::central`.
- Prepended global middleware that runs after the request's tenant was identified, but no longer on its connection. Run it inside `tenancy::central(..)` or as the tenant.
- A single store call started in one tenant's work and finished in another's.

Laravel's own cache calls refuse a task started with raw `tokio::spawn`, before any store is reached.

Keep cache futures and lock handles in the work that started them. Laravel makes several store calls for some operations, such as `remember`, which reads, runs your callback and then writes. The store checks each call, but not the work between them: a `remember` future moved from acme's work to globex's would write what acme's callback read into globex's cache.

### Flushing

`cache::flush()` on a tenant store is refused in a tenant's work, in a `tenancy::central` block inside a tenant's work, and in a job a tenant dispatched without `TenantAware`. From central work outside every tenant's, such as a console command:

- `tenant-memory` clears every value it holds in this process: central's and every tenant's.
- `tenant-database` deletes every value stored under this application's prefix and this store's name: central's and every tenant's. Another application's entries, and another store's, stay.
- `tenant-redis` refuses, since only Redis-wide commands could find every tenant's names.

Locks are kept, so work that holds one keeps it. Other stores aren't touched. To clear one tenant's values, `forget` its keys.

### Failing over

A [failover store](https://github.com/laravel/rust-framework/blob/0.x/docs/cache.md#failing-over) can fail over between tenant stores, such as from `tenant-redis` to `tenant-database`. One that mixes a tenant store with a store every tenant shares, even through a failover store inside it, is refused at boot: an operation a tenant store refuses, such as a tenant's flush, would move on to the shared store.

In strict mode, keep Laravel's built-in `failover` out of `CACHE_STORE`. It tries `database`, then `memory`. Even when the database is healthy, an idle worker's unscoped signal read fails. Laravel skips that store for ten seconds across the process. During that time, two tenant jobs using the same key can read each other's values in memory.

From 0.22, the application refuses to boot in strict mode if the default mixes a database store that follows the current connection with a shared or unknown store, even through nested failover. This includes a database store pinned to a connection or, in schema mode, to a schema. A named lock connection alone doesn't pin values. The built-in failover store can stay defined. Don't select it by name for tenant data either.

Failover keeps Laravel's limits:

- Reads, `forget` and counters go to the first store that's working, so a value written to a later store while the first was down can come back in the next outage.
- A central flush clears only the first store that's working.
- Locks are kept in the first store only.
- A counter that isn't an integer, or would overflow, in `tenant-database` or `tenant-redis` counts as that store failing, so the next store is tried. Laravel gives packages no way to mark the error as the value's fault.

Keep password resets, login throttles and rate limits on one persistent store rather than a failover store, so an outage can't reset their counts.

### Queued jobs

With the [optional queue component](/guide/queue-cache), you can keep a tenant default and use a separate Redis store for queue locks, markers, counters and signals. Include the tenant in `unique_id` and `debounce_id`. The limitations below apply **without** that selection.

Laravel takes a [unique job's](/guide/queues#unique-jobs) lock, and a [debounced job's](/guide/queues#debounced-jobs) marker, in your default cache store. On a tenant store, a tenant's dispatch takes them as the tenant, but a queue worker checks and releases them before and after the job, where it isn't running as the tenant. This applies to jobs on a queue, not to the `sync` connection, which releases the lock as the tenant, or to jobs in a batch, which Laravel never makes unique:

- A job marked `unique` stays locked for good once it has run, whether it succeeded or failed, and every later dispatch of it by that tenant is dropped.
- A job marked `unique_for` stays locked until the lock expires, however soon it finishes.
- A job marked `debounce_for` runs for every dispatch: the worker's check for a later dispatch can't read the tenant's marker.
- In a [chain](https://github.com/laravel/rust-framework/blob/0.x/docs/queues.md#job-chains), a later link that's unique or debounced stops the chain: the worker dispatches the next link outside the tenant, where the tenant store refuses the link's lock, so the link before it is retried until it fails. Its handler runs again on each retry, so make chained jobs idempotent, as Laravel advises.

Central jobs release their locks as usual, unless [strict mode](/guide/central#strict-mode) is on. The worker never releases or reads a tenant's lock or marker for another tenant, or central's for a tenant.

For unique jobs with a database or schema per tenant, you can [share just the locks](#strict-mode). Don't switch the default cache to a shared store to get queue features. Laravel's [password resets, login throttles and rate limits](#what-laravel-keeps-in-the-cache-for-you) would share it too.

#### SQS and Laravel Cloud overflow

An SQS or Laravel Cloud queue connection can keep payloads too large for SQS in a cache store (`SQS_OVERFLOW_ENABLED`, or `CLOUD_QUEUE_OVERFLOW_ENABLED` on Laravel Cloud). The worker reads the payload before it knows the job's tenant, so the store has to be one every worker process reads the same way. The application refuses to boot when the overflow uses a tenant store, including your default store when the overflow names none, or, with `database` or `schema` isolation, Laravel's `database` store on the work's own connection, which keeps a tenant's payloads in the tenant's database. Laravel's `memory` store doesn't work either, since each worker process has its own, and neither does `discard`, which keeps nothing.

Laravel Rust 0.7 keeps the overflow payload for the job’s delay plus 14 days. Give it Redis, or a database store of its own on your central database. A worker can take the message the moment it's sent, so the store must read from the writer: with read replicas, a replica that's behind would hand the worker nothing. Give the store a copy of your central connection without its replicas:

```rust
use laravel::config::cache::DatabaseStore;

Application::configure().with_config(|config, _| {
    let central = config.database.default.clone();
    let mut writer = config.database.connections[&central].clone();
    writer.read = None;
    config.database.add_connection("central_writer", writer);
    config.cache.add_store(
        "payloads",
        DatabaseStore::new()
            .connection("central_writer")
            .table("queue_payloads")
            .lock_table("queue_payload_locks"),
    );
})
```

```ini
SQS_OVERFLOW_STORE=payloads
```

If you set the connection up in code, name the store there instead: `SqsQueue::new().overflow(SqsOverflow::new().store("payloads"))`.

Create the two tables in a central migration, with the same columns as Laravel's `cache` and `cache_locks` tables. On Laravel Cloud, pick the store as the managed queue's overflow store in Laravel Cloud. `CLOUD_QUEUE_OVERFLOW_STORE` counts only when the overflow isn't set up there.

#### Strict mode

Stock Laravel Rust 0.7.0 reads queue signals from the default cache before it takes a job. Even with `QUEUE_CONNECTION=redis`, a worker can exit successfully after logging that it couldn't read the restart signal and paused queues. It can still take jobs from a queue you meant to pause.

For working controls under strict mode, see our [community queue component](/guide/queue-cache). Laravel merged a [queue cache selector](https://github.com/laravel/rust-framework/pull/1679) after 0.7.0. The [reproduction steps](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/proposals/queue-cache.md), table and lock workaround below describe stock Laravel Rust 0.7.0.

With [strict mode](/guide/central#strict-mode), a tenant store and Laravel's `database` store without a named value connection both refuse those reads. Run `tenants:check` before deploying workers. The warning `cache-queue-signals` covers both setups, including a failover store where every choice refuses the read.

| Operation | Laravel Rust 0.7.0 with either default under strict mode |
| --- | --- |
| Redis job delivery | Works. Put `TenantAware` on every job that uses tenant data. |
| `queue:pause`, `queue:continue`, `queue:restart` | Commands fail and workers can't read the signals. Stop or restart workers through your process supervisor. |
| `max_errors` | Neither errors nor interrupted attempts count. Set `tries` or `retry_for` to bound retries. |
| Unique jobs and chains | A tenant store can't release the lock. The database store can use a named lock connection as shown below. |
| Debounced jobs | The worker can't check the tenant's marker. Don't rely on suppression. |
| Scheduler locks | Use [a named scheduler store](#the-scheduler). |

With `database` or `schema` isolation and Laravel's database cache, keep values on each tenant's connection and share only locks. For a central connection named `central`:

```ini
TENANCY_STRICT=true
CACHE_STORE=database
DB_CACHE_LOCK_CONNECTION=central
```

Leave `DB_CACHE_CONNECTION` unset. Put the tenant in every [unique ID](/guide/queues#unique-jobs) and application lock name with `tenancy::cache::key`. The worker can release one link's lock before the next link takes it. Signals and error counts are values, so this setting doesn't help them.

Laravel also uses the lock connection to decide when to prune expired entries. With shared locks, one tenant's cleanup can postpone another's. An unscoped worker can take the pruning lock and then fail to read values. If you use shared locks, plan to prune each tenant's cache in its own scope.

With `rows` isolation, keep a [tenant store](#tenant-stores) as the default. The database store would share values too. In every mode, keep the worker outside `tenancy::central`. Giving the whole worker central access would let a job missing its middleware query central data.

#### The scheduler

The scheduler takes its overlap locks the same way, outside any tenant. With strict mode on, a tenant store refuses them, and so does Laravel's `database` store unless its locks use a named connection, so a task marked `without_overlapping` or `on_one_runner` doesn't run. That includes the package's own scheduled commands, such as `provisioning:dispatch`. Give the scheduler a store of its own on the central connection by name, with its own tables:

```rust
use laravel::config::cache::DatabaseStore;

Application::configure()
    .with_config(|config, _| {
        let central = config.database.default.clone();
        config.cache.add_store(
            "scheduler",
            DatabaseStore::new()
                .connection(central)
                .table("scheduler_cache")
                .lock_table("scheduler_cache_locks"),
        );
    })
    .with_schedule(|schedule, _| {
        schedule.use_cache("scheduler");
    })
```

Create the two tables in a central migration, with the same columns as Laravel's `cache` and `cache_locks` tables. Laravel's `redis` store works too, with `schedule.use_cache("redis")`.

### Your own store

Wrap a store of your own in `tenancy::cache::TenantStore` to keep its entries apart the same way. Register it as a cache driver, then add a store that uses it:

```rust
use laravel::config::cache::StoreConfig;

Application::configure()
    .with_config(|config, _| {
        config.cache.add_store("reports", StoreConfig::custom("tenant-reports"));
    })
    .with_services(|app| {
        app.cache().extend("tenant-reports", |_app, _definition| async {
            Ok(tenancy::cache::TenantStore::new(ReportsStore::connect()))
        });
    })
```

Your store gets each key with the tenant in front of the name Laravel gave it, so it needs no prefix of its own. Those names are only as far apart as your store keeps them:

- Give each wrapped store, in each application, a namespace of its own in its backend. Two wrapped stores sharing one get the same names.
- Keep every name exactly as it's given: never shorten it, or change its case unless the backend tells names apart by case.
- Let nothing else write in that namespace.

A wrapped store can't be flushed, even centrally, since its backend may hold more than this store's entries, and pruning it does nothing. [`tenants:check`](#tenants-check-warns-about-shared-stores) can't look inside your driver, so it says it couldn't check a store you wrap.

### Memoized values

`cache::memo()` remembers values by the key you pass it, before any store sees the key. A request's memos last on both sides of tenant identification. So with the tenant only in the store's names, a value memoized by prepended middleware before identification would be handed to the tenant's handler. Put the tenant in the key you pass, with `tenancy::cache::key`, on every read and write of a memoized value:

```rust
let key = tenancy::cache::key("theme");

cache::memo()?.get::<String>(&key).await?;
cache::put(&key, &theme, ttl).await?;
```

On a tenant store the name then carries the tenant twice. That's harmless. Three rules keep memos apart:

- Build the key inside the work that uses it, never in one tenant's work for another's. After identification, read central memos inside `tenancy::central(..)`.
- Keep the `tenant:` start of a key for the keys `tenancy::cache::key` builds. In central work it leaves a key unchanged, so a central key spelled `tenant:acme:7:theme` would be the memo acme's handler reads.
- Never memoize under a central key a caller chose, such as one from a request.

Prefer plain `get` or `remember` unless you need request memoization.

## The database store

With Laravel's `database` store (`CACHE_STORE=database`) in `database` or `schema` isolation mode, caching is isolated automatically. The store uses the `cache` table on the default connection, which points to the active tenant's database or schema during tenant requests. Each tenant gets its own cache, and the central app gets its own as well.

::: warning With shared tables, the database store is shared too
In `TENANCY_ISOLATION=rows` mode, every tenant shares the central database and therefore shares one `cache` table. Use [`tenant-database`](#tenant-database), or treat it like a [shared cache store](#stores-every-tenant-shares) and prefix your keys with `tenancy::cache::key`.
:::

Add the cache tables to your tenant migrations the same way you do in your central migrations:

```rust
// database/migrations/tenant/2026_12_01_000001_create_cache_table.rs
laravel::cache::tables!();
```

Leave `DB_CACHE_CONNECTION` unset. Setting it routes every tenant's cache entries to a single database. In `schema` isolation, give `DB_CACHE_TABLE` a name without a schema too: `shared.cache` would be one table for every tenant. `DB_CACHE_LOCK_CONNECTION` does the same for locks: [unique jobs](/guide/queues#unique-jobs) need it set to your central connection, and every tenant's locks then share one set of names, so name your own locks with `tenancy::cache::key`.

## Stores every tenant shares

Laravel's own Redis, memory and other non-database cache stores share one keyspace across all tenants. If two tenants both cache `"report"`, they will overwrite each other. Prefix keys with `tenancy::cache::key`:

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

These stores aren't prefixed for you: use a [tenant store](#tenant-stores) for that. The primary key is in the name so that a new tenant given a deleted tenant's key starts with an empty cache, instead of reading what the old tenant left behind.

::: warning This one is on you
Any cache key written without `tenancy::cache::key` is shared across all tenants on shared stores. If you want automatic isolation without remembering to prefix keys, use a tenant store.
:::

### Flushing a shared store

`cache::flush()` empties the whole store. On a shared store, a tenant's work that flushes the cache clears every tenant's entries and the central app's too. The prefix doesn't help here. To clear one tenant's values, `forget` its keys, or use the database store in `database` or `schema` isolation, with no `DB_CACHE_CONNECTION` and, in `schema` isolation, a `DB_CACHE_TABLE` that doesn't name its schema. A tenant's flush then empties only its own `cache` table.

With a failover store, `flush()` and `forget()` reach only the first store that's working. A value written to a later store while the first was down can come back in the next outage, as Laravel's [failover store](https://github.com/laravel/rust-framework/blob/0.x/docs/cache.md#failing-over) explains.

### `tenants:check` warns about shared stores

[`tenants:check`](/guide/commands#tenants-check) looks at your default cache store, and at each store it fails over to. It knows the tenant stores by their driver, whatever you name the store, and treats them as isolated. It warns about:

- `cache-shared`: a store every tenant shares, such as memory, Redis, the database store in `rows` mode, or a store whose driver it doesn't know. For a store it knows, it names the tenant store to use instead. For a driver of your own, it says it couldn't check it: review that your driver keeps tenants apart, as [Your own store](#your-own-store) describes.
- `cache-pinned`: a database store that keeps every tenant's entries in one place: with `DB_CACHE_CONNECTION` set, or in `schema` isolation with a `DB_CACHE_TABLE` that names its schema, such as `shared.cache`. If you unset `DB_CACHE_CONNECTION`, the store's locks move with it, so set `DB_CACHE_LOCK_CONNECTION` to your central connection to keep [unique jobs](/guide/queues#unique-jobs) working. Or use `tenant-database`.
- `cache-locks-pinned`: a database store that keeps every tenant's locks under one set of names: with `DB_CACHE_LOCK_CONNECTION` set, or in `schema` isolation with a `DB_CACHE_LOCK_TABLE` that names its schema. Without a queue store, unique jobs need their locks on your central connection, so keep `DB_CACHE_LOCK_CONNECTION` set to it, and name your locks with `tenancy::cache::key`. Naming the lock table's schema alone doesn't pick a connection: with strict mode on, a worker can't release a unique job's lock outside the tenant's work, and the job isn't dispatched again until the lock expires.
- `cache-failover-shared`: a failover store that falls back from a tenant's own database store to a shared one, so values written while the database is down are shared.
- `cache-queue-signals` fails the check if the [selected queue store](/guide/queue-cache) cannot be read. Without a selection, it warns when [strict mode](#strict-mode) prevents queue workers from reading the default store outside a tenant.
- `cache-tenant-queue-locks`: queues still use the default and your default store is a tenant store, even through a failover store, so unique and debounced jobs behave as [Queued jobs](#queued-jobs) describes. A tenant store you use only by name doesn't get this warning.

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
Laravel Rust does not currently let packages attach an automatic prefix to every Redis command, so keys written without `tenancy::redis::key` are shared between tenants. [`tenant-redis`](#tenant-redis) covers the cache, not direct commands.
:::

For AI and semantic search embeddings, [point `AI_EMBEDDINGS_CACHE_STORE` at a tenant store](/guide/search#embedding-caches) (`tenant-database` or `tenant-redis`).

## What Laravel keeps in the cache for you

A few built-in Laravel features keep state in your default cache store, under keys with no tenant in them. A tenant store keeps them apart for you, since it names every key after the tenant: a password reset link, a login's attempts and a rate limit each belong to one tenant, even when two tenants have a user with the same ID and email.

On a store every tenant shares, those keys collide across tenants:

- Password reset tokens are kept under a key made from the user's ID alone. If two tenants both have a user with ID `1`, a reset asked for at one tenant replaces the other tenant's outstanding link, or is held back for a minute because the other tenant just sent one. A link from one tenant also works at the other when that user has the same email address at both.
- Rate limits and debounced jobs share counters unless you prefix their keys. For route rate limiting, use the package's [`Throttle`](/guide/central#rate-limits) middleware, which handles this automatically.
- Login throttles (`auth.attempt(..).throttle(..)`) count by email and IP alone, so a login at one tenant clears the count at another. See [Login attempts](/guide/central#login-attempts).
- Unique jobs lock by job name and `unique_id` alone. See [Unique jobs](/guide/queues#unique-jobs).

On a shared store, use `CACHE_STORE=database` in `database` or `schema` isolation whenever tenants have their own `users` table, since it keeps these entries inside each tenant's own database.

Note on `laravel::cache::memo()`: memoized reads last for the entire request, on both sides of tenant identification, on every store. Laravel Rust gives packages no way to clear the memos when the tenant is identified, so use `tenancy::cache::key` for every memoized key, as [Memoized values](#memoized-values) shows.

## Comparing identities

Compare the tenant primary key on your record with `tenancy::id()` inside tenant work. Check for `Some` first. Do not parse a cache prefix. The ID describes the binding and does not check liveness.

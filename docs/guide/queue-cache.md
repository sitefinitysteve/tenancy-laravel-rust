# Queue cache for strict workers

With strict mode on, a worker has no tenant while it waits. Stock Laravel Rust 0.7.0 reads pause and restart signals from the default cache then. A tenant store or an unpinned database store refuses the read. Redis queue transport only moves the payload. You can still see a successful worker exit with warnings, a paused queue taking jobs, or three failures despite `max_errors = 1`.

Tenancy 0.27 offers an optional queue component for Laravel Rust 0.7.0 (use tag `v0.27.0`; use `v0.26.0` for Laravel Rust 0.6.0). Tag `v0.23.0` remains the component for Laravel Rust 0.5.0. The [ordinary installation](/guide/installation) still uses stock Laravel Rust 0.7.x.

::: info Community maintained
Laravel merged `app.queue().use_cache("redis")` in [rust-framework#1679](https://github.com/laravel/rust-framework/pull/1679) after 0.7.0. On 0.7.0 you still need the community component to use it. If you already use the 0.26.0 patch on Laravel Rust 0.6.0, move the patch tag to `v0.27.0` when upgrading to Laravel Rust 0.7.0; no configuration change is needed.
:::

## Install

Keep your existing Laravel features and pin `laravel-rust` to `=0.7.0` while you use this component. In the application dependencies, update the existing tenancy entry, retaining any other features. The `redis` feature enables Laravel's Redis support.

```toml
[dependencies]
tenancy = { package = "tenancy-laravel-rust", version = "0.29", features = ["redis"] }
```

Add the following to the **workspace root** Cargo.toml. In a single-package app this is the same file. Merge the line into an existing patch table if you have one. Cargo ignores patches declared by dependencies.

```toml
[patch.crates-io]
laravel-rust-queue = { git = "https://github.com/sitefinitysteve/tenancy-laravel-rust", tag = "v0.27.0" }
```

In your existing application builder in `src/app.rs`, register the same store on every dispatcher, worker and command host.

```rust
use laravel::Application;

Application::configure().with_services(|app| {
    app.queue().use_cache("redis");
});
```

The argument is a **cache store name**. Select a built-in Redis store. Unknown names, a blank cache prefix, missing Redis support or connections, and other store types (including tenant and failover stores) stop startup. Leave the Redis driver and selected store in place. Don't replace them at runtime.

## Separate the data

For example, an application with a PostgreSQL schema per tenant, tenant cache tables and an unused Redis database 1 can use these settings. Keep your existing app-specific prefix and transport settings when upgrading. Leave `DB_CACHE_CONNECTION` unset.

```ini
TENANCY_STRICT=true
CACHE_STORE=database
CACHE_PREFIX=bookings_production_
QUEUE_CONNECTION=redis
REDIS_URL=redis://127.0.0.1:6379
REDIS_QUEUE_CONNECTION=default
REDIS_DB=0
REDIS_CACHE_CONNECTION=cache
REDIS_CACHE_LOCK_CONNECTION=cache
REDIS_CACHE_DB=1
```

| Data | Where it belongs |
| --- | --- |
| User values, password resets, login attempts and application locks | Your isolated default cache. Keep `database` unpinned in database or schema mode. In rows mode use a [tenant store](/guide/cache#tenant-stores), such as `tenant-database`. |
| Redis jobs and reservations | The transport connection, database 0 here. |
| Restart, pause, error counts, interrupted attempts, unique locks and debounce | The selected shared cache. Both values and locks go to database 1 here. |
| Scheduler locks and SQS or Cloud overflow | Their [own settings](/guide/cache#the-scheduler) and [own storage](/guide/cache#sqs-and-laravel-cloud-overflow). |

A database number in `REDIS_URL` overrides both database settings. Leave it out. Flushing a Redis store clears its database regardless of prefix. Sharing with transport can destroy queued jobs. Losing controls can clear pauses, counts and locks. Use persistent, non-evicting storage. Separate databases on one server still share its outages.

If you already use `redis` for other work, including `tenant-redis`, leave its connections alone. Give controls their own connection and cache store instead. This example assumes standalone Redis and an unused database 2. Use standalone Redis with scripting enabled. The component requires multi-key operations for signal reads and atomic debounce windows. Redis Cluster is unverified.

```rust
use laravel::{Application, config::cache::RedisStore};

Application::configure()
    .with_config(|config, _| {
        let controls = config.redis.connections["cache"].clone().database(2);
        config.redis.add_connection("controls", controls);
        config.cache.add_store(
            "workers",
            RedisStore::new().connection("controls").lock_connection("controls"),
        );
    })
    .with_services(|app| {
        app.queue().use_cache("workers");
    });
```

Keep `TenantAware` on every tenant job. Build both kinds of ID inside the dispatching tenant's scope, including each chain link. For example, return `tenancy::cache::key(&self.record_id.to_string())` from `unique_id` or `debounce_id`. The key includes the tenant key and primary key, so one agency's record 7 can't suppress another's. Central jobs need their own distinct IDs. Application code must keep tenant data out of the shared store.

## Verify the build and configuration

```sh
cargo update -p laravel-rust-queue
cargo tree --locked -i laravel-rust-queue
cargo build --locked
cargo run --locked -- tenants:check --json
```

Look for one queue crate at 0.7.0 from the Git URL with `tag=v0.27.0`. Check the application lockfile into source control. An unused patch warning, a second framework version or a missing `use_cache` method means you should stop and check the workspace root and versions.

The component alone leaves stock behavior in place. With a store selected, `tenants:check` reads restart and global pause state and checks lock readability through the queue manager. A failed read of the selected store produces `cache-queue-signals` and a nonzero exit. Without a selection, the stock warning leaves the exit code unchanged. The probe writes nothing, so it can't prove write permissions or agreement between hosts. Check the output on each host.

On a disposable queue, pause from one host, dispatch one tenant job to that queue, and run a worker on another. Confirm the job stays pending. Continue and drain it, then verify exactly one tenant write and no central write.

```sh
cargo run --locked -- queue:pause probe
# Dispatch the test job to probe here.
cargo run --locked -- queue:work --queue=probe --stop-when-empty
cargo run --locked -- queue:continue probe
cargo run --locked -- queue:work --queue=probe --stop-when-empty
```

## Switch a running installation

1. Stop producers, including schedules and web dispatches. Drain old jobs, delayed retries and chains on the old build. Reconcile failed jobs and outstanding locks before replaying anything. Old payloads carry owners and IDs, not the store name.
2. Stop old workers with the supervisor. Record intended pauses. Deploy the same binary, store and prefix everywhere. Never put the worker in `tenancy::central` or share the default cache to get past a warning.
3. Verify the new build, reapply pauses and start workers before resuming producers. A healthy `queue:restart` lets active jobs finish. Have the supervisor start replacements.

## When Redis fails

Check the exit status of every command. Failed reads or writes can leave a command's outcome uncertain. A failed pause is no assurance that work stopped. On a failed signal read a configured worker stops reserving, waits for active jobs and exits unsuccessfully. Signals are polled. A reservation already in progress can still take a job, especially with blocking transport reads.

If a worker can't record a start or count a failure, check debounce state or release a lock before advancing a chain, it stops with an error. It leaves the job reserved until the transport lease expires. A reservation counts toward `tries` even if the handler never started. A replacement worker may exhaust the retry budget or repeat work that already ran. A retained running marker counts as an interruption.

Transport and control writes are separate. A cancelled dispatch or lost reply can leave an uncertain push or a debounce marker without a job. Failed cleanup can leave a stale count or a permanent unique lock. Monitor warnings, use idempotent handlers, bound retries and choose `unique_for` long enough for the queue delay and all attempts.

Stop producers and workers through the supervisor and disable automatic restarts during recovery. Restore Redis, check whether state was lost, reconcile jobs and locks, and reissue intended pauses before restarting. Verify the probe again. Never flush the store to recover one job.

## Roll back or return to Laravel

Repeat the drain and stop procedure. Remove the workspace patch and the queue call together, restore previous connection settings, and run the build and tree checks above. Expect the registry queue crate and [stock limitations](/guide/cache#strict-mode) again. Use supervisor controls and bounded retries. Keep the tenant cache isolated.

Keep your existing pins and check [the maintenance notes](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/compat/README.md) and release notes before updating Laravel.

We’ll document the migration once a Laravel release includes the selector and passes the worker tests. Follow those instructions to remove the patch and update the Laravel pin. Repeat the same checks before resuming work.

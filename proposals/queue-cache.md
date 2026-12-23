# Let queues use a named cache store

## Upstream status

Laravel closed [rust-framework#1430](https://github.com/laravel/rust-framework/issues/1430) as **not planned** on 23 December 2026. The issue has no explanation or suggested alternative. This proposal records the reproducer and the behavior any future replacement must preserve.

## Community implementation

Tenancy 0.23 offers a [Redis implementation](../compat/README.md) for applications pinned to Laravel Rust 0.5.0. See the [installation and rollback guide](../docs/guide/queue-cache.md). We maintain the component independently. Amend it if Laravel covers part of the behavior and retire it once an official replacement passes the regression suite.

The component rejects stores other than Redis at registration. A failed signal read stops reservations, drains active work and fails the worker command. `tenants:check` fails if the selected manager cannot read signals or locks. The probe writes nothing. Cache failures during a start check, error count, debounce read or chain lock release stop the worker with the job still reserved. Keep stock and configured tests separate.

## Reproduce on Laravel Rust 0.5.0

In the tenancy package, with Docker running, run `scripts/test-worker`. It starts PostgreSQL 18 and Redis on disposable ports, runs the real commands and removes both servers. The test application uses a PostgreSQL schema and login role per tenant, database sessions, strict tenancy, Redis queues and Laravel's database cache.

The smallest failing operation is an idle poll with these settings on the configured app.

```ini
TENANCY_STRICT=true
TENANCY_ISOLATION=schema
TENANCY_SCHEMA_ROLES=true
TENANCY_SCHEMA_USERS=true
SESSION_DRIVER=database
CACHE_STORE=database
QUEUE_CONNECTION=redis
```

```shell
cargo run -- queue:work --queue=rs-probe --stop-when-empty
```

The worker exits 0 but logs that it couldn't read the restart signal and paused queues twice. The cache tried the unnamed database connection, which strict mode deliberately leaves unavailable. The three control commands fail. A job with `tries = 3, max_errors = 1` runs three times when each attempt throws.

## Proposed call

```rust
use laravel::Application;

Application::configure().with_services(|app| {
    app.queue().use_cache("redis");
});
```

Give `laravel::queue::Drivers` a `use_cache` method like `Schedule::use_cache`. Keep the optional name in the application's queue manager. Resolve the selected repository for queue operations only. Without a selection keep the current default. Reject an unknown name at boot. Apply existing memory and discard checks to the selected store. Never fall back on a store error.

## Where to use it

In `laravel-rust-queue/src`, route these operations through one repository selector.

| Code | Operations |
| --- | --- |
| `queue/commands/control.rs` | `shared_store` for restart, pause and continue. `Signals::new` and `Signals::check` for the initial read and each poll. |
| `queue/worker.rs` | Every `Errors` operation, including the running marker, count and cleanup. |
| `queue/payload.rs` and `queue.rs` | `Unique::lock` and owner-checked `Payload::release_unique`. Keep the lock handoff on push, release before advancing a chain and release after terminal failure. |
| `queue/debounce.rs` | Claim, max wait, supersession, rollback and cleanup. |

Keep the configured SQS overflow repository, scheduler store, application cache and job middleware independent. Use the same queue store on every dispatcher and worker. Give it its own cache tables or Redis database, separate from application values and queue payloads. For database caches, use a writer connection so a lagging replica can't hide a fresh signal. Drain old jobs before switching so their lock owners and markers still resolve. On a shared store include the tenant key and primary key in each `unique_id` and `debounce_id`, including in chains.

## Why middleware can't do it

`Work::handle` reads signals before reservation. Each reservation runs in a separate task. The worker checks the error marker before the payload attempt and settles it after middleware returns. `Payload::finish` releases a unique link before dispatching its successor. Restoring the job's context values doesn't reenter its tenant. `TenantAware` checks the original tenant and binds it only around the handler.

A queue driver owns transport. A cache driver sees the operation and key without a caller identity. Neither can distinguish an infrastructure read from an unscoped application read. Putting the worker in a central scope would also give its jobs central access. A queue store needs no change to any database scope.

## Acceptance tests

Run [the stock tests](../tests/worker.rs) and [the consumer tests](../tests/worker/controls.rs) with `scripts/test-worker`. Keep these checks for any official replacement.

- Capture warnings for the idle worker and expect none. Pause a queue containing one job, run until empty and verify no write. Continue it, drain again and verify exactly one write.
- Hold the first job in its handler, enqueue a second and issue `queue:restart`. Release the handler. The worker should report the restart, finish the first job and leave the second for the next worker.
- Expect one failed attempt with `max_errors = 1`. Keep the missing-middleware and next-tenant assertions.
- Run the concurrent chains without `DB_CACHE_LOCK_CONNECTION`. Only one duplicate per tenant should win. The next link and a subsequent dispatch must acquire the same lock. Also check terminal failure, delayed retries, stale owners and debounced chains.
- Keep the scheduler on its own named store. Verify that it skips overlapping runs, elects one runner per minute and leaves application queries unscoped.

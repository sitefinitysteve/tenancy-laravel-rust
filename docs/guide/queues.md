# Queues

A job dispatched from a tenant request should run as that tenant. Laravel automatically carries the tenant key with the job, and you add one middleware line to restore the tenant's database connection when a worker runs it.

## Making a job tenant-aware

Laravel attaches the request's context (including the tenant's key) to every dispatched job, but queue workers still start on the central database connection. Add the `TenantAware` middleware to switch the job onto its tenant's connection:

```rust
use laravel::queue::{Queueable, job};
use tenancy::queue::TenantAware;

#[derive(Queueable)]
pub struct ExportProjects {
    pub requested_by: i64,
}

#[job]
impl ExportProjects {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let projects = Project::query().get().await?;

        // ...

        Ok(())
    }
}
```

Dispatch the job normally. When dispatched inside a tenant request or `tenant.run(..)`, it runs as that tenant; when dispatched from the central context, it runs centrally.

With [strict mode](/guide/central#strict-mode) enabled, any job without `TenantAware` fails instead of silently running against the central database.

The worker reloads the tenant from the central database on every attempt. If the tenant has been deleted, the job fails rather than running without a tenant. The job also stores the tenant's primary key alongside its tenant key, so if a deleted tenant's key is later reused by a new tenant, the old job still fails instead of running under the wrong tenant.

::: danger A job without `TenantAware` runs on your central database
Laravel Rust does not yet let packages register global job middleware, so you must add `TenantAware` yourself. Without it, a job that touches tenant data queries the central database instead, silently succeeding if a table with the same name exists there.

Workers log a warning whenever a tenant-dispatched job runs without `TenantAware`, naming both the job and the tenant. Note that the `sync` queue runs inline without a worker, so tests using `sync` will not emit this warning.
:::

If a tenant needs to dispatch a job that should run centrally (such as recording billing usage), wrap the dispatch in `tenancy::central`:

```rust
tenancy::central(async { RecordUsage { tenant_id }.dispatch().await }).await?;
```

## Give jobs IDs, not models

Laravel allows jobs to store model instances and automatically reloads them before running `handle`. However, that reload happens *before* job middleware runs, meaning it runs before `TenantAware` switches to the tenant's database. Any tenant model stored directly on a job struct is therefore loaded from the central database.

Pass the record's ID instead, and load the model inside `handle`:

```rust
#[derive(Queueable)]
pub struct ArchiveProject {
    pub project_id: i64,
}

#[job]
impl ArchiveProject {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let project = Project::find_or_fail(self.project_id).await?;

        // ...

        Ok(())
    }
}
```

::: danger A model in a tenant's job loads the central row with that ID
If your central database has a table with the same name (such as `users`), the job silently receives the central row. Laravel Rust does not yet provide a hook to change middleware ordering, so always pass IDs to tenant jobs.
:::

## The `failed` hook

Laravel runs a job's `failed` hook without running its middleware, so `failed` starts in the central context. Wrap any tenant queries inside `TenantAware::run`:

```rust
async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
    TenantAware::run(async {
        Export::find_or_fail(self.export_id).await?.mark_failed().await
    })
    .await
}
```

## Chains and batches

Chain `catch` callbacks and batch `then`, `catch`, and `finally` callbacks also run without job middleware, starting in the central context. Wrap any tenant work inside them with `TenantAware::run`.

## Debounced jobs

Laravel tracks debounced jobs in your cache under keys that do not include the tenant:

- On a shared cache store (such as Redis), two tenants debouncing the same job with the same `debounce_id` will cancel each other's jobs. Prefix the ID with `tenancy::cache::key(&self.order_id)`.
- On the database cache store, the debounce claim is written to the tenant's database on dispatch, but checked against the central database when the worker runs, so debouncing does not work. Use a shared cache store for debounced jobs.

## Workflows

Laravel Rust's [workflows](https://github.com/laravel/rust-framework/blob/0.x/docs/workflows.md) advance on your queue workers, so their runs are kept where the workers look: the provider pins every `database` workflow store to your central connection, as it does the jobs table. Keep the `laravel::workflow::tables!()` migration in `database/migrations`, not in `database/migrations/tenant`.

A run started inside a tenant remembers the tenant, but a workflow takes no middleware, so its steps start in the central context. Wrap each step that touches tenant data in `TenantAware::run`:

```rust
use tenancy::queue::TenantAware;

run.step("count projects", TenantAware::run(async {
    Project::query().count().await
}))
.await?;
```

`TenantAware::run` looks the tenant up again and checks its primary key, as a job does, so a step never runs as a later tenant that reused the key.

As with jobs, store record IDs rather than model instances on the workflow struct, since Laravel reloads model fields before `handle` runs, outside the tenant. Wrap any tenant work in the workflow's `failed` hook with `TenantAware::run` too.

::: danger A step without `TenantAware::run` runs on your central database
Workers cannot tell whether a workflow's steps ran as their tenant, so they do not log a warning. If you use workflows, turn on [strict mode](/guide/central#strict-mode), so a step that forgets `TenantAware::run` fails instead of reading central data.
:::

Every tenant's runs share the central tables, along with their wait tokens (including `inbox_for` and `claim`) and `unique` keys. Because two tenants can each have an expense `42`, a plain token like `expenses.42.decision` would collide across tenants: one tenant's resume or webhook could resume another tenant's run, and a `unique` start would return the other tenant's run.

Prefix every wait token and `unique` key with `tenancy::cache::key`. A workflow's `handle` runs outside the tenant's context, where `tenancy::cache::key` leaves keys unprefixed (or panics in strict mode), so build the token when you start the run and store it on the workflow struct:

```rust
// In the tenant's request:
ApproveExpense {
    expense_id: expense.id,
    decision: tenancy::cache::key(&format!("expenses.{}.decision", expense.id)),
}
.start()
.unique(tenancy::cache::key(&format!("expenses.{}", expense.id)))
.await?;

// In the workflow's `handle`:
let approved: bool = run.wait_for(&self.decision).await?;
```

Build the same key in the tenant's request that resumes the run.

`laravel::workflow::find`, `waiting_for`, `resume`, and `cancel` look up a run by ID or token regardless of which tenant started it. Before showing, resuming, or cancelling a run in a tenant request, load it with `find` or `waiting_for` and verify it belongs to the current tenant. One way is to set a `"tenant"` [attribute](https://github.com/laravel/rust-framework/blob/0.x/docs/workflows.md#attributes) when starting the run and compare `run.attributes().get("tenant")` with `tenancy::key()`.

## Where the jobs table lives

Queue workers poll your central database, so all tenant jobs are queued there. The service provider automatically pins the database queue, failed jobs table, batch store, and `database` workflow stores to your central connection. Keep your queue and workflow migrations in `database/migrations`, not in `database/migrations/tenant`.

If you explicitly set `DB_QUEUE_CONNECTION`, `DB_QUEUE_FAILED_CONNECTION`, `DB_WORKFLOW_CONNECTION`, or a custom batch store connection, the package respects your setting.

If you register an extra database queue or workflow store in your own configuration (which runs after the provider), assign its connection explicitly. The application refuses to start if a database queue or workflow store has no pinned connection, and the error names the one to fix.

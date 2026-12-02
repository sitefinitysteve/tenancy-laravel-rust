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

## Where the jobs table lives

Queue workers poll your central database, so all tenant jobs are queued there. The service provider automatically pins the database queue, failed jobs table, and batch store to your central connection. Keep your queue migrations in `database/migrations`, not in `database/migrations/tenant`.

If you explicitly set `DB_QUEUE_CONNECTION`, `DB_QUEUE_FAILED_CONNECTION`, or a custom batch store connection, the package respects your setting.

If you register an extra database queue in your own configuration (which runs after the provider), assign its connection explicitly. The application refuses to start if a database queue has no pinned connection, and the error names the queue to fix.

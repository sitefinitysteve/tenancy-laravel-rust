# Queues

A job dispatched from a tenant's request should run as that tenant. Half of that happens by itself, and half needs one line from you.

## Making a job tenant-aware

Laravel sends a request's context along with every job it dispatches, and the tenant's key is part of that context. What a worker doesn't get is the tenant's database connection. The `TenantAware` middleware puts the job back on it:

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

Dispatch it as usual. Inside a tenant's request, or inside `tenant.run(..)`, the job runs as that tenant. Dispatched from the central context, it runs there.

With [strict mode](/guide/central#strict-mode), a job without `TenantAware` fails instead of running on your central database.

The tenant is looked up again each time the job is attempted. A job for a tenant that has been deleted fails, instead of running against nothing. So does a job whose tenant was deleted and whose key has since been given to another tenant: the job remembers its tenant's primary key, and the new tenant's is different.

::: danger A job without `TenantAware` runs on your central database
Laravel has no way for a package to add middleware to every job, so this line is yours to add. A job that touches tenant data and doesn't have it runs its queries on the central database, without an error if the same table exists there.

A worker writes a warning to your log each time it happens, naming the job and the tenant that dispatched it. The `sync` queue runs no worker, so your tests won't show the warning.
:::

A job that a tenant dispatches to do central work, such as recording usage for billing, is dispatched from the central context, so that it carries no tenant:

```rust
tenancy::central(async { RecordUsage { tenant_id }.dispatch().await }).await?;
```

## Give jobs IDs, not models

Laravel lets a job hold a model, and reloads it before the job runs. That reload happens before any job middleware, which is before the job is on the tenant's database. A tenant's model in a job field is therefore looked up in the central database.

Give a tenant's job the ID instead, and load the model in `handle`:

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

::: danger A model in a tenant's job is the central row with that ID
When your central database has a table of the same name, such as `users`, the job receives that table's row, without an error. Laravel has no hook for a package to change the order, so this rule is yours to keep.
:::

## The `failed` hook

Laravel calls a job's `failed` hook without the job's middleware, so the hook starts in the central context. Wrap what it does for the tenant in `TenantAware::run`:

```rust
async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
    TenantAware::run(async {
        Export::find_or_fail(self.export_id).await?.mark_failed().await
    })
    .await
}
```

## Chains and batches

A chain's `catch` callback and a batch's `then`, `catch`, and `finally` callbacks run without job middleware, like the `failed` hook, so they start in the central context. Wrap their tenant work in `TenantAware::run` too.

## Debounced jobs

Laravel keeps a debounced job's claim in your cache, under a key that doesn't name the tenant.

- On a cache every tenant shares, such as Redis, two tenants that debounce the same job with the same `debounce_id` cancel each other's. Put the tenant in the ID: `tenancy::cache::key(&self.order_id)`.
- With the database cache store, the claim is written to the tenant's database when the job is dispatched, and read from the central one when the worker picks it up, so debouncing doesn't take effect. Use a shared cache store for debounced jobs.

## Where the jobs table lives

Workers look for jobs in your central database, so that's where a tenant's jobs wait. The provider points the database queue, its failed jobs, and its batches at your central connection, so there's nothing to set. Keep the queue's tables in your application's own migrations, not your tenant migrations.

To keep them on another connection, set `DB_QUEUE_CONNECTION`, `DB_QUEUE_FAILED_CONNECTION`, or the batch store's connection as you would in any application. A value you set is left alone.

A database queue you add in your own configuration is added after the provider has run, so give it a connection yourself. The application won't start with one that has none, and the error names it.

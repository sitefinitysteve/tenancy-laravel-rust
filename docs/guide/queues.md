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

The tenant is looked up again each time the job is attempted. A job for a tenant that has been deleted fails, instead of running against nothing.

::: danger A job without `TenantAware` runs on your central database
Laravel has no way for a package to add middleware to every job, so this line is yours to add. A job that touches tenant data and doesn't have it runs its queries on the central database, without an error if the same table exists there.
:::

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

A job's `failed` hook doesn't run through job middleware either. To touch tenant data there, load the tenant and call `tenant.run(..)` yourself.

## Where the jobs table lives

With the database queue driver, keep your jobs in the central database, where your workers look for them. Set the queue's connection to your central connection:

```ini
DB_QUEUE_CONNECTION=postgres
```

Without it, a job dispatched inside a tenant's request is written to that tenant's database, where no worker will find it.

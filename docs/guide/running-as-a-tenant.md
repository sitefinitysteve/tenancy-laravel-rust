# Running code as a tenant

A request to a tenant's subdomain already runs as that tenant. Everywhere else, such as a console command, a scheduled task, or a central admin page, you choose the tenant yourself with `run`:

```rust
use tenancy::Tenantable;

let count = acme.run(async { Project::query().count().await }).await?;
```

Inside the block:

- queries, and your models' queries, go to the tenant's database,
- log lines carry the tenant's key,
- jobs you dispatch [run as the tenant](/guide/queues),
- tasks you start with `laravel::task::spawn` run as the tenant too.

When the block ends, whether it returns, fails, or is cancelled, the tenant is gone with it. There is nothing to end or revert.

## Reaching the central database

Inside a tenant's work, `tenancy::central` steps back out:

```rust
let plans = tenancy::central(async { Plan::query().get().await }).await?;
```

A model pinned to your central connection, as your tenant model is, doesn't need this. `Tenant::query()` always reads the central database.

## Running as every tenant

`run` composes with Laravel's own concurrency helpers. This counts every tenant's projects, eight tenants at a time:

```rust
use laravel::task;

let tenants = Tenant::query().get().await?;

let counts = task::map(tenants, 8, async |tenant| {
    tenant.run(async { Project::query().count().await }).await
})
.await?;
```

Each tenant's work is isolated from the others, even though they run at the same time.

`run` panics for a tenant it can't run, such as one whose key breaks [the rules](/guide/tenants#the-tenant-key). Where one bad tenant mustn't stop the rest, use `try_run`, which returns an error instead:

```rust
for tenant in Tenant::query().get().await? {
    if let Err(error) = tenant.try_run(send_digest()).await {
        laravel::report(error);
    }
}
```

## What a switch leaves behind

Running as a different tenant than the caller, or stepping out to central, starts the block in a fresh context. This is what keeps one tenant's work from seeing another's, and it has three consequences:

- **`once` results aren't shared.** A value memoized with `laravel::once` in the caller is computed again inside the block.
- **There's no request.** Cookies and the session aren't available inside the block, and URLs start with `APP_URL`.
- **The caller's transaction doesn't apply.** Queries inside the block aren't part of a transaction the caller has open, and aren't rolled back with it.

Running as the tenant you already are changes nothing, so none of this applies.

::: tip Build queries inside the block
Write `tenant.run(async { db::query!("...").select().await })`, with the query inside the `async` block. A `db::query!` picks its connection when it's built, so one built outside the block and awaited inside it runs on the caller's database.
:::

Models you've already loaded remember where they came from. A `Project` loaded as one tenant still saves to that tenant's database if you update it inside another tenant's `run`.

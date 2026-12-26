# Running code as a tenant

Requests to a tenant's subdomain already run in that tenant's context. Everywhere else, such as console commands, scheduled tasks, or central admin pages, use `run` to execute code as a specific tenant:

```rust
use tenancy::prelude::*;

let count = acme.run(async { Project::query().count().await }).await?;
```

Inside the `run` block:

- database and model queries go to the tenant's database,
- log lines include the tenant's key,
- dispatched jobs [run as that tenant](/guide/queues),
- tasks spawned with `laravel::task::spawn` inherit the tenant context.

When the block finishes, whether it returns, errors, or is cancelled, the tenant scope ends automatically. There is nothing to clean up or revert.

`run` needs to be called inside your application: while it handles a request or runs a command, a job, or a scheduled task, or inside `Application::scope` in a test. It starts the block in a context of its own, bound to the tenant and on the tenant's connection, so you don't need to wrap it in another `Application::scope`. Don't start one inside the block either: a new scope leaves the tenant behind.

## Reaching the central database

Inside tenant code, wrap central queries in `tenancy::central`:

```rust
let plans = tenancy::central(async { Plan::query().get().await }).await?;
```

Models pinned to your central connection (like your `Tenant` model) do not need this wrapper: `Tenant::query()` always queries the central database.

## Running as every tenant

`run` composes cleanly with Laravel's concurrency helpers. For example, to count every tenant's projects with up to 8 tenants running in parallel:

```rust
use laravel::task;

let tenants = Tenant::query().get().await?;

let counts = task::map(tenants, 8, async |tenant| {
    tenant.run(async { Project::query().count().await }).await
})
.await?;
```

Each tenant runs in its own isolated scope, even when multiple tenants run concurrently.

Every tenant a loop runs as opens its pool, and counts toward `TENANCY_MAX_OPEN_TENANTS`. In a web process, a loop over every tenant closes the idle pools your requests were using. Run scheduled loops in a process of their own, such as a separate scheduler or worker, which has its own pools and its own limit. See [Loops over every tenant](/guide/isolation-modes#loops-over-every-tenant).

`run` panics if a tenant cannot be entered (for example, if its key violates [the naming rules](/guide/tenants#the-tenant-key)). When you are looping over all tenants and do not want one bad tenant to abort the rest, use `try_run`, which returns a `Result` instead:

```rust
for tenant in Tenant::query().get().await? {
    if let Err(error) = tenant.try_run(send_digest()).await {
        laravel::report(error);
    }
}
```

## What a switch leaves behind

Switching to a different tenant, or stepping out to `tenancy::central`, starts the block in a fresh context. That is what prevents state from leaking across tenants, and it has three side effects to keep in mind:

- `laravel::once` values are not shared across the boundary; anything memoized in the caller is computed fresh inside the block.
- Request state is not carried into the block: cookies and sessions are unavailable, and generated URLs use `APP_URL`.
- Open database transactions from the caller do not apply inside the block and will not roll back queries run inside it.

Calling `run` for the tenant you are already in is a no-op, so none of these apply.

::: tip Build queries inside the block
Write `tenant.run(async { db::query!("...").select().await })` so the query is constructed inside the `async` block. `db::query!` binds its connection when built, so a query constructed outside the block and awaited inside it will still run against the caller's database.

`db::transaction` does the same. `tenant.run(db::transaction(async |tx| { .. }))` opens the transaction on the caller's database, not the tenant's, and anything you run through `tx` goes there too. Call it inside the block:

```rust
tenant.run(async {
    db::transaction(async |tx| {
        // ...
    })
    .await
})
.await?;
```

With [strict mode](/guide/central#strict-mode) on, the first form fails instead, since the caller's central context has no default database.
:::

Loaded model instances also remember which connection they came from. If you load a `Project` under one tenant and update it inside another tenant's `run` block, it saves back to the original tenant's database.

## Identity and deferred work

The joined provisioning check does not cache a model in your scope. `Tenant::current()` keeps its existing lookup and eager loading behavior. Use `tenancy::id()` when all you need is the bound primary key.

`tenancy::id()` returns the bound primary key as `Option<String>`, alongside `tenancy::key()`. Both are absent centrally. Neither reads the database or proves the tenant still exists.

A transaction can select its connection when constructed. Pass `tenant.try_run(tenancy::defer(|| db::transaction(async |tx| save(tx).await))).await??` so the factory runs inside the binding. If entry fails the factory never runs.

For an optional source review, run `python3 scripts/check-tenant-scope src/*.rs` from a checkout of the package, passing paths to your own files. It flags common eager calls and raw task spawns. It scans text, so comments can match and aliases can hide calls. It does not enforce isolation. Run `python3 scripts/check-tenant-scope --self-test` to check the examples.

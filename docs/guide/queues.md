# Queues

A job dispatched from a tenant request should run as that tenant. Laravel automatically carries the tenant key with the job, and you add one middleware line to restore the tenant's database connection when a worker runs it.

## Making a job tenant-aware

Laravel carries the tenant's key and primary key with the job. A worker starts outside the tenant. Add `TenantAware` to check the tenant and run the handler on its connection.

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

With [strict mode](/guide/central#strict-mode) enabled, an unscoped query in a job without `TenantAware` fails. A job that never queries a database or uses a tenant store can still run.

Before starting workers, run `tenants:check`. If it reports `cache-queue-signals`, check [worker controls and error counts](/guide/cache#strict-mode) before relying on them, even on Redis.

On Laravel Rust 0.5.0 our optional [community queue component](/guide/queue-cache) lets you choose Redis just for queue infrastructure. Laravel closed [rust-framework#1430](https://github.com/laravel/rust-framework/issues/1430) as **not planned**. Keep `TenantAware` on each tenant job.

A job queued for a tenant that's [torn down](/guide/tenants#tearing-a-tenant-down-now) before it runs fails without running. So does a workflow step that runs as the tenant with `as_tenant`, and `tenancy::workflow::start` returns an error for a run that would belong to a torn-down tenant, even from a job that only carries the tenant.

The worker reloads the tenant from the central database on every attempt. If the tenant has been deleted, the job fails rather than running without a tenant. The job also stores the tenant's primary key alongside its tenant key, so if a deleted tenant's key is later reused by a new tenant, the old job still fails instead of running under the wrong tenant. A job that names a tenant's key without its primary key, as a forged or damaged payload would, doesn't run at all.

::: danger Without strict mode, a job missing `TenantAware` can reach central data
Laravel Rust does not yet let packages register global job middleware, so you must add `TenantAware` yourself. With strict mode off, a worker can silently read central data if the table exists there.

Workers log a warning whenever a tenant-dispatched job runs without `TenantAware`, naming both the job and the tenant. Note that the `sync` queue runs inline without a worker, so tests using `sync` will not emit this warning.
:::

If a tenant needs to dispatch a job that should run centrally (such as recording billing usage), wrap the dispatch in `tenancy::central`:

```rust
tenancy::central(async { RecordUsage { tenant_id }.dispatch().await }).await?;
```

Laravel carries the dispatching locale to the worker alongside the context. Set it with `laravel::lang::set_locale` before dispatching if you know the recipient's language. The locale is separate from the tenant key and primary key that `TenantAware` checks, and never identifies a tenant.

## Waiting out maintenance

A tenant's jobs keep running while it's [down for maintenance](/guide/tenants#maintenance-mode), so a repair job can fix it while it's offline. For a job that should wait until the tenant is back up instead, use `TenantAware.wait_for_maintenance()`:

```rust
use laravel::time::ToSpan;

#[job(retry_for = 1.hours())]
impl IndexProjects {
    fn middleware(&self) -> impl laravel::queue::IntoMiddleware {
        TenantAware.wait_for_maintenance()
    }

    async fn handle(self) -> laravel::Result<()> {
        // ...
    }
}
```

While the tenant is down, the worker puts the job back on its queue to try again a minute later, without running it. In a chain, the next job waits too. Each wait is an attempt, so give the job `tries` or `retry_for` to outlast your longest maintenance. A job that runs out fails without running, and its `failed` hook runs as usual. A job that's already running when the tenant goes down carries on.

The tenant is checked first, as `TenantAware` checks it: a job whose tenant was deleted or [torn down](/guide/tenants#tearing-a-tenant-down-now), or whose key belongs to a later tenant, fails rather than waiting. The `sync` connection can't put a job back, so there a job for a tenant that's down fails with an error. Without `.maintenance_mode()` on the provider, and for a job dispatched from the central context, it's the same as `TenantAware`.

## Notifications and mail

Laravel queues each email, text message, and notification delivery as a job of its own. A tenant can't add `TenantAware` to them, so they run outside the tenant.

Laravel's mail and SMS deliveries send what was rendered when the tenant queued them, so running centrally is what you want. Workers don't warn about them. An attachment added with `from_storage` or `from_storage_disk` is read when the email is sent, from the path it was given when queued, so build that path with [`tenancy::storage::path`](/guide/files-and-urls) and keep the file until the email has gone. A mail transport of your own also runs centrally: give it everything it needs in the email itself.

A [notification channel](https://laravel.com/rust/docs/notifications#writing-a-channel) of your own runs its `send` outside the tenant too. If it touches tenant data, as an in-app inbox that inserts into the tenant's `notifications` table does, wrap that work in `tenancy::queue::as_tenant`, which finds the tenant from the delivery job:

```rust
use laravel::model::create;
use laravel::notification;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy)]
pub struct Inbox;

#[derive(Serialize, Deserialize)]
pub struct InboxMessage {
    pub text: String,
}

#[notification::channel(name = "inbox")]
impl Inbox {
    async fn send(user_id: i64, message: InboxMessage) -> laravel::Result<()> {
        tenancy::queue::as_tenant(async {
            // `Notification` is your application's model of the tenant's table.
            create!(Notification { user_id: user_id, text: message.text }).await.map(drop)
        })
        .await
    }
}
```

Workers can't tell that `send` used `as_tenant`, so they warn that the delivery ran centrally. A channel's deliveries run under the channel's `name`, so add it to `TENANCY_CENTRAL_JOBS` to quiet that warning, once its work is wrapped:

```ini
TENANCY_CENTRAL_JOBS=inbox
```

`TENANCY_CENTRAL_JOBS` lists the jobs, by the name `#[job]` registers them under, that a tenant may dispatch and that run centrally on purpose. It adds to the built-in `laravel.mail.deliver.v1`, `laravel.sms.deliver.v1`, `laravel.slack.deliver.v1` and `laravel.broadcast.deliver.v1`. To take those off, change `central_jobs` in `with_config`.

## Give jobs IDs, not models

Laravel allows jobs to store model instances and automatically reloads them before running `handle`. However, that reload happens *before* job middleware runs, meaning it runs before `TenantAware` switches to the tenant's database. In strict mode an unscoped reload fails. With strict mode off it queries the central database.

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
With strict mode off, if your central database has a table with the same name (such as `users`), the job silently receives the central row. Laravel Rust does not yet provide a hook to change middleware ordering, so always pass IDs to tenant jobs.
:::

## The `failed` hook

Laravel runs a job's `failed` hook without running its middleware, so `failed` starts outside the tenant. Wrap any tenant queries inside `tenancy::queue::as_tenant`:

```rust
async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
    tenancy::queue::as_tenant(async {
        Export::find_or_fail(self.export_id).await?.mark_failed().await
    })
    .await
}
```

## Chains and batches

Chain `catch` callbacks and batch `then`, `catch`, and `finally` callbacks also run outside the tenant without job middleware. Wrap any tenant work inside them with `tenancy::queue::as_tenant`.

A [queued event listener](/guide/tenants#events) starts as a job with no tenant, whoever dispatched the event. Run its tenant work with the event's `run`, which checks the tenant is still the one the event is about.

To run several steps in order once a tenant is ready, start a chain from [`TenantReady`](/guide/tenants#tenantready) inside `run`, so each job carries the tenant:

```rust
#[listener]
pub async fn onboard(event: Event<TenantReady>) -> laravel::Result<()> {
    event
        .run(async {
            laravel::queue::chain((ImportSamples, SendWelcome, NotifySales))
                .catch(OnboardingFailed)
                .await
                .map(drop)
        })
        .await
}
```

The jobs wait in your central jobs table. Give each one `TenantAware`: each link checks its tenant again before it runs. If the tenant is deleted or torn down, or its key given to another tenant, between links, the next link fails and the chain stops. A link that waits for a free pool under [`TENANCY_OPEN_TENANT_WAIT`](/guide/isolation-modes#a-limit-that-holds-under-load) checks again once it has one. A link released for maintenance waits without moving the chain on. The `catch` callback runs outside job middleware, so wrap its tenant work in `tenancy::queue::as_tenant`, which runs it only as the tenant the chain was started for:

```rust
#[callback]
impl OnboardingFailed {
    async fn catch(self, _error: &laravel::Error) -> laravel::Result<()> {
        tenancy::queue::as_tenant(async { Onboarding::mark_failed().await }).await
    }
}
```

Pass IDs, not models, and load models inside each handler.

## Debounced jobs

With the [optional queue cache](/guide/queue-cache), Laravel checks the same shared marker before middleware that it wrote at dispatch. Give every link a tenant-qualified `debounce_id` such as `tenancy::cache::key(&self.order_id.to_string())`.

Without the component, Laravel tracks debounced jobs in your default cache under keys that do not include the tenant.

- On a shared cache store (such as Redis), two tenants debouncing the same job with the same `debounce_id` will cancel each other's jobs. Prefix the ID with `tenancy::cache::key(&self.order_id)`.
- On the database cache store, the debounce claim is written to the tenant's database on dispatch, but checked outside the tenant when the worker runs. In strict mode the read fails, so every dispatch can run.
- On a [tenant store](/guide/cache#tenant-stores), the claim is the tenant's, and the worker's check, which runs before `TenantAware`, can't read it, so every dispatch runs. The check never reads central's claim for a tenant's job, or another tenant's. See [Queued jobs](/guide/cache#queued-jobs) before changing stores.

## Unique jobs

In Laravel Rust 0.5, awaiting `dispatch` returns `Some(JobId)` when a job is queued (or held for a database transaction to commit) and `None` when a unique lock suppresses it. Likewise, `queue::bulk` returns `Vec<Option<JobId>>` and `queue::chain` returns `Option<ChainDispatched>`. Inside a transaction, `dispatch` returns `Some(id)` before commit and before the lock is taken, so treat a returned ID as a dispatch handle, not proof that the worker ran.

A [unique job](https://github.com/laravel/rust-framework/blob/0.x/docs/queues.md#unique-jobs) (`#[job(unique)]` or `#[job(unique_for = ..)]`) takes a cache lock named after the job and its `unique_id`, with no tenant in the name. Two tenants that each dispatch `Reindex { product: 5 }` would share one lock, and the second tenant's job would be dropped without an error. Put the tenant in the ID with `tenancy::cache::key`:

```rust
#[job(unique_for = 1.hours())]
impl Reindex {
    fn unique_id(&self) -> String {
        tenancy::cache::key(&self.product.to_string())
    }

    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        // ...
    }
}
```

Laravel works out the ID when the job is dispatched, inside the tenant, including for jobs in a chain. In the central context the ID stays as it is.

The [optional queue cache](/guide/queue-cache) keeps these locks in Redis, including for retries and chains. You can leave application locks with the tenant.

Without a separate queue cache, the default store determines where locks live.

- On a store every tenant shares, such as Redis, keying the ID is all you need.
- On the database cache store in `database` or `schema` isolation, the lock is taken in the tenant's database when the tenant dispatches the job, but the worker tries to release it outside the tenant, so it stays locked. The tenant's next dispatch is dropped until `unique_for` runs out, or for good with plain `unique`. Keep the store's locks on your central connection with `DB_CACHE_LOCK_CONNECTION=central` (your central connection's name). This also works for consecutive unique links in a chain. Every tenant's locks then share one place, so name your own locks with `tenancy::cache::key` too.
- On a [tenant store](/guide/cache#tenant-stores) as your default, the lock is the tenant's, and the worker lets go of it outside the tenant, where it can't name it. A plain `unique` job then stays locked for good once it has run, whether it succeeded or failed, and later dispatches of it are dropped. A `unique_for` job stays locked until `unique_for` runs out, however soon it finishes. In a chain, a unique link after the first stops the chain, and with [strict mode](/guide/central#strict-mode) any unique link that has another after it does, after running again. See [Queued jobs](/guide/cache#queued-jobs). [`tenants:check`](/guide/commands#tenants-check) warns about this (`cache-tenant-queue-locks`).

To keep a job from running twice at once, rather than from being dispatched twice, take a lock in its handler instead: inside `TenantAware`, a tenant store's lock is the tenant's, and the worker never sees it.

## Workflows

Laravel Rust's [workflows](https://github.com/laravel/rust-framework/blob/0.x/docs/workflows.md) advance on your queue workers, so their runs are kept where the workers look: the provider pins every `database` workflow store to your central connection, as it does the jobs table. Keep the `laravel::workflow::tables!()` migration in `database/migrations`, not in `database/migrations/tenant`.

A run started inside a tenant remembers the tenant, but a workflow takes no middleware, so its steps start outside the tenant. Wrap each step that touches tenant data in `tenancy::queue::as_tenant`:

```rust
run.step("count projects", tenancy::queue::as_tenant(async {
    Project::query().count().await
}))
.await?;
```

`tenancy::queue::as_tenant` looks the tenant up again and checks its primary key, as a job does, so a step never runs as a later tenant that reused the key.

As with jobs, store record IDs rather than model instances on the workflow struct, since Laravel reloads model fields before `handle` runs, outside the tenant. Wrap any tenant work in the workflow's `failed` hook with `tenancy::queue::as_tenant` too.

::: danger Without strict mode, a step can reach central data
Workers cannot tell whether a workflow's steps ran as their tenant, so they do not log a warning. If you use workflows, turn on [strict mode](/guide/central#strict-mode), so a step that forgets `tenancy::queue::as_tenant` fails instead of reading central data.
:::

Every tenant's runs share the central tables, along with their wait tokens (including `inbox_for` and `claim`) and `unique` keys. Because two tenants can each have an expense `42`, a plain token like `expenses.42.decision` would collide across tenants: one tenant's resume or webhook could resume another tenant's run, and a `unique` start would return the other tenant's run.

The workflow store doesn't scope tokens for you. That would take a store that wraps Laravel's own, and Laravel Rust 0.5 keeps the parts such a store needs private. Use the helpers in `tenancy::workflow` to keep runs and tokens scoped to their tenant:

- `tenancy::workflow::start(workflow)` builds a start that belongs to the current tenant, or to central in the central context. Chain `.on_queue(..)`, `.unique(..)`, `.claim(..)` and the rest of the start as you would on Laravel's `PendingStart`. `.unique(..)` and `.claim(..)` make the key and token the tenant's own, as `token` does, so one tenant's key never blocks or returns another tenant's run. A `unique` start that finds an unfinished run that isn't the starter's, such as one started before 0.19, returns an error rather than that run's ID. Await it as the tenant that built it, or centrally for a central start. A start built as one tenant and awaited as another, or centrally, returns an error, since the run's steps would otherwise run as whoever awaited it. That holds at whatever point it's moved, so it never hands one tenant another's run ID.
- `tenancy::workflow::token(name)` returns `"tenant:{key}:{id}:{name}"` for the current tenant (including inside a workflow run that tenant started, even though `handle` starts outside the tenant), and `"central:{name}"` in the central context, so no central token is ever the text of a tenant's. Use it for `run.wait_for(..)` and `laravel::workflow::resume(..)`.
- `tenancy::workflow::find(run_id)` and `tenancy::workflow::waiting_for(token)` return a run only if it belongs to the current tenant, or, in the central context, only if it was started centrally with `tenancy::workflow::start`. Await them as the tenant that built them too: a lookup built as one tenant and awaited as another, or centrally, returns an error, even if it's moved while it reads the store. With [strict mode](/guide/central#strict-mode), a central start or lookup awaited outside central work, such as in a job that isn't inside `tenancy::central(..)`, returns an error too.

```rust
// In a tenant request: start the run, unless this tenant already has one for the expense.
let started = tenancy::workflow::start(ApproveExpense { expense_id: expense.id })
    .unique(format!("expenses.{}", expense.id))
    .await?;
let run_id = started.id();

// In the workflow's `handle`: wait for this tenant's token.
let decision: bool = run
    .wait_for(tenancy::workflow::token(format!("expenses.{}.decision", self.expense_id)))
    .await?;

// In a tenant request: find or resume only this tenant's run.
let run = tenancy::workflow::find(run_id).await?.or_abort(404)?;
let token = tenancy::workflow::token(format!("expenses.{}.decision", expense.id));
let waiting = tenancy::workflow::waiting_for(&token).await?.or_abort(404)?;
laravel::workflow::resume(&token, true).await?;
```

Each run records who owns it in a `tenancy.owner` attribute, and that's all `find` and `waiting_for` go by. The value is signed with `APP_KEY`, for the owner and the workflow, so a workflow that overwrites it with `run.set_attribute(..)` makes its run belong to no one, never to another tenant. The signature can't cover the run's ID, which Laravel only makes as it saves the run, so code that copies the attribute from another tenant's run of the same workflow on purpose hands its run to that tenant. Treat the attribute as the package's: never copy it. Rotating `APP_KEY` does the same to every run, so let waiting runs finish, or cancel them, before you rotate it. Runs also get a `tenant` attribute with the tenant's key, so `workflow:list --attribute tenant=acme` lists a tenant's runs. It's only a label: a workflow that changes it changes nothing about who owns the run. Both names are the package's own, so naming either in `.attribute(..)` makes the start fail.

A run started with Laravel's own `Workflow::start`, or before 0.19, has no owner, and neither a tenant nor central finds it with `find` or `waiting_for`.

Laravel's own helpers don't check which tenant a run belongs to:

- `laravel::workflow::cancel(run_id)` and `laravel::workflow::retry(run_id)` act on a raw run ID, so load the run with `tenancy::workflow::find(run_id)` first, and cancel or retry it only when that finds it.
- `laravel::workflow::resume(token, ..)` resumes whichever run waits for the token, so build the token with `tenancy::workflow::token`, never from text a request sends.

## Where the jobs table lives

Database queues keep tenant jobs in the central database. Redis workers use the default cache for signals unless you [select a queue cache](/guide/queue-cache). The service provider automatically pins the database queue, failed jobs table, batch store, and `database` workflow stores to your central connection. Keep your queue and workflow migrations in `database/migrations`, not in `database/migrations/tenant`.

If you explicitly set `DB_QUEUE_CONNECTION`, `DB_QUEUE_FAILED_CONNECTION`, `DB_WORKFLOW_CONNECTION`, or a custom batch store connection, the package respects your setting.

If you register an extra database queue or workflow store in your own configuration (which runs after the provider), assign its connection explicitly. The application refuses to start if a database queue or workflow store has no pinned connection, and the error names the one to fix.

An SQS or Laravel Cloud connection that keeps overflowing payloads in the cache needs a store every tenant shares, since a worker reads the payload before it knows the job's tenant. The application refuses to start when the overflow store is a tenant store. See [SQS and Laravel Cloud overflow](/guide/cache#sqs-and-laravel-cloud-overflow).

## Tenant-only jobs

Return `TenantAware.required()` from `middleware` to permanently fail a centrally dispatched job before its handler. Use `TenantAware.required().wait_for_maintenance()` to release it during maintenance. Plain `TenantAware` still runs central dispatches centrally. In a failure hook use `tenancy::queue::require_tenant(tenancy::defer(|| record_failure())).await` to refuse missing context and construct work after entry.

Workers omit the central-work warning for `laravel.broadcast.deliver.v1`. Remove that exact entry from `central_jobs` in `with_config` to restore it. Custom jobs still need middleware.

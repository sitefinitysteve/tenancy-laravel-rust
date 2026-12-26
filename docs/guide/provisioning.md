# Provisioning tenants

A new tenant usually needs more than a database: default records, an owner account, a welcome mail. Provisioning does that work in the background, in steps that survive a crash, and keeps the tenant closed until every step has finished. Until then the tenant answers `404`, and no request, job, command or `run` block runs as it.

Provisioning is optional. Without it, you call [`create_database()`](/guide/tenants#creating-and-dropping) yourself, as before.

It needs `database` or `schema` [isolation](/guide/isolation-modes). It isn't available with `rows` isolation or with [pending tenants](/guide/tenants#pending-tenants) yet.

Ordinary work reads the tenant and its provisioning together from the central writer. A missing provisioning still closes the tenant. Inside a central transaction the two reads keep their shared locks. Setup work keeps its own permit checks. Models with a column starting with `tenancy_p_` use separate reads to avoid a name collision.

## Setting it up

Write a recipe: the steps a new tenant needs once its database is built and migrated.

```rust
use tenancy::provisioning::{Provision, Provisioned, Setup};

pub struct Onboard;

impl Provision for Onboard {
    const NAME: &'static str = "onboard";

    async fn setup(setup: &Setup<'_>) -> laravel::Result<()> {
        setup.step("defaults", || async { seed_defaults().await }).await?;
        setup
            .step("administrator", || async { create_owner().await })
            .tries(5)
            .await?;

        Ok(())
    }

    async fn on_ready(provisioned: Provisioned) -> laravel::Result<()> {
        send_welcome_mail(provisioned.tenant_key(), provisioned.id()).await
    }
}
```

Register it on the provider:

```rust
TenancyServiceProvider::<Tenant>::new()
    .migrations(tenant_migrations())
    .provision_with::<Onboard>()
```

Provisioning runs on your queue workers, as a [workflow](https://laravel.com/rust/docs/workflows), so it needs Laravel's [workflow tables](https://laravel.com/rust/docs/workflows#the-workflow-tables) and a table of its own. Keep `tenant_provisions` in your central database. Create the workflow tables on the connection your workflow store uses, which is your central connection unless you've set `DB_WORKFLOW_CONNECTION`. Add a migration for each, holding only its macro, unless your application has the workflow tables already:

```rust
// database/migrations/2026_12_18_000000_create_workflow_tables.rs
laravel::workflow::tables!();
```

```rust
// database/migrations/2026_12_18_000001_create_tenant_provisions_table.rs
tenancy::provisioning::table!();
```

```rust
// database/migrations/2026_12_19_000000_create_tenant_lifecycle_tables.rs
tenancy::lifecycle::tables!();
```

The last one holds [`TenantReady`](/guide/tenants#tenantready) events until they're delivered. Without it no tenant can be entered: see [the lifecycle tables](/guide/tenants#the-lifecycle-tables).

Then run `laravel migrate`. Nothing checks at boot that the tables are there: a tenant can't be provisioned until they are.

The application refuses to boot unless:

- the default workflow store is a `database` store (`WORKFLOW_STORE=database`), and
- the default queue connection isn't `sync` or `discard`, nor an SQS FIFO queue, which can't hold the delayed jobs a step's retries need. The queue's name is read as Laravel Rust builds it: `signups.fifo` with the suffix `-production` is the FIFO queue `signups-production.fifo`, and a suffix of `.fifo` makes any name one. A queue driver of your own must keep delayed jobs.

The provider schedules `provisioning:dispatch` every minute, and Laravel's `workflow:recover` every five minutes, which wakes a run that was saved without its next step queued, as when a process stops in between. Make sure your scheduler runs. If you already schedule `workflow:recover` yourself, as Laravel's workflow guide suggests, remove yours: the provider's runs it.

## Provisioning a tenant

Call `provision()` centrally, in the transaction that creates the tenant. It returns the tenant's [`Provisioning`](#watching-and-retrying):

```rust
use laravel::db;
use laravel::model::create;
use tenancy::prelude::*;

let provisioning = tenancy::central(async {
    db::transaction(async |_| {
        let tenant = create!(Tenant { slug: "acme", name: "Acme" }).await?;

        tenant.provision().await
    })
    .await
})
.await?;
```

`tenancy::central` makes the whole signup run on your central connection, so the tenant's row and its provisioning commit together, and it works with [`TENANCY_STRICT`](/guide/central) on. Sign up from central work: inside a tenant's work, `provision()` is refused even within `tenancy::central`.

If the transaction rolls back, there's no tenant and no provisioning. If the process stops after the commit, or starting the work fails then, the tenant and its provisioning are still saved. A failure makes the transaction return a `laravel::db::AfterCommitError`: look the tenant up before you retry the signup, and leave its provisioning to the scheduler. A run that wasn't saved is started by `provisioning:dispatch` within a minute or so, and one that was saved but not queued is woken by `workflow:recover` within five minutes or so. To cancel such a signup, call `cancel()` on its provisioning rather than `workflow:cancel` on a run: a start that failed partway may have saved its run without the details that tie it to the provisioning.

The provisioning is recorded on your central connection, in a transaction of its own inside yours, whichever connection your code uses by default. A tenant deleted through its model takes its provisioning, synced attachments and settings with it, in the transaction that deletes it. A tenant created through its model starts with none of them, so a tenant given its primary key, even in that same transaction, is set up afresh. Never give a tenant a primary key an earlier tenant had: see [A primary key is for good](/guide/tenants#a-primary-key-is-for-good).

A worker then:

1. builds and migrates the tenant's database, and copies in the [synced](/guide/syncing) records attached to it,
2. runs your recipe's steps, in order,
3. runs any tenant migration deployed since the database was built, brings the synced copies up to date, and makes the tenant ready, and
4. runs `on_ready` as the tenant, in a job of its own.

A tenant has one provisioning in its life. Calling `provision()` again returns the same one. A `Tenant` value kept after its tenant was deleted gets an error from `provision()`, and `None` from `provisioning()`. One kept after its tenant was given another key or database, or after a tenant was given its primary key, gets an error from both. None of them is let in to run: a tenant given its primary key since is someone else. The one case nothing can catch is a new tenant with the same primary key, key and database, which the rule above forbids.

The provisioning sets the tenant up only on a database it made itself. If the database is there already, holding tables the provisioning didn't make, as a database left behind by a deleted tenant that had the same primary key and key would be, the provisioning stops before anything runs on it, and the tenant stays closed. Drop that database, delete the tenant and sign it up again.

## Steps

`setup.step(name, || async { .. })` runs its work as the tenant, once, and keeps what it returns. It returns Laravel's workflow [`Step`](https://laravel.com/rust/docs/workflows#steps), so `.tries`, `.backoff` and `.timeout` work as on any step. A step that fails is tried again after its backoff. Step names can't start with `tenancy:`, which the package uses for its own steps.

Before each step runs, the package checks that the tenant is still the one being set up, at the same database, and that your recipe still has the same `NAME` and `VERSION`. If anything has changed, as when the tenant was deleted and its key given to a new tenant, the provisioning stops and the step doesn't run.

Do everything in steps. Code in `setup` outside a step runs again every time the workflow resumes.

### Make steps safe to run twice

A worker can crash after a step's work is done and before its result is kept. The step then runs again. Make each step idempotent, or pass `laravel::workflow::current_step().key()` as an idempotency key to what it calls, such as a payment API.

### What runs as the tenant, and what doesn't

Only the step's own work runs as the tenant. Before the tenant is ready:

- jobs a step dispatches are refused, so dispatch follow-up jobs from `on_ready`,
- `tenant.run(..)` and `tenant.try_run(..)` are refused, even inside a step,
- listeners of [`DatabaseCreated`](/guide/tenants#events) can't run as the tenant: do that work in a step.

Don't spawn tasks that outlive their step. They keep running as the tenant whatever happens to its provisioning.

### Changing a recipe

Raise `Provision::VERSION` when you change the steps in a way a provisioning already under way can't follow. A provisioning started under another version stops before its next step instead of running steps it wasn't started with, even when a step it finished saved a value the new version's steps can't read. Adding a step at the end doesn't need a new version.

## `on_ready`

`on_ready` runs once the tenant is ready, as the tenant, in the job `tenancy.provision.notify`. Send the welcome mail or dispatch follow-up jobs here. If it fails, the tenant stays ready, the job is tried three times in all, and `provisioning:dispatch` dispatches it again ten minutes after it was last dispatched. Attaching or detaching the tenant's synced records doesn't put that off.

It can run more than once, as when a worker crashes partway through, and two runs can overlap. Use `provisioned.id()` as an idempotency key for what mustn't happen twice, and make the check where the work lands, such as a unique index or a mail provider's idempotency key, so two runs at once can't both get past it. `provisioned.tenant_key()` is the tenant's key when `on_ready` runs, which a rename since it was set up may have changed.

If you deploy a recipe with another `VERSION` before a tenant's `on_ready` has run, it doesn't run for that tenant: the tenant was set up by steps your application no longer has. It's reported to your error handler instead, and not tried again. The same goes for a tenant that isn't at the database it was set up in when `on_ready` comes to run, and for one checked at another database with `provisioning:adopt` before it ran: its setup never ran there, so it never runs. `on_ready` only ever runs for the provisioning it belongs to, so it never runs for another tenant that was given the same primary key.

### `on_ready` or `TenantReady`

`on_ready` is the recipe's own last step. [`TenantReady`](/guide/tenants#tenantready) is an event any part of your application can listen for, and it also comes when a sign-up is handed a [pending tenant](/guide/tenants#pending-tenants). Both are delivered at least once, and each is retried on its own, so one failing never holds the other up. The `tenancy.provision.notify` job starts the event's delivery before it runs `on_ready`.

## Watching and retrying

```rust
use tenancy::provisioning::Status;

let provisioning = tenant.provisioning().await?; // Option<Provisioning>

match &provisioning {
    Some(provisioning) if provisioning.is_ready() => { /* open the dashboard */ }
    Some(provisioning) if provisioning.is_retryable() => { /* offer a retry */ }
    Some(provisioning) => match provisioning.status() {
        Status::Failed | Status::Stopped | Status::Cancelled => {
            /* explain why setup stopped */
        }
        Status::NeedsAdoption => { /* show a maintenance page */ }
        _ => { /* show progress */ }
    },
    None => { /* not provisioned, or deleted */ }
}
```

`provisioning()` returns `None` for a tenant that was never provisioned, and for one deleted since you loaded it. It returns an error when the tenant changed since you loaded it, such as a rename: load it again.

`Status` is one of:

| Status | Meaning |
| --- | --- |
| `Pending` | Waiting for a worker to start it. |
| `Building` | Under way. |
| `Failed` | A step failed for good. `failed_step()` names it, when the failure came from a step rather than from your recipe's code between steps. |
| `Ready` | Done. The tenant is open. |
| `Stopped` | The tenant changed under it, its database was there already holding tables the provisioning didn't make, the recipe's name or version changed, or its run was deleted with `workflow:prune`. It can't be retried. |
| `Cancelled` | Cancelled with `cancel()`, or its run cancelled with `workflow:cancel`, even before a worker picked it up. |
| `NeedsAdoption` | Set up, but the tenant isn't under the key or at the database it was set up with, as after a move, or a synced record's copy changed while it wasn't. It's closed until `provisioning:adopt` checks it. A tenant renamed by a query or an update needs its old key back first, as [below](#renaming-a-tenant). |

`failed_step()` gives only the step's name. The error itself may hold details your tenant's users shouldn't see, and is in your logs.

`retry()` tries a failed provisioning again from the step that failed: steps that finished don't run again. `laravel provisioning:retry <id>...` does the same from the console, for one ID or several. `is_retryable()` says whether `retry()` would, which it won't for a provisioning started by another `VERSION` of your recipe, or one whose run's details were purged. A failed provisioning that can't be retried stays `Failed`: cancel it, drop its database, delete the tenant and sign it up again.

A provisioning whose run was deleted with `workflow:prune` can't go on. The first time the package reads it outside a transaction, as `provisioning()`, `provision()`, `drop_database()` and `provisioning:adopt` do, it's recorded as `Stopped`, so its database can be dropped and the tenant deleted. Inside a transaction it reads as `Building`: the transaction may not see a run saved since it began. Prune only runs that finished long ago, as `workflow:prune` does by default.

`provisioning.cancel().await?` cancels a provisioning that's pending, building or failed, and its run, even one a worker hasn't picked up yet. A step already running may finish after `cancel()` returns, and no further step starts, so don't count on the worker being done when it returns. It returns `false` when there's nothing to cancel: the tenant is ready, its provisioning stopped, or it was cancelled already and no run is left going. If it returns an error, as when the database goes away halfway, call it again: it finishes cancelling the run. Inside a transaction, `cancel()` and `retry()` change the run once the transaction commits, and leave it alone if it rolls back: `true` then means the change is scheduled. If that work fails after the commit, your transaction returns a `laravel::db::AfterCommitError`. Your changes were saved. Load the provisioning again before you retry it, and if cancelling failed, call `cancel()` again to finish cancelling its run. Only a transaction on your central connection counts: with `DB_WORKFLOW_CONNECTION` naming another connection, a transaction there that rolls back after `cancel()` leaves the provisioning cancelled, and its tenant is never made ready.

You can also cancel a run that's under way with `workflow:cancel`. The package records its provisioning as cancelled as the run is cancelled, so `provisioning:dispatch` never starts it again, even after `workflow:prune` deletes the run. If recording it fails, the error goes to your error handler, and the package still finds the cancelled run later, unless `workflow:prune` has deleted it by then. A cancellation that comes while the last step makes the tenant ready either stops it there or comes too late, once the tenant is ready, and the tenant stays ready. `workflow:cancel` refuses a run that has failed: call `cancel()` on its provisioning instead.

A run that fails before it picks the provisioning up, as on a worker deployed without your recipe, leaves the provisioning pending, and `provisioning:dispatch` starts it again.

A cancelled provisioning's tenant is never made ready, and nothing is deleted. To clean up, drop its database and delete the tenant. If a worker was about to make the database when you cancelled, and makes it after you've dropped it, the worker sees the cancellation and drops what it made itself. It drops it only when it can read that its own run was cancelled: a database whose provisioning finished meanwhile, or can't be read, is kept. A tenant whose provisioning is stopped or cancelled can't be provisioned again, and `provisioning:adopt` refuses it: delete it and sign it up again.

These methods run centrally, and return an error in a tenant's work. `tenancy::central` inside a tenant's work doesn't count: a tenant's request that signs up another tenant, as a reseller's might, is refused, and so is a job it dispatches, which carries its tenant. Call them from a central request, a command, or a job dispatched from central work. Authorize who may call them.

## Tenants made before provisioning

Once provisioning is on, a tenant with no provisioning is closed, including every tenant you had before. Record each existing tenant as ready with `provisioning:adopt` before traffic reaches the new version:

```shell
laravel provisioning:adopt --tenant acme --tenant globex
```

It reads each tenant from your central database's writer, checks that its database is its own and fully migrated, and refuses one that isn't. It records the tenant as ready but still closed, brings its synced records up to date, and then opens it in one transaction that checks, with the tenant's row locked, that the tenant is still at the database it checked, and that no synced record was attached to it or detached from it meanwhile, even one whose copy was removed somewhere else. If one was, it brings the copies up to date again, up to three times. If the tenant moved while it was being checked, it stays closed, so run the command again. Name the tenants you know are set up: a tenant that the old code was still creating would be adopted half-built.

A ready tenant is open only under the key and at the database it was set up with, or last checked at. Every request and job reads the tenant from your central database's writer to see it hasn't moved, so a `Tenant` value or cached lookup from before a change doesn't get in. A closed tenant answers `404`, and its status is `NeedsAdoption`.

### Renaming a tenant

Rename tenants with `rename`:

```rust
tenant.rename("acme-corp").await?;
```

Its provisioning and synced records go with it. `rename` locks the tenant's row and refuses a value whose key isn't the row's any more, such as one loaded before another rename: load the tenant again. It also refuses a key under which a provisioning is recorded for the tenant's primary key, such as one a tenant replaced without its model's events left: the new key would open the tenant on that provisioning. Your model's `updating` hook runs, and `Updated` is dispatched, as for any update. A hook that returns an error or puts the old key back renames nothing. An `Updated` listener that fails after the rename commits makes `rename` return a `laravel::db::AfterCommitError`, though the tenant is renamed and its provisioning went with it. Inside a transaction of yours, the rename is undone if yours rolls back: load the tenant again.

`rename` refuses a tenant whose provisioning is under way, waiting for a worker or being built, including one whose run failed and can be retried, since it was recorded with the tenant's key and database and carries on with them: rename it once it's ready, or cancel its provisioning.

Don't rename a tenant with `update!(tenant { slug: "acme-corp" })`. An update can't tell which key the row had before it wrote, so the package returns an error for it and carries nothing to the new key. Inside a transaction, the update is rolled back when you return that error. Outside one, the new key is already written, and the tenant is closed. The one exception is a key a removed tenant's provisioning is recorded under, for the same primary key, which `rename` refuses: an update or a query that gives the tenant that key makes it the same primary key and key as the removed tenant, and nothing can tell them apart, as [A primary key is for good](/guide/tenants#a-primary-key-is-for-good) explains.

If the tenant's database is named from its key, as it is by default (`tenant_acme`), its new key names another database, `tenant_acme-corp`, where nothing was set up, and the tenant is closed there. Either keep the database where it is, by naming it in a column (see [The tenant's database](/guide/tenants#the-tenant-s-database)) before you rename, or move the database to its new name yourself and check it there, as [below](#moving-a-tenant-to-another-database):

```shell
laravel provisioning:adopt --tenant acme-corp
```

A tenant renamed by a query, or by an update, is closed (unless it was given a removed tenant's key, as above), and `provisioning:adopt` refuses it. Give it its old key back with a query, then rename it:

```rust
db::table("tenants").filter(col("id").eq(tenant.id)).update(values! { slug: "acme" }).await?;
let mut tenant = Tenant::find(tenant.id).await?.expect("the tenant");
tenant.rename("acme-corp").await?;
```

If you implement `Tenantable::tenant_key` yourself so the key comes from other columns, `rename` refuses the tenant, and nothing follows a change to those columns. Put the columns back to give the tenant its old key, or write a migration of your own that moves `tenant_key` in `tenant_provisions` and `tenant_resources` to the new key.

### Moving a tenant to another database

Give a ready tenant another database, by editing its row or moving its data, and it's closed until you check it there:

```shell
laravel provisioning:adopt --tenant acme
```

The command checks the new database as it checks any other, brings the tenant's synced copies there up to date, removing any that should be gone, such as one moved over with its data, and moves the tenant's provisioning to it. If the tenant moves again while its copies are put right, the command stops and leaves it closed: run it again where it is then. An `on_ready` that hadn't run yet doesn't run there, since the setup never ran there. When the new database isn't there, or isn't fully migrated, the command refuses: restore and migrate the database there, then run it again.

### Synced records changed while a tenant was away

While a ready tenant is closed at another database or under another key, a record attached to it or detached from it is copied in, or removed, where it is, as it happens. That leaves the copies at the database it was checked at out of date. So once a record is attached or detached while it's away, moving the tenant back doesn't reopen it: it stays `NeedsAdoption` until `provisioning:adopt` puts its copies right where it is. This is recorded in the transaction that attaches or detaches, so it holds even when the copy's delivery never comes, and even when the change was made through a value loaded before the tenant's key changed.

### A provisioning another tenant left

A tenant given the primary key of another tenant that was removed without its model's events, which left that tenant's provisioning behind, is never opened with it under a key of its own, and `rename` doesn't hand it over, even through a value loaded for the removed tenant: `rename` refuses the key the provisioning is recorded under, including one your model's `updating` hook picks. `provisioning:adopt` refuses it and names the provisioning to delete once you're sure it's done with. An update or a query that gives it the removed tenant's key does open it on that provisioning: no listener can stop a query, and a tenant with the same primary key and key can't be told apart. Never give a tenant a primary key an earlier tenant had.

## While a tenant isn't ready

Its database belongs to its provisioning. `create_database()` and `migrate()` return an error for it, and `tenants:migrate`, `tenants:migrate-fresh`, `tenants:seed`, `tenants:sync` and `tenants:run` skip it. `drop_database()`, `deprovision()` and `tenants:prune` refuse while its provisioning is pending or building, even after a step has failed for good, since it could still be retried: cancel the provisioning first. A teardown's claim locks the tenant's row before it reads anything, and reads the provisioning with a lock too, and `tenant.provision()` takes the same row lock and checks for a teardown under it, so a tenant is either provisioned or torn down, never both, on MySQL too. A [torn-down](/guide/tenants#tearing-a-tenant-down-now) tenant can't be provisioned or adopted again, and its provisioning is removed with its teardown. `tenants:check` reports it as `not-ready`, and a tenant that needs `provisioning:adopt` as `needs-adoption`.

Once its database is built, a synced record attached to it is copied in, and one detached from it removed, as it happens. Each attach locks the tenant's row and checks that it's still the tenant it was attached to, so an attach that races the tenant's deletion is refused rather than left for a tenant given its primary key. When the package can't tell whether the database is built, such as while its server is unreachable, the attach or detach returns an error and isn't kept. An attach or detach inside a central transaction is kept when the transaction commits, and its copy changes after that: until then, and until the copy is in place, the tenant stays closed.

Just before the tenant opens, every copy is brought up to date again. The tenant is then made ready in one transaction that locks its row, its provisioning and its attachments, and checks that it's still the tenant that was built, at the same database, with every copy in place, and that no record was attached or detached since the copies were brought up to date. A change still waiting for its copy keeps it closed, and the step is tried again. A detach that comes while the tenant is being opened waits for it to open, and is then a ready tenant's, like any other. So its copies are up to date the moment it opens, even after a delivery that was lost. Once it's open, a copy whose delivery is lost is put right by `tenants:sync`, as for every tenant.

Every request and job for a provisioned tenant reads the tenant and its provisioning from your central database's writer, so each pays for two small queries by a unique key. They go to the writer whatever `TENANCY_LOOKUP_CACHE` and your read replicas are set to. Provisioning reads its tenants from the writer too, so a read replica that's behind can't stop a new tenant's setup.

## Testing

Provisioning runs on a queue worker. In your tests, set `QUEUE_CONNECTION=database` and `WORKFLOW_STORE=database`, then run a worker until the queue is empty:

```rust
let provisioning = tenancy::central(async { tenant.provision().await }).await?;
assert!(!provisioning.is_ready());

app.command("queue:work --stop-when-empty")
    .await
    .assert_successful();
assert!(tenant.provisioning().await?.is_some_and(|provisioning| provisioning.is_ready()));
```

`provision()` works the same with [`TENANCY_STRICT`](/guide/central) on, where test code has to say it runs centrally, as above.

## Reading progress

From central work, `provisioning.completed_steps().await?` reads the recorded run on demand. It returns the completed recipe step names in order, without internal steps or payloads. `Some(vec![])` means none completed. `None` means history is unavailable or purged. Reading status alone does not load this list.

A [hold](/guide/tenants#holding-a-tenant-for-export) requires a ready tenant. It leaves the recipe history intact and blocks new provisioning. Resume the hold before running ordinary work again.

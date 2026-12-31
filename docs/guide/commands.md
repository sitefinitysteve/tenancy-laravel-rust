# Console commands

The package registers the following commands automatically. Any command that modifies tenant databases prompts for confirmation in production (just like `migrate`); pass `--force` to skip the prompt.

## `tenants:list`

Lists all tenants and the database name each one uses. In a [mixed PostgreSQL app](/guide/isolation-modes#mixing-schemas-and-databases), the columns are `Tenant`, `Isolation` and `Target`. The migration plan also shows the mode beside each key. If any tenant has a [reserved key](/guide/identification#reserved-keys), the command prints a warning naming those tenants.

```shell
laravel tenants:list
laravel tenants:list --tenant acme --tenant globex --json
laravel tenants:list --pending --skip-tenant demo --json
```

The list reads the central catalog, including closed records you kept. It opens no tenant database. Use `--pending` only with pending tenants enabled.

`--json` prints an array, empty when nothing matches. Each object has `tenant`, `isolation`, `target`, `maintenance`, `pending` and `reserved`. The target is the database or schema name. It is `null` for shared rows or an invalid target. A disabled maintenance or pending feature gives `null`. Neither flag tells you whether provisioning finished. Use [tenants:check](#tenants-check) to check readiness. Server URLs and model attributes stay out of the report.

## `tenants:migrate`

Runs pending tenant migrations. See the [migrations guide](/guide/migrations#running-tenant-migrations) for details on its options.

```shell
laravel tenants:migrate
laravel tenants:migrate --tenant acme --tenant globex
laravel tenants:migrate --skip-tenant globex
laravel tenants:migrate --concurrency 8
laravel tenants:migrate --seed
laravel tenants:migrate --seeder demo_projects
laravel tenants:migrate --first acme --chunk 50 --plan
```

### Rolling a migration out in stages

A risky migration can go to a few tenants first. `--first` migrates the tenants you name before anyone else, one at a time, and `--chunk` migrates the rest in groups of that size:

```shell
laravel tenants:migrate --first acme --first globex --chunk 50
```

The rollout stops after the first stage that has a failure, and lists the tenants it didn't migrate. Fix the migration and run the command again: tenants that were migrated have nothing left to run. A `--first` key must be one of the tenants the command migrates, so a typo is an error instead of a rollout without its canary. With [provisioning](/guide/provisioning), a `--first` tenant that isn't ready can't try the migration, so it counts as a failure and the rollout stops there.

Add `--plan` to see a rollout before you run it. It prints each stage and its tenants, in the order the command would run them, with how many tenants and stages there are and whether they'd be seeded:

```text
Stage 1 (first): acme
Stage 2: globex, initech
Stage 3: umbrella
4 tenant(s) in 3 stage(s), up to 4 at a time, without seeding. Nothing was migrated.
```

A plan opens no tenant's database and runs no migrations, seeders or events. It checks the tenants you chose and the seeder, as the run does, so a `--first` key the command wouldn't migrate or a seeder that isn't registered is an error. Tenants come from your central database's writer. By default they're ordered by primary key, so the groups are the same from one run to the next while no tenant is added or removed. When you repeat `--tenant`, they run in the order you name them, and `--first` moves its tenants to the front. A plan describes the tenants as they are now: the run looks them up again, so without `--tenant`, a tenant created in between is migrated too. Tenants in one stage run at the same time, in no set order. With provisioning, a tenant that isn't ready is listed, but skipped when the command runs, except a `--first` tenant, which stops the rollout as above.

Add `--rollout invoices` to save the plan and progress on a [single Unix host](/guide/platforms#saved-migration-rollouts). See [pausing and resuming a rollout](/guide/migrations#pausing-and-resuming-a-rollout) for `--status`, `--pause`, `--retry-failed` and `--resume`. [Events and logging](/guide/observability) explains how to track each run.

## `tenants:migrate-fresh`

Drops each tenant's database and rebuilds it from scratch using your tenant migrations. It takes `--tenant`, `--skip-tenant`, `--concurrency`, `--seed`, `--seeder` and `--force`, as `tenants:migrate` does, but not `--first`, `--chunk` or `--plan`:

```shell
laravel tenants:migrate-fresh --tenant acme --seed
```

If you use [resource syncing](/guide/syncing), it resyncs that tenant's memberships afterwards since rebuilding wipes its copies. With [provisioning](/guide/provisioning), it skips a tenant that isn't ready, and checks each tenant against your central database's writer first, so a tenant read from a replica that's behind a move never has the database it left dropped.

## `tenants:drop`

Drops tenant databases while keeping their rows in the central `tenants` table. Run this before `migrate:fresh`, which wipes your central database (including `tenants`) and would otherwise leave orphaned tenant databases behind:

```shell
laravel tenants:drop
laravel migrate:fresh --database postgres
```

Pass your central connection's name to `migrate:fresh`: with strict mode on, it refuses to run without one.

Accepts `--tenant` and `--skip-tenant`, and asks for confirmation in production. Because tenant rows remain in `tenants`, requests to those tenants will fail until their databases are recreated; put tenants [into maintenance mode](#tenants-down-and-tenants-up) first if they are still serving traffic. In `rows` isolation mode, this command deletes each tenant's rows instead of dropping a database.

A tenant that's been [torn down](/guide/tenants#tearing-a-tenant-down-now) is left out, since its teardown drops its database. One whose [teardown hasn't finished](/guide/tenants#when-a-teardown-stops-partway) may still have a database, so the command names it and exits with `1`: finish the teardown with `tenants:prune --operation <id>` before you run `migrate:fresh`, which would leave that database behind with nothing that remembers it. `--skip-tenant` leaves such a tenant out of the report too.

## `tenants:seed`

Runs a [seeder](https://laravel.com/rust/docs/seeding) against each tenant's database (either your default seeder or the one you specify):

```shell
laravel tenants:seed
laravel tenants:seed demo_projects --tenant acme
laravel tenants:seed --skip-tenant globex
```

Each seeder runs inside the tenant's context, so any models it creates are written to that tenant's database. `db:seed` still runs against your central database using the same seeder registry; create a dedicated seeder name if your central and tenant seed data differ.

## `tenants:sync`

Reconciles [synced resources](/guide/syncing) across tenants: creates missing copies, overwrites drifted synced columns, and removes copies that no longer have a matching membership. Uses the same tenant-selection flags and per-tenant reporting as `tenants:migrate`, and accepts an optional model name to sync a single resource:

```shell
laravel tenants:sync
laravel tenants:sync User
laravel tenants:sync User --tenant acme --tenant globex
laravel tenants:sync --skip-tenant globex --concurrency 4
```

## `tenants:down` and `tenants:up`

Put tenants into [maintenance mode](/guide/tenants#maintenance-mode) or bring them back online. Requires [`MaintenanceMode`](/guide/tenants#maintenance-mode) and `.maintenance_mode()` on `TenancyServiceProvider`. Both accept `--tenant` and `--skip-tenant`, and `tenants:down` prompts for confirmation in production:

```shell
laravel tenants:down --tenant acme
laravel tenants:up --tenant acme
```

## `tenants:pending-create` and `tenants:pending-clear`

With an isolation column, `tenants:pending-create` counts and builds tenants in the mode set by `TENANCY_ISOLATION`. Have `create_pending` use that mode. The count and `pull_pending()` skip tenants in the other mode and tenants with invalid isolation settings. Run `tenants:check` to find invalid entries. A new tenant returned by `create_pending` with the wrong settings still fails the command. `tenants:pending-clear` covers both modes.

Pre-provision a pool of [pending tenants](/guide/tenants#pending-tenants) or clean up unused ones. Requires [`HasPending`](/guide/tenants#pending-tenants) and `.pending_tenants()` on `TenancyServiceProvider`:

```shell
laravel tenants:pending-create --count 10
laravel tenants:pending-clear
```

`tenants:pending-clear` claims each tenant and deletes its row in one transaction, with the row locked, as a sign-up would claim it, so a tenant a customer was given meanwhile is kept. It removes only the tenant it listed, by primary key, key and database: a tenant renamed since is kept, and so is one given a listed key, even while the command runs. The database is dropped once the row is gone. A pending tenant whose stored database name isn't one the package can use is removed with nothing dropped. `tenants:pending-create` removes a tenant whose database couldn't be built the same way.

## `tenants:adopt`

Records that each tenant's existing database is its own. Run it once after upgrading to 0.17, which started [recording whose each database is](/guide/tenants#whose-database-it-is): until then, tenants whose databases were made by an earlier version are refused.

```shell
laravel tenants:adopt
laravel tenants:adopt --tenant acme
```

It refuses a database that's recorded as another tenant's, one that's your central database or a copy of it, and a [torn-down](/guide/tenants#tearing-a-tenant-down-now) tenant's. Otherwise it trusts that each database is its tenant's, so only run it on databases you know are their tenants' own: a database that a deleted tenant left behind under the same name would be adopted too. Accepts `--tenant` and `--skip-tenant`, and asks for confirmation in production. Does nothing in `rows` isolation.

## `tenants:run`

Runs one of your commands once for each tenant, as that tenant, one tenant after another. Register the command on the provider first, so only commands you chose can be run this way:

```rust
TenancyServiceProvider::<Tenant>::new()
    .migrations(tenant_migrations())
    .tenant_command::<reports_send>();
```

```shell
laravel tenants:run reports:send
laravel tenants:run reports:send --stop-on-failure
laravel tenants:run reports:send --tenant acme -- --dry-run
```

Its own arguments go after `--`. They're checked once, before any tenant runs. Each tenant's run is reported, by default a failure doesn't stop the others, and the command exits with `1` when any tenant failed. Accepts `--tenant` and `--skip-tenant`.

Add `--stop-on-failure` to leave the remaining tenants untouched after an error or nonzero exit. A tenant waiting for provisioning is skipped. Each attempt checks the selected identity and target again before running. [Command events](/guide/observability#following-a-batch) share a batch ID.

A command that runs until it's stopped, such as a queue worker, can't be registered: the application refuses to boot. So can't a name that starts with `tenants:`.

A command marked [`isolated`](https://github.com/laravel/rust-framework/blob/0.x/docs/console.md#isolatable-commands) takes its lock once for each tenant, with the tenant in the lock's name. While a run is still going for `acme`, another `tenants:run` skips `acme` with Laravel's `The [reports:send] command is already running.` and runs the command for every other tenant. A skipped tenant counts as a success, unless the command's isolation gives another exit code. `tenants:run` refuses `--isolated` for an `isolatable` command, as an unknown option: mark the command `isolated` instead.

## `tenants:check`

Checks your setup, your tenants and their databases for problems, and changes nothing:

```shell
laravel tenants:check
laravel tenants:check --json
laravel tenants:check --require-migrated --json
```

It looks for:

- two tenants with the same key, or the same database
- a key that isn't valid, or that's [reserved](/guide/identification#reserved-keys)
- a database name that would be refused, or a server a tenant can't be given
- a tenant whose database can't be opened, or has migrations that haven't run (a warning, `migrations-pending`), or whose migration history can't be read, as when its `migrations` table has been changed or its role can't read it (a warning, `migrations-unverified`)
- with [`TENANCY_DATABASE_USERS`](/guide/isolation-modes) on PostgreSQL, a tenant's role that's allowed to connect to your central database. MySQL users and schema roles aren't checked, nor what a role could do once connected
- with [shared tables](/guide/isolation-modes), a database role that bypasses row-level security
- databases or schemas named like a tenant's that no tenant claims, such as one a deleted tenant left behind
- settings or synced-record memberships under a primary key no tenant has, such as a deleted tenant's, or a ULID still in uppercase from before Laravel Rust 0.4 (a warning)
- on MySQL or MariaDB, a synced-record membership table made before 0.19 that compares tenants' primary keys without regard to case, `attachments-ignore-case`. Change its collation as the [upgrade guide](/guide/upgrade) shows
- a [cache store every tenant shares](/guide/cache#tenants-check-warns-about-shared-stores), as the default store or one it fails over to, or a database store pinned to one connection (warnings: `cache-shared`, `cache-failover-shared`, `cache-pinned`, `cache-locks-pinned`). A [tenant store](/guide/cache#tenant-stores) counts as isolated, whatever you name it, and a store whose driver it doesn't know is reported as one it couldn't check
- `cache-queue-signals` fails the check when the [selected queue store](/guide/queue-cache) cannot be read. Without a selection it warns when [strict workers cannot read](/guide/cache#strict-mode) the default cache for signals or `max_errors`, even when locks use a named connection
- a tenant store as the default for queues, even through a failover store, where unique and debounced jobs [behave differently](/guide/cache#queued-jobs) (a warning, `cache-tenant-queue-locks`)
- [strict mode](/guide/central#strict-mode) turned off, so work that loses its tenant runs on your central database (a warning, `strict-off`)
- with [provisioning](/guide/provisioning), a tenant set up under another key or at another database, which needs `provisioning:adopt` (a warning, `needs-adoption`),
- attachments of synced records made under another key than their tenant's, which reach no one (a warning, `attachments-under-another-key`),
- on SQLite, a tenants table, whatever the case of its name, whose primary key is its rowid, a single `INTEGER` column however it's written, without `AUTOINCREMENT`, which gives a new tenant a deleted tenant's primary key (a warning, `primary-keys-reused`),
- the [lifecycle tables](/guide/tenants#the-lifecycle-tables) missing, missing a column, or unreadable, when provisioning, pending tenants, closing tenants or deprovisioning are on, `lifecycle-tables`
- a [teardown](/guide/tenants#when-a-teardown-stops-partway) that failed, `deprovision-failed`, or that nothing has moved on for a while, `deprovision-stalled`, with the `tenants:prune --operation` command that takes it up. Its records unreadable are `deprovision-unreadable`
- a finished teardown whose database is there again, `deprovision-leftover`, even once the tenant's row is deleted, or whose database couldn't be checked, as when its server can't be reached, or no tenant uses that server any more (a warning, `deprovision-unverified`). A database is matched to a deleted tenant's teardown by its name and the server it's on. A torn-down tenant isn't checked otherwise: its database is meant to be gone
- with [provisioning](/guide/provisioning), a tenant that isn't ready yet (a warning, `not-ready`). Its database isn't checked until it is. A tenant whose readiness can't be read, as when the provisioning table is missing, is a problem, `provisioning-unreadable`

A problem that could let one tenant reach another's data, or keeps a tenant from working, exits with `1`. A warning, such as pending migrations, a leftover database, or a role that may connect to central, doesn't change the exit code. Run it in CI or after a deploy. `--json` prints `{ "ok", "tenants", "findings" }`, with a `level`, `code`, `tenant` and `message` for each finding. Passwords in URLs are hidden.

### Resource usage

Run `laravel tenants:check --resources --json` for a `resources` array alongside the usual findings. Leave off `--json` for a text report. Without `--resources` the output stays the same.

Each entry names a tenant and reports the following measurements. Unavailable measurements are `null` in JSON. A missing measurement alone doesn't fail the command.

- `local_leases` counts work holding that tenant's registered pool in this process, sampled before the check binds it. A separate CLI process normally sees zero. This cannot count web or queue workers.
- `storage_bytes` measures SQLite pages, PostgreSQL database size, the tables and materialized views in a PostgreSQL schema including their indexes, or MySQL's estimated data and index bytes for visible tables. It excludes object storage. These numbers have different meanings across engines.
- `database_sessions` reports PostgreSQL's database-wide session count for a dedicated database. It can include the checker itself and other processes. Schema and shared-table tenants share a database, so no session count is assigned to them.

The checker uses its existing tenant connection. It never creates a missing tenant database for a measurement. Keep this command for trusted operators. [Platform limits](/guide/platforms#resource-measurements) apply.

To include tenant files, name one or more [scoped disks](/guide/files-and-urls#scoped-disks).

```shell
laravel tenants:check --resources --disk local --disk archive --disk-limit 1000 --disk-timeout 60 --json
```

The defaults allow 1,000 file lookups per tenant per disk and 60 seconds of disk work across the run. The checker overlaps up to 16 metadata reads on one disk for one tenant. It validates each path before requesting metadata and counts results in listing order. Listings and size lookups can be billable. If a read fails, up to 15 later reads may already have started. The timeout drops pending reads and reports only the prefix counted so far.

Each `disks` entry has `disk`, `status`, `files`, `bytes` and `reason`. A complete count has no reason. An incomplete count is a lower bound. Unavailable counts are `null`. Reasons include `not-checked`, `file-limit`, `timeout`, `read-through` and `error`. Only the primary of a read-through disk can be listed. Counts cover the current tenant prefix. An old key's files stay out of the result. A local scan can create a missing disk root.

### Holding a deploy until every tenant is migrated

`--require-migrated` makes `migrations-pending` and `migrations-unverified` problems, so the check exits with `1` and `--json` prints `"ok": false` until every ready tenant has run every tenant migration. Other warnings stay warnings. Run it after `tenants:migrate`, before you send traffic to the new version:

```shell
laravel tenants:migrate --force
laravel tenants:check --require-migrated --json
```

After a rollout that stopped, it names each tenant left behind. It compares the migrations each tenant's database has recorded with the ones your application has. It doesn't check that the tables match them, and it fixes nothing: run `tenants:migrate` again. Tenants that aren't ready yet are left to their provisioning, which runs their migrations before they open. With no tenants at all, it passes.

With [shared tables](/guide/isolation-modes) tenants have no database of their own, so `--require-migrated` fails with `migrations-unsupported`. See your central migrations with `laravel migrate:status --database postgres`, naming your central connection as [strict mode](/guide/central#strict-mode) needs. It lists what's pending but exits with `0` either way, so it can't hold a deploy by itself.

## `tenants:close`, `tenants:reopen`, and `tenants:prune`

[Closing tenants](/guide/tenants#closing-tenants) are torn down, with their databases, once their time comes. `tenants:close` and `tenants:reopen` require `.closing_tenants(Tenant::closes_at)` on `TenancyServiceProvider`, and `tenants:prune` requires it or `.deprovisioning()`:

```shell
laravel tenants:close --tenant acme --in 30d
laravel tenants:reopen --tenant acme
laravel tenants:prune --dry-run
laravel tenants:prune
laravel tenants:prune --operation 01JF8Z1Q3W4X5Y6Z7A8B9C0D1E
```

`tenants:close` and `tenants:reopen` need at least one `--tenant`, so leaving it out never closes every tenant. `tenants:close` takes spans such as `30d` or `12h`, and asks for confirmation in production.

The provider schedules `tenants:prune` hourly. Each run first takes up every [teardown that stopped partway](/guide/tenants#when-a-teardown-stops-partway), whether it came from a closing date or from `deprovision`, then tears down each tenant whose time has come. It prints `acme: deleted.` for a closed tenant, and `acme: torn down, and its row kept.` for one `deprovision` retired. `--dry-run` lists what it would do and changes nothing: each teardown it would take up, with its ID, status and stage, and whether the tenant's row is then deleted or kept, then each tenant due to close that has no teardown yet. A tenant whose closing date was moved or cleared after the run listed it is left alone. `--operation` takes up only the teardown with that ID, and never starts a new one: a finished teardown, or one another process is working on, is reported and left alone. A run goes on after a failure, and exits with `1` if any teardown failed.

With [provisioning](/guide/provisioning), a tenant whose provisioning is pending or building, failed ones included, isn't torn down: cancel its provisioning first. It's asked again with the tenant's row locked, so a tenant provisioned while the command runs is kept too. `tenants:prune` tears down only the tenants it listed: a tenant given a listed key since, even one whose text primary key differs only in case, is kept, and so is one reopened or given a later closing date. When a listener of the tenant's deletion or of `DatabaseDropped` fails, the teardown is still finished, and the error says so, so you know only the listener needs attention.

## `tenants:dispatch-events`

Delivers [`TenantReady`](/guide/tenants#tenantready) and [`TenantDeprovisioned`](/guide/tenants#tenantdeprovisioned) events that are due: ones whose delivery job never ran, as when a process stopped, and ones whose listener failed and whose wait is over. It also deletes the records of events delivered more than seven days ago:

```shell
laravel tenants:dispatch-events
```

The provider schedules it every minute when it turns on provisioning, pending tenants, closing tenants or deprovisioning, and it fails without one of them. Each run looks at up to 100 due events. An event another run is delivering is left alone until that run's one-minute hold runs out. It exits with `1` if a listener failed; the event is tried again later, and the error goes to your error handler.

## `tenants:dump`

Dumps a single tenant's schema to `database/schema/tenant-schema.sql` so new tenant databases can be [built from it](/guide/migrations#schema-dumps):

```shell
laravel tenants:dump --tenant acme
```

## `provisioning:dispatch`, `provisioning:adopt`, and `provisioning:retry`

Commands for [provisioning](/guide/provisioning). They need `.provision_with::<R>()` on `TenancyServiceProvider`, and fail without it.

```shell
laravel provisioning:dispatch
laravel provisioning:adopt --tenant acme --tenant globex
laravel provisioning:retry 01jf3q8z0k6v5t4x2n7m9b1c3d 01jf3q9a4m2w8r6y1p5t7k3h9g
```

`provisioning:dispatch` starts provisionings whose start was lost, as when the process stopped after the tenant was saved, and dispatches `on_ready` again for ready tenants it didn't finish for. It counts from when it last dispatched each one, so attaching or detaching a tenant's synced records doesn't put either off. Each dispatch moves that time on, so the next one waits again. With `--after=0` or `--notify-after=0` nothing waits, and running it twice can dispatch `on_ready` twice, which [it must allow for](/guide/provisioning#on-ready) anyway. A provisioning whose run was cancelled with `workflow:cancel` is recorded as cancelled, not started again. The provider schedules it every minute, along with Laravel's `workflow:recover` every five minutes, which wakes a run whose next step was never queued once it is 15 minutes overdue. Each `provisioning:dispatch` looks at up to 500 provisionings of each kind, least recently looked at first. It also delivers due `TenantReady` events from recipes, as [`tenants:dispatch-events`](#tenants-dispatch-events) does, even when the provisionings couldn't be read, and exits with `1` if a listener failed. `--after` (default `60`) and `--notify-after` (default `600`) set how many seconds after a start or an `on_ready` was last dispatched it treats it as lost.

`provisioning:adopt` records tenants you made before turning provisioning on as ready. Name each tenant with `--tenant`. It reads each tenant from your central database's writer, refuses a tenant whose database isn't its own or has migrations that haven't run, or that moved while it was checked, and asks for confirmation in production. It also checks a ready tenant that needs it again: one moved to another database, which it checks there, and one whose synced records changed while it was elsewhere, whose copies it puts right before it opens it. It records a tenant made before provisioning as ready but closed before it brings its synced copies up to date, and opens it only if no synced record was attached or detached meanwhile, trying again up to three times. If the tenant moves, is renamed or is deleted while its copies are put right, the command stops with an error and leaves it closed: run it again. A provisioning recorded under another key gets an error that says how to recover: give the tenant its old key back and rename it with `tenant.rename(..)`, or delete the provisioning a removed tenant left behind. It's a different command from `tenants:adopt`, which records whose each database is.

`provisioning:retry` retries each failed provisioning you name from the step that failed. It goes on to the next ID when one can't be retried, says why, and exits with `1` if any wasn't.

## `make:tenant-migration`

Generates a new migration file in `database/migrations/tenant`. Accepts the same arguments as `make:migration`:

```shell
laravel make:tenant-migration create_projects_table
laravel make:tenant-migration add_status_to_projects_table
```

## Writing a command of your own

Console commands start in the central context (or unscoped in [strict mode](/guide/central#strict-mode)). Flatten `tenancy::console::Tenants` into your command arguments to get the same `--tenant KEY` (repeatable) and `--skip-tenant KEY` (repeatable, conflicts with `--tenant`) options the built-in `tenants:*` commands use:

```rust
use laravel::console::command;
use tenancy::console::Tenants;
use tenancy::prelude::*;

use crate::models::Tenant;

/// Send each tenant's weekly report.
#[command("reports:send")]
pub async fn send(#[command(flatten)] tenants: Tenants) -> laravel::Result<()> {
    for tenant in tenants.get::<Tenant>().await? {
        tenant.run(async { /* ... */ Ok(()) }).await?;
    }

    Ok(())
}
```

```shell
laravel reports:send
laravel reports:send --tenant acme --tenant globex
laravel reports:send --skip-tenant acme
```

`tenants.get::<Tenant>().await?` returns every tenant when no `--tenant` is given, minus any skipped. Passing a `--tenant` or `--skip-tenant` key that matches no tenant returns an error, so a typo in `--skip-tenant` never runs against the tenant you meant to leave out.

### Scheduled work for open tenants

For a weekly digest, skip tenants that can't take requests. Keep the ordinary `for_each` for administrative work.

```rust
let report = tenants.only_open().for_each(
    |tenant: &Tenant| tenant.wants_digest,
    |tenant| async move { send_digest(tenant).await },
).await?;
Ok(report.exit_code())
```

With the corresponding provider features enabled, this checks maintenance, pending status, holds, teardown and provisioning before binding and again before the callback. The ordinary selection still omits closed tenants from an all-tenant sweep. An explicitly named unavailable tenant is reported as skipped. A changed destination, an unreadable status or a binding error fails that tenant and the sweep continues. An unknown selection still fails the command.

If the callback dispatches a job, use [tenant queue middleware](/guide/queues) and check any application-specific eligibility again in the job. A sweep doesn't reserve future access.

## Coordinating deploys and commands

[Migration coordination](/guide/migrations#coordinating-processes-on-one-machine) applies to CLI and application work together. A busy tenant fails its stage. Rerun after the holder finishes. Fresh holds one lock through drop and rebuild.

For your own command, return the report's exit code.

```rust
let report = tenants.for_each(
    |tenant: &Tenant| tenant.active,
    |tenant| async move { send_report(tenant).await },
).await?;
Ok(report.exit_code())
```

Selection errors stop before work starts. Each selected tenant binds and is read again before its callback. The report's `outcomes` holds `tenancy::console::Outcome` entries in order. A false predicate skips work. A changed identity, binding error, callback error or unwinding panic records a failure and the loop continues. Any failure gives exit code 1. Dropping the future stops the loop.

## Held tenants

`tenants:check --require-migrated` reports a `held` warning with the public reason code, including in JSON. It cannot certify the held tenant's migration history. Automatic migration, fresh and seed runs leave held tenants out. Pruning waits for an explicit [resume or finalization](/guide/tenants#holding-a-tenant-for-export).

# Console commands

The package registers the following commands automatically. Any command that modifies tenant databases prompts for confirmation in production (just like `migrate`); pass `--force` to skip the prompt.

## `tenants:list`

Lists all tenants and the database name each one uses. If any tenant has a [reserved key](/guide/identification#reserved-keys), the command prints a warning naming those tenants.

```shell
laravel tenants:list
```

## `tenants:migrate`

Runs pending tenant migrations. See the [migrations guide](/guide/migrations#running-tenant-migrations) for details on its options.

```shell
laravel tenants:migrate
laravel tenants:migrate --tenant acme --tenant globex
laravel tenants:migrate --skip-tenant globex
laravel tenants:migrate --concurrency 8
laravel tenants:migrate --seed
laravel tenants:migrate --seeder demo_projects
```

### Rolling a migration out in stages

A risky migration can go to a few tenants first. `--first` migrates the tenants you name before anyone else, one at a time, and `--chunk` migrates the rest in groups of that size:

```shell
laravel tenants:migrate --first acme --first globex --chunk 50
```

The rollout stops after the first stage that has a failure, and lists the tenants it didn't migrate. Fix the migration and run the command again: tenants that were migrated have nothing left to run. A `--first` key must be one of the tenants the command migrates, so a typo is an error instead of a rollout without its canary.

## `tenants:migrate-fresh`

Drops each tenant's database and rebuilds it from scratch using your tenant migrations. Accepts the same options as `tenants:migrate`:

```shell
laravel tenants:migrate-fresh --tenant acme --seed
```

If you use [resource syncing](/guide/syncing), it resyncs that tenant's memberships afterwards since rebuilding wipes its copies.

## `tenants:drop`

Drops tenant databases while keeping their rows in the central `tenants` table. Run this before `migrate:fresh`, which wipes your central database (including `tenants`) and would otherwise leave orphaned tenant databases behind:

```shell
laravel tenants:drop
laravel migrate:fresh
```

Accepts `--tenant` and `--skip-tenant`, and asks for confirmation in production. Because tenant rows remain in `tenants`, requests to those tenants will fail until their databases are recreated; put tenants [into maintenance mode](#tenants-down-and-tenants-up) first if they are still serving traffic. In `rows` isolation mode, this command deletes each tenant's rows instead of dropping a database.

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

Pre-provision a pool of [pending tenants](/guide/tenants#pending-tenants) or clean up unused ones. Requires [`HasPending`](/guide/tenants#pending-tenants) and `.pending_tenants()` on `TenancyServiceProvider`:

```shell
laravel tenants:pending-create --count 10
laravel tenants:pending-clear
```

## `tenants:adopt`

Records that each tenant's existing database is its own. Run it once after upgrading to 0.17, which started [recording whose each database is](/guide/tenants#whose-database-it-is): until then, tenants whose databases were made by an earlier version are refused.

```shell
laravel tenants:adopt
laravel tenants:adopt --tenant acme
```

It refuses a database that's recorded as another tenant's, and one that's your central database or a copy of it. Otherwise it trusts that each database is its tenant's, so only run it on databases you know are their tenants' own: a database that a deleted tenant left behind under the same name would be adopted too. Accepts `--tenant` and `--skip-tenant`, and asks for confirmation in production. Does nothing in `rows` isolation.

## `tenants:run`

Runs one of your commands once for each tenant, as that tenant, one tenant after another. Register the command on the provider first, so only commands you chose can be run this way:

```rust
TenancyServiceProvider::<Tenant>::new()
    .migrations(tenant_migrations())
    .tenant_command::<reports_send>();
```

```shell
laravel tenants:run reports:send
laravel tenants:run reports:send --tenant acme -- --dry-run
```

Its own arguments go after `--`. They're checked once, before any tenant runs. Each tenant's run is reported, a failure doesn't stop the others, and the command exits with `1` when any tenant failed. Accepts `--tenant` and `--skip-tenant`.

A command that runs until it's stopped, such as a queue worker, can't be registered: the application refuses to boot. So can't a name that starts with `tenants:`.

A command marked [`isolated`](https://github.com/laravel/rust-framework/blob/0.x/docs/console.md#isolatable-commands) takes its lock once for each tenant, with the tenant in the lock's name. While a run is still going for `acme`, another `tenants:run` skips `acme` with Laravel's `The [reports:send] command is already running.` and runs the command for every other tenant. A skipped tenant counts as a success, unless the command's isolation gives another exit code. `tenants:run` refuses `--isolated` for an `isolatable` command, as an unknown option: mark the command `isolated` instead.

## `tenants:check`

Checks your setup, your tenants and their databases for problems, and changes nothing:

```shell
laravel tenants:check
laravel tenants:check --json
```

It looks for:

- two tenants with the same key, or the same database
- a key that isn't valid, or that's [reserved](/guide/identification#reserved-keys)
- a database name that would be refused, or a server a tenant can't be given
- a tenant whose database can't be opened, or has migrations that haven't run
- with [`TENANCY_DATABASE_USERS`](/guide/isolation-modes) on PostgreSQL, a tenant's role that's allowed to connect to your central database. MySQL users and schema roles aren't checked, nor what a role could do once connected
- with [shared tables](/guide/isolation-modes), a database role that bypasses row-level security
- databases or schemas named like a tenant's that no tenant claims, such as one a deleted tenant left behind
- settings or synced-record memberships under a primary key no tenant has, such as a deleted tenant's, or a ULID still in uppercase from before Laravel Rust 0.4 (a warning)

A problem that could let one tenant reach another's data, or keeps a tenant from working, exits with `1`. A warning, such as pending migrations, a leftover database, or a role that may connect to central, doesn't change the exit code. Run it in CI or after a deploy. `--json` prints `{ "ok", "tenants", "findings" }`, with a `level`, `code`, `tenant` and `message` for each finding. Passwords in URLs are hidden.

## `tenants:close`, `tenants:reopen`, and `tenants:prune`

[Closing tenants](/guide/tenants#closing-tenants) are deleted, with their databases, once their time comes. Requires `.closing_tenants(Tenant::closes_at)` on `TenancyServiceProvider`:

```shell
laravel tenants:close --tenant acme --in 30d
laravel tenants:reopen --tenant acme
laravel tenants:prune --dry-run
laravel tenants:prune
```

`tenants:close` and `tenants:reopen` need at least one `--tenant`, so leaving it out never closes every tenant. `tenants:close` takes spans such as `30d` or `12h`, and asks for confirmation in production. The provider schedules `tenants:prune` hourly, so you only run it yourself to see what's due with `--dry-run`.

## `tenants:dump`

Dumps a single tenant's schema to `database/schema/tenant-schema.sql` so new tenant databases can be [built from it](/guide/migrations#schema-dumps):

```shell
laravel tenants:dump --tenant acme
```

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

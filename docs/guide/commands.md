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

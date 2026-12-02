# Console commands

The package adds these commands to your application. Each one that changes tenants' databases asks for confirmation in production, as `migrate` does. Pass `--force` to skip the question.

## `tenants:list`

Lists your tenants and the database each one uses:

```shell
laravel tenants:list
```

## `tenants:migrate`

Runs the tenant migrations that haven't run yet. The [migrations guide](/guide/migrations#running-tenant-migrations) covers its options.

```shell
laravel tenants:migrate
laravel tenants:migrate --tenant acme --tenant globex
laravel tenants:migrate --skip-tenant globex
laravel tenants:migrate --concurrency 8
laravel tenants:migrate --seed
laravel tenants:migrate --seeder demo_projects
```

## `tenants:migrate-fresh`

Drops each tenant's database and builds it again from your tenant migrations. It takes the same options as `tenants:migrate`:

```shell
laravel tenants:migrate-fresh --tenant acme --seed
```

## `tenants:drop`

Drops tenants' databases, and keeps their rows. Run it before `migrate:fresh`, which empties your central database, tenants table and all, and would leave every tenant's database behind with nothing pointing at it:

```shell
laravel tenants:drop
laravel migrate:fresh
```

It takes `--tenant` and `--skip-tenant`, and asks for confirmation in production. A tenant whose database is dropped still has its row, so its requests fail until the database is created again: take tenants [down](#tenants-down-and-tenants-up) first if they're still in use. With shared tables, a tenant has no database of its own, so its rows are deleted instead.

## `tenants:seed`

Runs a [seeder](https://laravel.com/rust/docs/seeding) on each tenant's database: your default seeder, or the one you name.

```shell
laravel tenants:seed
laravel tenants:seed demo_projects --tenant acme
laravel tenants:seed --skip-tenant globex
```

The seeder runs as the tenant, so the models it creates go to the tenant's database. `db:seed` still seeds your central database, with the same seeders. Give your tenants a seeder of their own and name it, when the two should differ.

## `tenants:down` and `tenants:up`

Put tenants down for [maintenance](/guide/tenants#maintenance-mode), and bring them back up. They take `--tenant` and `--skip-tenant`. `tenants:down` asks for confirmation in production:

```shell
laravel tenants:down --tenant acme
laravel tenants:up --tenant acme
```

## `tenants:pending-create` and `tenants:pending-clear`

Keep a supply of [pending tenants](/guide/tenants#pending-tenants) ready, and clear it:

```shell
laravel tenants:pending-create --count 10
laravel tenants:pending-clear
```

## `tenants:dump`

Dumps one tenant's schema to `database/schema/tenant-schema.sql`, for new tenants' databases to be [built from](/guide/migrations#schema-dumps):

```shell
laravel tenants:dump --tenant acme
```

## `make:tenant-migration`

Creates a migration in `database/migrations/tenant`. It takes the same arguments as `make:migration`:

```shell
laravel make:tenant-migration create_projects_table
laravel make:tenant-migration add_status_to_projects_table
```

## Writing a command of your own

A command runs in the central context. To do something for a tenant, load it and use `run`:

```rust
use laravel::console::{Console, command};
use tenancy::Tenantable;

use crate::models::{Project, Tenant};

/// Count a tenant's projects.
#[command("projects:count")]
pub async fn count_projects(tenant: String, console: &mut Console) -> laravel::Result<()> {
    let tenant = Tenant::query().filter(Tenant::slug.eq(tenant)).first_or_fail().await?;

    let count = tenant.run(async { Project::query().count().await }).await?;

    console.line(format!("{count} projects"));

    Ok(())
}
```

# Console commands

The package adds two commands to your application.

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
laravel tenants:migrate --concurrency 8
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

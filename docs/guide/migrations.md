# Migrations

Your application has two sets of migrations:

- **Central migrations**, in `database/migrations`, build your central database: your `tenants` table, your queue tables, anything shared.
- **Tenant migrations**, in `database/migrations/tenant`, build each tenant's database.

They're written the same way, as Laravel's [migrations guide](https://laravel.com/rust/docs/migrations) describes. Laravel's `migrations!` macro doesn't read subdirectories, so the two sets never mix.

## Writing a tenant migration

```rust
// database/migrations/tenant/2026_12_01_000000_create_projects_table.rs
use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("projects", |table| {
            table.id();
            table.string("name");
            table.timestamps();
        })
        .await
}
```

`make:tenant-migration` creates one, the way `make:migration` does for your central database:

```shell
laravel make:tenant-migration create_projects_table
```

Cargo doesn't notice a new file in a directory it isn't watching. Add the tenant directory to your application's `build.rs`:

```rust
// build.rs
fn main() {
    println!("cargo::rerun-if-changed=database/migrations");
    println!("cargo::rerun-if-changed=database/migrations/tenant");
}
```

## Running tenant migrations

A new tenant's database is migrated when you call `create_database`. To migrate the tenants you already have, such as during a deployment, run:

```shell
laravel migrate
laravel tenants:migrate
```

`tenants:migrate` runs the migrations each tenant hasn't run yet, four tenants at a time. A tenant whose database doesn't exist yet gets one first. One tenant's failure doesn't stop the others: each tenant's result is printed, and the command exits with status `1` if any failed.

| Option | Does |
| --- | --- |
| `--tenant acme` | Migrates only that tenant. Repeat it to name several |
| `--concurrency 8` | Migrates that many tenants at the same time |

Each tenant's database keeps its own `migrations` table, so it's safe to run the command again.

::: warning Run it from one place
Like `migrate`, `tenants:migrate` doesn't take a lock. Run it from a single deployment step, not from every server at once.
:::

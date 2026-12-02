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
| `--skip-tenant acme` | Leaves that tenant out. Repeat it to name several. A key that isn't a tenant's stops the command |
| `--concurrency 8` | Migrates that many tenants at the same time |

Each tenant's database keeps its own `migrations` table, so it's safe to run the command again.

::: warning Run it from one place
Like `migrate`, `tenants:migrate` doesn't take a lock. Run it from a single deployment step, not from every server at once.
:::

## Schema dumps

Once you have many tenant migrations, building a new tenant's database from them takes a while. Dump one tenant's schema instead, and new tenants' databases are built from the dump:

```shell
laravel tenants:dump --tenant acme
```

That writes `database/schema/tenant-schema.sql`, which holds the tables and the `migrations` table's rows, and none of the tenant's own data. A database no migration has run on loads it first, and then runs only the migrations that are newer than the dump. Commit the file, or compile it in with Laravel's [`schema!`](https://github.com/laravel/rust-framework/blob/0.x/docs/migrations.md#squashing-migrations) and `with_schema`, beside your central dumps. Pass `--path` to write it somewhere else. A dump written elsewhere is loaded only once you compile it in with `schema!`, or move it to `database/schema/tenant-schema.sql`.

- Dumps need `TENANCY_ISOLATION=database`, and the database's command-line client: `sqlite3`, MySQL's `mysqldump` and `mysql`, or PostgreSQL's `pg_dump` and `psql`. Loading a dump uses the client too, so install it wherever tenants are created, not only where you dump.
- Loading a dump isn't one transaction. If it fails partway, drop the tenant's database and create it again, rather than calling `create_database` once more.
- A dump holds no rows besides the `migrations` table's. A tenant migration that inserts rows doesn't run for a tenant built from a dump that includes it, so put such rows in a seeder.

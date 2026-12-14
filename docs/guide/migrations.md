# Migrations

Your application has two separate sets of migrations:

- Central migrations in `database/migrations` build your central database (`tenants`, queue tables, and any other shared tables).
- Tenant migrations in `database/migrations/tenant` build each tenant's database.

Both sets are written the same way, following Laravel's [migrations guide](https://laravel.com/rust/docs/migrations). Because Laravel's `migrations!` macro does not descend into subdirectories, central and tenant migrations never mix.

## Writing a tenant migration

```rust
// database/migrations/tenant/2026_12_01_000000_create_projects_table.rs
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("projects", |table| {
            table.id();
            table.string("name");
            table.timestamps();
        })
        .await
}
```

Generate a new tenant migration with `make:tenant-migration` (the tenant equivalent of `make:migration`):

```shell
laravel make:tenant-migration create_projects_table
```

Cargo only rebuilds when files in watched paths change, so add `database/migrations/tenant` to your `build.rs`:

```rust
// build.rs
fn main() {
    println!("cargo::rerun-if-changed=database/migrations");
    println!("cargo::rerun-if-changed=database/migrations/tenant");
}
```

## Running tenant migrations

New tenant databases are migrated automatically when you call `create_database()`. To migrate existing tenants (for example, during a deployment), run:

```shell
laravel migrate
laravel tenants:migrate
```

`tenants:migrate` runs pending migrations across all tenants, 4 tenants at a time. If a tenant's database does not exist yet, it creates it first. A failure on one tenant does not stop the others: the command prints each tenant's result and exits with status `1` if any failed.

| Option | Behavior |
| --- | --- |
| `--tenant acme` | Migrate only this tenant (repeatable) |
| `--skip-tenant acme` | Skip this tenant (repeatable; aborts if the key does not match a tenant) |
| `--concurrency 8` | Number of tenants to migrate in parallel |

Each tenant database tracks its own `migrations` table, so running `tenants:migrate` multiple times is safe.

::: warning Run it from one place
Like `migrate`, `tenants:migrate` does not acquire a distributed lock. Run it once from a single deployment step rather than on every server simultaneously.
:::

## Schema dumps

Once your app accumulates many tenant migrations, provisioning a new tenant from scratch can get slow. You can dump one tenant's schema and build future tenants from that dump instead:

```shell
laravel tenants:dump --tenant acme
```

This writes `database/schema/tenant-schema.sql` containing the schema and `migrations` table rows, with no application data. When a brand-new tenant database is created, it loads the dump first and then only runs migrations newer than the dump. Commit the file, or embed it at compile time with Laravel's [`schema!`](https://github.com/laravel/rust-framework/blob/0.x/docs/migrations.md#squashing-migrations) and `with_schema` alongside your central dumps. Pass `--path` to write to a different location (custom paths are only loaded if embedded with `schema!` or moved to `database/schema/tenant-schema.sql`).

A few things to keep in mind:

- Schema dumps require `TENANCY_ISOLATION=database` and the database CLI tools (`sqlite3`, `mysqldump`/`mysql`, or `pg_dump`/`psql`). Loading a dump also uses those CLI tools, so install them wherever tenants are provisioned, not only where you run `tenants:dump`.
- Loading a dump does not run inside a single transaction. If loading fails partway through, drop the tenant database and recreate it instead of retrying `create_database()`. If the process was stopped while the dump loaded, the database may hold tables with no record of whose it is, and `drop_database()` refuses it: run [`tenants:adopt`](/guide/commands#tenants-adopt) for the tenant first.
- The dump includes the `tenancy_identity` table that [records whose a database is](/guide/tenants#whose-database-it-is), with no rows. When a dump is loaded, the package takes that table away, loads the dump, and writes the new tenant's record again. Work that starts as the tenant while the dump loads is refused. With PostgreSQL roles on, `tenants:dump` runs `pg_dump` as your application's role, since the tenant's role can't lock the record.
- Dumps exclude all table rows except `migrations`. If a tenant migration seeds rows, those inserts will not run for tenants built from a dump that includes that migration; put seed data in a seeder instead.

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

In a [mixed PostgreSQL app](/guide/isolation-modes#mixing-schemas-and-databases), use the same tenant migrations for schemas and databases. Leave table names unqualified. Each schema or database has its own `migrations` table. Try one tenant of each kind before rolling out to everyone.

```shell
laravel tenants:migrate --first acme --first globex --chunk 50 --plan
laravel tenants:migrate --first acme --first globex --chunk 50
laravel tenants:check --require-migrated
```

Use `--concurrency` to migrate different tenants in parallel. Run only one migration at a time for a given tenant, including the automatic migration in `create_database()`. Two deployments targeting the same tenant can both try to apply the same migration.

A failed stage stops later stages. Fix the failure and rerun the command. Each tenant resumes from its own migration history. A successful migration on one tenant stays applied if another tenant fails.

New tenant databases are migrated automatically when you call `create_database()`. To migrate existing tenants (for example, during a deployment), run:

```shell
laravel migrate --database postgres
laravel tenants:migrate
```

Name your central connection in `--database` (`postgres` here). With [strict mode](/guide/central#strict-mode) on, a command runs on no connection until it says where, so a bare `laravel migrate` fails instead of migrating central.

`tenants:migrate` runs pending migrations across all tenants, 4 tenants at a time. If a tenant's database does not exist yet, it creates it first. A failure on one tenant does not stop the others: the command prints each tenant's result and exits with status `1` if any failed.

| Option | Behavior |
| --- | --- |
| `--tenant acme` | Migrate only this tenant (repeatable) |
| `--skip-tenant acme` | Skip this tenant (repeatable; aborts if the key does not match a tenant) |
| `--concurrency 8` | Number of tenants to migrate in parallel |
| `--first acme`, `--chunk 50` | Roll the migration out in stages. See [Rolling a migration out in stages](/guide/commands#rolling-a-migration-out-in-stages) |
| `--plan` | Print the stages the other options would run, and change nothing |

Each tenant database tracks its own `migrations` table, so running `tenants:migrate` multiple times is safe.

::: warning Run it from one place
Like `migrate`, `tenants:migrate` does not acquire a distributed lock. Run it once from a single deployment step rather than on every server simultaneously.
:::

In `database` or `schema` isolation, to hold a deploy until every tenant is migrated, run `laravel tenants:check --require-migrated` after `tenants:migrate`. It fails when a ready tenant's database hasn't run every tenant migration, or its migration history can't be read. With `rows` isolation it refuses, since tenants use your central migrations. See [`tenants:check`](/guide/commands#tenants-check).

## Tenant migrations from a package

A package that adds tables to each tenant's database can expose its tenant migrations as a function:

```rust
// In the billing package
laravel::db::migrations!(pub fn tenant_migrations = "database/migrations/tenant");
```

As with any package's migrations, its `build.rs` watches the directory, so a new migration file is compiled in. See Laravel's [package migrations](https://github.com/laravel/rust-framework/blob/0.x/docs/packages.md#migrations).

Add them to your own with Laravel's `Migrations::add`, and give the combined set to the provider:

```rust
laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant");

let mut migrations = tenant_migrations();
migrations.add(billing::tenant_migrations());

let provider = TenancyServiceProvider::<Tenant>::new()
    .migrations(migrations);
```

`tenants:migrate` and `create_database()` then run both sets in filename order, on each tenant's database. Neither reaches your central database: only migrations registered with `with_migrations` or a provider's `app.migrations()` run there. So the package must not add its tenant migrations to `app.migrations()`, as it would its central ones.

Two migrations with the same name in the combined set keep the application from starting, so a package's migration can't silently take the place of yours. A tenant migration may share a name with a central one, such as a `create_cache_table` in each set, since each database keeps its own `migrations` table.

With [shared tables](/guide/isolation-modes), tenants have no database of their own, so add the package's migrations to your central ones instead.

## Schema dumps

In a mixed app, choose a database tenant for `tenants:dump`. Only new dedicated databases can load a whole database dump. Keep the migrations needed to build new schemas from scratch.

Once your app accumulates many tenant migrations, provisioning a new tenant from scratch can get slow. You can dump one tenant's schema and build future tenants from that dump instead:

```shell
laravel tenants:dump --tenant acme
```

This writes `database/schema/tenant-schema.sql` containing the schema and `migrations` table rows, with no application data. When a brand-new tenant database is created, it loads the dump first and then only runs migrations newer than the dump. Commit the file, or embed it at compile time with Laravel's [`schema!`](https://github.com/laravel/rust-framework/blob/0.x/docs/migrations.md#squashing-migrations) and `with_schema` alongside your central dumps. Pass `--path` to write to a different location (custom paths are only loaded if embedded with `schema!` or moved to `database/schema/tenant-schema.sql`).

A few things to keep in mind:

- Schema dumps require a tenant with a dedicated database and the database CLI tools (`sqlite3`, `mysqldump`/`mysql`, or `pg_dump`/`psql`). Loading a dump also uses those CLI tools, so install them wherever tenants are provisioned, not only where you run `tenants:dump`.
- Loading a dump does not run inside a single transaction. If loading fails partway through, drop the tenant database and recreate it instead of retrying `create_database()`. If the process was stopped while the dump loaded, the database may hold tables with no record of whose it is, and `drop_database()` refuses it: run [`tenants:adopt`](/guide/commands#tenants-adopt) for the tenant first.
- The dump includes the `tenancy_identity` table that [records whose a database is](/guide/tenants#whose-database-it-is), with no rows. When a dump is loaded, the package takes that table away, loads the dump, and writes the new tenant's record again. Work that starts as the tenant while the dump loads is refused. With PostgreSQL roles on, `tenants:dump` runs `pg_dump` as your application's role, since the tenant's role can't lock the record.
- Dumps exclude all table rows except `migrations`. If a tenant migration seeds rows, those inserts will not run for tenants built from a dump that includes that migration; put seed data in a seeder instead.

## Coordinating processes on one machine

By default you coordinate migrations yourself. For SQLite, MySQL or PostgreSQL databases and PostgreSQL schemas, give every participating provider the same private absolute directory on local disk.

```rust
TenancyServiceProvider::<Tenant>::new()
    .migrations(tenant_migrations())
    .coordinate_migrations("/var/lib/myapp/tenant-locks")
```

Create the directory first. Keep it outside release directories. Never remove or replace lock files while processes run. Use a filesystem with local exclusive file locks. Separate hosts, containers with separate filesystems, and network filesystems need external coordination.

Build, direct migration, provisioning, fresh, drop and teardown contend immediately by storage name. Equal names on different servers also contend. A busy target returns `tenancy::MigrationBusy`. Retry later. Start outside central transactions. The lock uses a file descriptor and no extra database session. The package reads the target again on the writer. It releases the lock before database event listeners. With coordination, fresh announces the drop after the rebuild attempt, so a drop listener can no longer prevent the rebuild.

Cancellation or process exit closes the lock handle. Losing a database connection does not release the file lock while the operation is still running. A server statement may outlive its client. Check for outstanding statements and partial changes before retrying interrupted work. Keep data migrations idempotent. This does not guarantee exactly-once effects, drain requests in other processes, or serialize seeders, model edits or manual SQL.

With coordination enabled, `pull_pending()` skips busy targets and keeps the lock on a successful handout until the outer transaction ends. Pending cleanup takes the same lock before deleting the row. Retry a busy cleanup later. A model loaded while pending cannot migrate or drop the customer's database after handout.

## Pausing and resuming a rollout

With [coordination](#coordinating-processes-on-one-machine) on, you can give a [staged rollout](/guide/commands#rolling-a-migration-out-in-stages) a name. Tenancy then saves its plan and progress under that name, so you can pause it or carry on after a failure or a crash.

```shell
laravel tenants:migrate --first acme --chunk 50 --rollout invoices
```

| Option | Behavior |
| --- | --- |
| `--status` | Show each stage, and the tenants that failed or were interrupted. Changes no tenant |
| `--pause` | Start no more tenants. The ones being migrated finish, then the run exits with `1` |
| `--resume` | Carry on with the tenants that haven't been migrated, and look again at skipped ones |
| `--retry-failed` | Migrate only the failed and interrupted tenants again |

Use one option at a time with `--rollout`.

```shell
laravel tenants:migrate --rollout invoices --status
laravel tenants:migrate --rollout invoices --pause
laravel tenants:migrate --rollout invoices --retry-failed
laravel tenants:migrate --rollout invoices --resume
```

A run can exit successfully with skipped tenants. In that case `--status` says `waiting for skipped tenants`. Use `--resume` once they are ready. A rollout is complete when every tenant has a recorded success.

A rollout keeps its own tenants and stages, so these don't take `--tenant`, `--first` or `--chunk`. A tenant you add later isn't part of it. When it's complete, run `tenants:check --require-migrated` to find any tenant left behind.

When you pause a retry with failed tenants left, continue with `--retry-failed` first. `--resume` refuses while a tenant is failed or interrupted. An interrupted tenant is one whose migration had started when the process died, so what it changed isn't known. Its database may still be running a statement, or hold part of a change on MySQL, which can't roll back most schema changes. Check it before `--retry-failed`.

A named rollout rewrites the full progress file before and after each tenant. Doubling the tenant count roughly quadruples the bytes written. If you only need staged deployment, use `--first` and `--chunk` without `--rollout`. An unsaved run keeps the stage checks but has no saved plan to pause or resume.

Status and pause also verify the central database. A running process refuses a changed owner or unexpected progress in the saved entry. Keep the directory private and never edit the files by hand.

Before each tenant, Tenancy finds it again by its primary key and checks that its key and database are the ones in the plan. A tenant that was deleted, torn down, renamed or moved fails, and so does a later tenant given the same key. Retrying can't fix that: start a rollout with a new name. Tenants that are already migrated have nothing left to run.

Things to know:

- A name is 1 to 64 lowercase letters, digits, `-` and `_`, and is used once. Tenancy never replaces or deletes a saved rollout.
- Only one process runs a rollout at a time. Another gets an error.
- The build must have the same tenant migrations, by name, and the same central database. You can fix a failed migration's code and retry, but Tenancy compares names only, so it can't tell that the code changed. Tenants migrated before the fix keep what the old code did.
- Changing a database server's address, user or URL options counts as a move. Changing the password in the URL doesn't.
- You can't use `--seed`, `--seeder` or `--plan` with `--rollout`. Seed afterwards with [`tenants:seed`](/guide/commands).
- The files are in `rollouts` inside your coordination directory, readable only by the user that made them. They hold tenant keys, primary keys and digests of where databases are, never a URL, password or error. Errors go to your application's logs, which may quote what the database said.
- It needs Unix and one machine, with the directory on a persistent local disk. If the files can't be locked, read or saved, no more tenants are started.

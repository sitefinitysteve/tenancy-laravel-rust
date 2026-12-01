# Choosing how tenants are kept apart

There are three ways to keep one tenant's data from another's. You choose one with `TENANCY_ISOLATION`, and the rest of the package works the same whichever you choose: identification, `tenant.run(..)`, jobs, sessions, and tests.

| `TENANCY_ISOLATION` | Each tenant has | Database | Good for |
| --- | --- | --- | --- |
| `rows` | Its rows in tables every tenant shares | PostgreSQL | Many tenants, one schema to migrate |
| `schema` | A schema in your central database | PostgreSQL | Tenants that need tables of their own, on one database |
| `database` (the default) | A database | PostgreSQL, MySQL, SQLite | The strongest separation, and per-tenant backups |

```ini
TENANCY_ISOLATION=rows
```

## Shared tables

With `rows`, every tenant's rows live in the same tables of your central database. Each row belongs to a tenant, and PostgreSQL's [row-level security](https://www.postgresql.org/docs/current/ddl-rowsecurity.html) shows each tenant its own rows and no others.

Say which tables belong to tenants, in the migration that creates each one:

```rust
// database/migrations/2026_12_01_000001_create_projects_table.rs
use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("projects", |table| {
            table.id();
            table.string("name");
            table.timestamps();
        })
        .await?;

    tenancy::belongs_to_tenant(tx, "projects").await
}
```

`belongs_to_tenant` adds a `tenant_id` column that holds the tenant's [key](/guide/tenants#the-tenant-key), an index on it, and the policy. From then on:

- **Your models don't change.** `Project` needs no `tenant_id` field. `Project::query().get()` returns the current tenant's projects, with no `where` clause, and `create!(Project { .. })` fills the column in.
- **The rule is the database's, not your code's.** A query that forgets the tenant can't see another tenant's rows, and neither can raw SQL. A tenant can't update or delete another tenant's rows, insert a row as another tenant, or move a row to one.
- **The central context sees every tenant's rows**, which is what an admin screen or a report needs. It can delete them, and it can't insert or change one: a row with no tenant would belong to nobody. To write a tenant's rows from the central context, use `tenant.run(..)`.

These migrations are your application's ordinary ones, run with `migrate`. There's no `database/migrations/tenant` directory, and `tenants:migrate` has nothing to do. Don't pass `.migrations(..)` to the provider.

`tenant.create_database()` creates nothing here. It checks the tenant's key, and that row-level security applies. `tenant.drop_database()` deletes the tenant's rows from every table that belongs to tenants, in an order that respects the foreign keys between them.

::: danger Connect as an ordinary role
PostgreSQL doesn't apply row-level security to a superuser, or to a role with `BYPASSRLS`. With either, every tenant would see every row. The package checks the role before any tenant runs and refuses with an error, so this fails loudly. Give your application a role of its own, as you would in production anyway.
:::

::: warning Unique indexes span every tenant
A unique index on `users.email` allows one such email across all your tenants. To allow one for each tenant, make the index on `tenant_id` and `email` together.
:::

A table that already has rows can't be given to tenants with `belongs_to_tenant`, because those rows have no tenant to belong to.

## A schema for each tenant

With `schema`, your central PostgreSQL database holds a schema for each tenant, named after the tenant's key with your prefix: `tenant_acme`. A tenant's connection sees its own schema and no other.

Everything in the [migrations guide](/guide/migrations) applies as written: your tenant migrations live in `database/migrations/tenant`, `tenant.create_database()` creates the schema and runs them, `tenants:migrate` migrates every tenant, and `tenant.drop_database()` drops the schema with everything in it.

A tenant's connection doesn't see the `public` schema, so a table name can't reach your central tables by accident. That also hides anything an extension installs in `public`, such as the `citext` type. Name those with their schema in a tenant migration: `public.citext`.

## A database for each tenant

With `database`, the default, each tenant has a database of its own on your central database's server, named `tenant_acme`. This is the only choice on MySQL and SQLite. The [tenants](/guide/tenants#the-tenants-database) and [migrations](/guide/migrations) guides describe it.

## Connections

In every mode, a tenant has a small connection pool of its own, of at most `TENANCY_MAX_CONNECTIONS` connections, opened on the tenant's first query and closed again when the tenant is idle. That holds for shared tables too: it's how PostgreSQL knows which tenant a connection speaks for. An application with a great many tenants active at once should put a pooler such as PgBouncer, in session mode, in front of PostgreSQL.

## Testing

The package's own tests run every mode on PostgreSQL. With Laravel's `refresh_database`, a test runs on a numbered copy of your central database, and tenants that share your central database, with `rows` or `schema`, share that copy.

Each tenant's connection has a transaction of its own in such a test, which is rolled back when the test ends. So in a `rows` test, what a tenant writes is seen by that tenant, and not by the central context or another connection until it would have been committed.

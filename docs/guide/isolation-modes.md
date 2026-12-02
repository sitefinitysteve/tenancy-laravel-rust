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
- **With no tenant, there are no rows.** In the central context, a tenants' table looks empty, and nothing can be added to it. A job that forgets `TenantAware`, or a query that strays from its tenant, finds nothing, where it would otherwise find every tenant's data.

These migrations are your application's ordinary ones, run with `migrate`. There's no `database/migrations/tenant` directory, and `tenants:migrate` has nothing to do. Don't pass `.migrations(..)` to the provider.

`tenant.create_database()` creates nothing here. It checks the tenant's key, and that row-level security applies. `tenant.drop_database()` deletes the tenant's rows from every table that belongs to tenants, in an order that respects the foreign keys between them, and in one transaction: either all of the tenant's rows go, or none do.

### Reading across tenants

An admin screen or a report that reads every tenant's rows does it on purpose, through a connection whose PostgreSQL role has `BYPASSRLS`. Configure that connection beside your default one, and name it where you need it:

```rust
let projects = db::using_connection("reports", async { Project::query().count().await }).await?;
```

To write one tenant's rows from the central context, use `tenant.run(..)`.

::: danger Connect as an ordinary role
PostgreSQL doesn't apply row-level security to a superuser, or to a role with `BYPASSRLS`. With either as your default connection's role, every tenant would see every row. The package checks the role before any tenant runs and refuses with an error, so this fails loudly. Give your application a role of its own, as you would in production anyway.
:::

### What row-level security doesn't cover

The policy applies to reading and writing rows through ordinary queries, which is everything your models and query builder do. PostgreSQL leaves some things outside it:

- **`TRUNCATE`** empties a table for every tenant. Never run it on a tenants' table as a tenant.
- **The setting can be changed by SQL.** A statement that runs `set_config('tenancy.tenant', ..)` speaks for another tenant from then on. Your code never does this, so it's a matter of SQL injection: a tenant that can run SQL of its choosing isn't held by this mode.
- **Tables that don't belong to tenants are everyone's.** Your `tenants` table, the queue's tables, the `cache` table, and any table you haven't passed to `belongs_to_tenant` are readable in every tenant's context.
- **A view owned by a superuser** shows every tenant's rows. Create views as your application's role, or with `security_invoker = true`.
- **Sequences are shared**, so one tenant's IDs reveal roughly how many rows all tenants have created.

When a tenant must be held even against SQL of its own choosing, give each tenant a database.

### Unique values

A unique index made with the table allows each value once across every tenant, and its error tells one tenant that another has the value. `belongs_to_tenant` refuses a table that has one. The same goes for an exclusion constraint, and for a primary key on anything but `id`: give the table an `id`, and make the natural key unique within each tenant. Leave `unique()` out of the table, and add the index afterwards with `tenancy::rows::unique`, which makes the values unique within each tenant:

```rust
tx.schema()
    .create("users", |table| {
        table.id();
        table.string("email");
        table.timestamps();
    })
    .await?;

tenancy::belongs_to_tenant(tx, "users").await?;
tenancy::rows::unique(tx, "users", &["email"]).await
```

### Foreign keys

PostgreSQL doesn't apply row-level security when it checks a foreign key. A plain foreign key from `tasks.project_id` to `projects.id` would let one tenant's task point at another tenant's project. `belongs_to_tenant` refuses a table that has one to a tenants' table, to itself, or from a tenants' table. Leave the constraint out of the table, and add it afterwards with `tenancy::rows::foreign_key`, which ties the row to a row of the same tenant:

```rust
tenancy::belongs_to_tenant(tx, "tasks").await?;
tenancy::rows::foreign_key(tx, "tasks", "project_id", "projects").await
```

### Never give a tenant's key to another tenant

Rows are tagged with the tenant's key. Delete a tenant's row from your `tenants` table only after `tenant.drop_database()` has succeeded, or a later tenant given the same key inherits what's left. The simplest rule is to never reuse a key.

A table that already has rows can't be given to tenants with `belongs_to_tenant`, because those rows have no tenant to belong to.

## A schema for each tenant

With `schema`, your central PostgreSQL database holds a schema for each tenant, named after the tenant's key with your prefix: `tenant_acme`. A tenant's connection sees its own schema and no other.

Everything in the [migrations guide](/guide/migrations) applies as written: your tenant migrations live in `database/migrations/tenant`, `tenant.create_database()` creates the schema and runs them, `tenants:migrate` migrates every tenant, and `tenant.drop_database()` drops the schema with everything in it.

### Extensions

A tenant's connection doesn't see the `public` schema, so a table name can't reach your central tables by accident. That also hides what an extension installs there, such as `pg_trgm`'s `similarity()`.

Put your extensions in a schema of their own, and add it to every tenant's search path:

```sql
CREATE SCHEMA extensions;
CREATE EXTENSION pg_trgm SCHEMA extensions;   -- or: ALTER EXTENSION pg_trgm SET SCHEMA extensions;
```

```ini
TENANCY_SEARCH_PATH=extensions
```

The schemas you list come after the tenant's own, so the tenant's tables win. `public` can't be listed while your central tables are in it, and the application won't start if it is: a tenant that's missing a table would silently read your central table of the same name.

The other way round is to move your central tables instead, and leave the extensions where they are. See [Central in a schema of its own](/guide/central#central-in-a-schema-of-its-own).

### What a schema doesn't stop

The search path decides what a name with no schema in front of it means. It isn't a permission. Every tenant's connection signs in as the same PostgreSQL role, which owns every schema, so SQL that names another schema outright, such as `tenant_globex.projects` or `public.tenants`, is allowed. Your models and query builder never write that, so this matters for raw SQL, and for SQL injection.

To have PostgreSQL refuse it, give each tenant a role of its own:

```ini
TENANCY_SCHEMA_ROLES=true
```

`tenant.create_database()` then creates a role named after the schema, makes it the schema's owner, and lets it use the schemas of `TENANCY_SEARCH_PATH`. The tenant's connections run as that role, which can't use another tenant's schema or your central tables. `tenant.drop_database()` drops the role with the schema.

- Your application's role needs `CREATEROLE`, and has to own the schemas of `TENANCY_SEARCH_PATH`, so that it can let each tenant's role into them.
- Every role can use the `public` schema and call its functions unless you say otherwise. To close that too, run `REVOKE ALL ON SCHEMA public FROM PUBLIC`.
- Turn it on before you create tenants. A schema made without it stays owned by your application's role.
- It stops mistakes, and SQL injection that can only read or write rows. Injected SQL that can run any statement can run `RESET ROLE`, so it isn't a substitute for a separate database per tenant.

## A database for each tenant

With `database`, the default, each tenant has a database of its own on your central database's server, named `tenant_acme`. This is the only choice on MySQL and SQLite. The [tenants](/guide/tenants#the-tenants-database) and [migrations](/guide/migrations) guides describe it.

### What a database doesn't stop on MySQL

PostgreSQL can't query one database from another, so a tenant's connection there reaches its own database and nothing else. MySQL can: every tenant's connection signs in as your application's user, so SQL that names another database outright, such as `tenant_globex.projects`, or your central database's tables, is allowed. Your models and query builder never write that, so this matters for raw SQL, and for SQL injection.

To have MySQL refuse it, give each tenant a user of its own:

```ini
TENANCY_DATABASE_USERS=true
```

`tenant.create_database()` then creates a user named after the database, which can use that database and no other, and the tenant's connections sign in as it. `tenant.drop_database()` drops the user with the database.

- The user's password is worked out from `APP_KEY`, so nothing stores it. Changing `APP_KEY` locks every tenant out of its database until `tenants:migrate` sets each password again, so run it in the same deployment. `APP_PREVIOUS_KEYS` isn't used for this.
- Your application's user needs `CREATE USER`, and the `GRANT OPTION` to pass on its rights to tenants' databases.
- The statements that set a password run on a connection of their own, which your [query listeners](https://github.com/laravel/rust-framework/blob/0.x/docs/database.md#listening-for-queries) don't hear, and an error from one never shows it. A password doesn't reach your logs.
- A MySQL user name has 32 characters at most, and the user is named after the database, prefix and all.
- It works with MySQL and MariaDB, and `database` isolation. The application doesn't start with it on anything else.
- Turn it on before you create tenants, or run `tenants:migrate` afterwards, which makes the users for the tenants you have.
- The package resets the password of the user it names, and drops it with the database, so it only ever names users of its own. `TENANCY_DATABASE_PREFIX` can't be empty, a tenant's database must start with it, and it can't be an account your application signs in as, or `root`. Keep the prefix apart from every other account's name on the server.

## Connections

In every mode, a tenant has a small connection pool of its own, opened on the tenant's first query and closed again when the tenant is idle. That holds for shared tables and schemas too: it's how PostgreSQL knows which tenant a connection speaks for.

Two settings bound what one process can open:

| Setting | Default | What it limits |
| --- | --- | --- |
| `TENANCY_MAX_CONNECTIONS` | `3` | The connections in each tenant's pool |
| `TENANCY_MAX_OPEN_TENANTS` | `20` | The tenants that keep a pool at once |

With the defaults, one process holds at most 60 tenant connections, plus your central pool. PostgreSQL accepts 100 connections in all by default, and every web server, worker, and scheduler you run is a process of its own. Work out `TENANCY_MAX_OPEN_TENANTS` × `TENANCY_MAX_CONNECTIONS` + your central pool, times your processes, and keep it under the server's `max_connections`. The first time a tenant is used, the package compares one process's share with the server's limit, and writes a warning to your log when it's over.

The limit on open tenants gives way while tenants are busy: a tenant with work in flight never loses its pool. For many tenants active at once, put a pooler such as PgBouncer, in session mode, in front of PostgreSQL.

## Testing

The package's own tests run every mode on PostgreSQL. With Laravel's `refresh_database`, a test runs on a numbered copy of your central database, and tenants that share your central database, with `rows` or `schema`, share that copy.

Each tenant's connection has a transaction of its own in such a test, which is rolled back when the test ends. So in a `rows` test, what a tenant writes is seen by that tenant, and not by the central context or another connection until it would have been committed.

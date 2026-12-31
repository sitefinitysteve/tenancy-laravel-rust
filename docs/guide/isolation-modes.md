# Choosing how tenants are kept apart

Choose an isolation mode for the application with `TENANCY_ISOLATION`. On PostgreSQL you can also [mix schemas and databases](#mixing-schemas-and-databases). The environment setting is case-insensitive and an unknown value stops the application at boot. Identification, `tenant.run(..)`, queues and sessions work the same way across all three modes.

| `TENANCY_ISOLATION` | Where each tenant's data lives | Supported databases | Best for |
| --- | --- | --- | --- |
| `rows` | Shared tables filtered by row-level security | PostgreSQL | Large numbers of tenants with one schema to migrate |
| `schema` | Dedicated schema inside your central database | PostgreSQL | Per-tenant tables without managing separate databases |
| `database` (default) | Dedicated database per tenant | PostgreSQL, MySQL, SQLite | Strongest isolation and per-tenant backups |

```ini
TENANCY_ISOLATION=rows
```

See [platform support](/guide/platforms) for a feature matrix by database and [Laravel Cloud deployment checks](/guide/platforms#laravel-cloud).

## Mixing schemas and databases

On PostgreSQL you can give most tenants a schema in the central database and give an enterprise tenant a database of its own. Both use the same model, routes, jobs, tenant migrations and connection budget. The choice lives on your central tenant row. Reading that row already tells the package where to connect.

Keep `TENANCY_ISOLATION=schema` if your tenants have schemas today. If they have databases, keep `TENANCY_ISOLATION=database` and use `Isolation::Database` below. An app that uses shared tables (`rows`) can't mix in either kind. With no isolation column, the setting continues to apply to every tenant.

### Add the column

In a **central** migration, choose the default that matches every existing tenant's storage. This fills in existing rows and sets the default for new ones. It doesn't move data.

```rust
use laravel::db::Transaction;
use tenancy::Isolation;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tenancy::add_isolation_column(tx, "tenants", "isolation", Isolation::Schema).await
}
```

The migration adds a required string column and a PostgreSQL trigger. It accepts only `schema` and `database` and rejects a change after insert, including a direct SQL update. Keep the trigger with the table when you restore a backup. The package checks it on first use and with `tenants:check`.

Add `pub isolation: String` to your tenant model and point the package at the column.

```rust
use laravel::model::Column;
use tenancy::Tenantable;

impl Tenantable for Tenant {
    fn isolation_column() -> Option<Column<Self, String>> {
        Some(Tenant::isolation)
    }
}
```

Run the central migration before deploying code that reads the column. In strict mode, pass your central connection name to `laravel migrate --database central`. Restart every web process, queue worker and scheduler with the new model **before creating the first tenant of the other kind**. An old process assumes every tenant uses the application's configured mode. Once you have both kinds, keep the column and model hook in place.

### Choose at signup

Make the choice in your signup code. A tenant's plan can change later without changing where its data lives. Moving an existing tenant between a schema and a database requires a separate data migration. The package doesn't automate that move.

```rust
use laravel::model::create;
use tenancy::TenantOperations;

let acme = create!(Tenant { slug: "acme", name: "Acme", isolation: "schema" }).await?;
let globex = create!(Tenant { slug: "globex", name: "Globex", isolation: "database" }).await?;

acme.create_database().await?;
globex.create_database().await?;
```

Only a database tenant can return a server from [`database_server()`](/guide/tenants#the-tenant-s-database), and it must be PostgreSQL. Give every tenant a distinct target name across both kinds. PostgreSQL roles share a namespace across the server. The package also refuses to create a database when a schema of that name remains in central, or a schema when the database remains on that server.

Use `tenants:list` to see the choice for each tenant. [Run one migration command](/guide/migrations#running-tenant-migrations) for both kinds. If you use [pending tenants](/guide/tenants#pending-tenants), keep that supply in the configured default mode. Create tenants of the other kind directly or through [provisioning](/guide/provisioning).

### Permissions and connections

You can enable both [schema logins](#a-user-for-each-tenant) and [database logins](#a-role-for-each-tenant-on-postgresql) in the same app. Each setting applies to its own tenants. Before revoking `CONNECT` from `PUBLIC` on central, grant it to your application and any existing schema logins that need it. In a mixed app, creating or migrating a schema grants its login `CONNECT` on central if missing. The application must be able to grant it. Database logins get no such grant.

Both kinds share `TENANCY_MAX_OPEN_TENANTS`. Allow an extra central session for each concurrent create, adoption or drop. It holds a lock on the target name while the package checks and changes its storage. Requests using a warm pool need no extra query to choose a mode.

## Shared tables

In `rows` mode, every tenant's data lives in shared tables inside your central PostgreSQL database. Each row is tagged with a tenant key, and PostgreSQL [row-level security](https://www.postgresql.org/docs/current/ddl-rowsecurity.html) restricts every query to the active tenant's rows.

Mark each tenant-owned table in its migration with `tenancy::rows::belongs_to_tenant`:

```rust
// database/migrations/2026_12_01_000001_create_projects_table.rs
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("projects", |table| {
            table.id();
            table.string("name");
            table.timestamps();
        })
        .await?;

    tenancy::rows::belongs_to_tenant(tx, "projects").await
}
```

`belongs_to_tenant` adds a `tenant_id` column storing the tenant's [key](/guide/tenants#the-tenant-key), creates an index on it, and attaches the row-level security policy. From there:

- Your models stay unchanged. `Project` does not need a `tenant_id` field: `Project::query().get()` automatically returns only the current tenant's rows, and `create!(Project { .. })` fills in `tenant_id` for you.
- Isolation is enforced by PostgreSQL, not application code. Even raw SQL or a query that forgets a `WHERE` clause cannot read, update, or delete another tenant's rows, insert a row for another tenant, or move a row to another tenant.
- Unscoped queries return no rows. In the central context (or in a job that forgot `TenantAware`), tenant tables appear empty and reject inserts, rather than returning every tenant's data.

These are ordinary application migrations run with `migrate`. Do not create a `database/migrations/tenant` folder or pass `.migrations(..)` to the provider; `tenants:migrate` is a no-op in `rows` mode.

`tenant.create_database()` does not create a database here; it validates the tenant's key and checks that row-level security is active. `tenant.drop_database()` deletes the tenant's rows from every tenant table in foreign-key order inside a single transaction, so either all of the tenant's data is removed or none of it is.

Commit the tenant's central record before starting tenant work. A fresh connection checks the tenant key and primary key against committed data. It refuses a missing or mismatched owner, including a tenant you just created in an open central transaction.

### Reading across tenants

For admin dashboards or reports that intentionally read across all tenants, configure a separate PostgreSQL connection whose role has `BYPASSRLS`, and use it explicitly where needed:

```rust
let projects = db::using_connection("reports", async { Project::query().count().await }).await?;
```

To write data for a specific tenant from central code, use `tenant.run(..)`.

::: danger Connect as an ordinary role
PostgreSQL skips row-level security for superusers and roles with `BYPASSRLS`. If your default connection uses either, every tenant would see every row. The package checks your connection's role before running any tenant work and fails loudly if RLS is bypassed. Always give your application a regular, non-superuser role.
:::

### What row-level security doesn't cover

Row-level security governs normal `SELECT`, `INSERT`, `UPDATE`, and `DELETE` queries (everything your models and query builder run). PostgreSQL has a few exceptions to keep in mind:

- `TRUNCATE` empties the entire table for every tenant. Never run `TRUNCATE` on a tenant table in a tenant context.
- Arbitrary SQL can call `set_config('tenancy.tenant', ..)` to switch tenants on that connection. Your own queries will not do this, so it is a SQL injection concern: if tenants can run arbitrary SQL, use database-per-tenant isolation instead.
- Tables without `belongs_to_tenant` (such as `tenants`, queue tables, and `cache`) are readable from any tenant context.
- Views owned by a superuser bypass RLS and expose all tenants' rows. Create views as your application's role, or define them with `security_invoker = true`.
- Auto-increment sequences are shared across tenants, so sequential IDs roughly reveal total row volume across all tenants.

If you need isolation strong enough to withstand arbitrary SQL from a tenant, use `database` mode.

### Unique values

A normal unique index applies across all tenants, which prevents two tenants from using the same value (like an email address) and leaks whether another tenant already has it. `belongs_to_tenant` rejects tables that already have unique indexes, exclusion constraints, or a primary key on anything other than `id`. Use a standard `id` primary key, omit `.unique()` from the table definition, and add a tenant-scoped unique index afterward with `tenancy::rows::unique` (passing one column name or an array of columns, matching the schema builder):

```rust
tx.schema()
    .create("users", |table| {
        table.id();
        table.string("email");
        table.timestamps();
    })
    .await?;

tenancy::rows::belongs_to_tenant(tx, "users").await?;
tenancy::rows::unique(tx, "users", "email").await?;
// Multi-column unique index:
tenancy::rows::unique(tx, "memberships", ["team_id", "user_id"]).await
```

### Foreign keys

PostgreSQL does not enforce row-level security when checking foreign key constraints, so a plain foreign key from `tasks.project_id` to `projects.id` would allow one tenant's task to reference another tenant's project. `belongs_to_tenant` rejects tables with plain foreign keys to, from, or within tenant tables. Omit the constraint during table creation and add a tenant-scoped foreign key afterward with `tenancy::rows::foreign`:

```rust
tenancy::rows::belongs_to_tenant(tx, "tasks").await?;
tenancy::rows::foreign(tx, "tasks", "project_id")
    .on("projects")
    .cascade_on_delete()
    .await
```

The builder supports `.cascade_on_delete()`, `.null_on_delete()`, `.restrict_on_delete()`, and `.no_action_on_delete()`. `.null_on_delete()` emits `ON DELETE SET NULL (column)` so only the referencing column is cleared while `tenant_id` stays intact; it requires PostgreSQL 15 or later.

### Never give a tenant's key to another tenant

Because rows are tagged with the tenant's key, only delete a tenant's row from `tenants` after `tenant.drop_database()` succeeds. Otherwise, a future tenant created with the same key would inherit the leftover rows. The safest rule is to never reuse tenant keys.

`belongs_to_tenant` also refuses to run on a table that already contains rows, since existing rows have no tenant assigned.

## A schema for each tenant

In `schema` mode, your central PostgreSQL database contains one schema per tenant (such as `tenant_acme`). Each tenant's connection only sees its own schema.

Everything in the [migrations guide](/guide/migrations) works the same way as in database mode: tenant migrations live in `database/migrations/tenant`, `tenant.create_database()` creates the schema and runs them, `tenants:migrate` migrates all tenants, and `tenant.drop_database()` drops the schema and all of its tables.

### Extensions

A tenant's connection excludes `public` from its search path so unqualified table names cannot accidentally hit central tables. As a side effect, PostgreSQL extensions installed in `public` (such as `pg_trgm`'s `similarity()`) are hidden too.

You can install extensions in a dedicated schema and add it to `TENANCY_SEARCH_PATH`:

```sql
CREATE SCHEMA extensions;
CREATE EXTENSION pg_trgm SCHEMA extensions;   -- or: ALTER EXTENSION pg_trgm SET SCHEMA extensions;
```

```ini
TENANCY_SEARCH_PATH=extensions
```

Schemas in `TENANCY_SEARCH_PATH` come after the tenant's own schema, so tenant tables always take precedence. You cannot add `public` to `TENANCY_SEARCH_PATH` while your central tables still live in `public` (the app refuses to start, because a missing tenant table would silently fall back to a central table of the same name).

Alternatively, move your central tables into their own schema and leave extensions in `public`. See [Central in a schema of its own](/guide/central#central-in-a-schema-of-its-own).

### What a schema doesn't stop

A PostgreSQL search path only controls how unqualified names resolve; it is not a permission boundary. Because every tenant connection logs in as the same database role, raw SQL that qualifies another schema explicitly (like `tenant_globex.projects` or `public.tenants`) will succeed. Models and the query builder never generate schema-qualified names, so this mainly matters for raw SQL and SQL injection.

To enforce schema boundaries at the permission level, enable per-tenant PostgreSQL roles:

```ini
TENANCY_SCHEMA_ROLES=true
```

With this enabled, `tenant.create_database()` creates a role named after the schema, assigns it ownership of the schema, and grants usage on `TENANCY_SEARCH_PATH`. Tenant connections run under that role, blocking access to other tenants' schemas and central tables. `tenant.drop_database()` drops the role along with the schema.

When several tenants need access to the same database or extension schema, PostgreSQL updates one shared list of permissions. The package takes turns changing that list. Tenant migrations and requests can still run in parallel. Dropping a tenant removes its grants even if you changed `TENANCY_SEARCH_PATH` since you created it.

A few requirements and limits to know:

- Your application's database role needs `CREATEROLE` and must own the schemas listed in `TENANCY_SEARCH_PATH` so it can grant tenants access to them.
- The application writes `tenancy_identity` as itself in each tenant schema. With the default PostgreSQL `INHERIT` setting, membership in the tenant role gives it the access it needs. With `NOINHERIT` and no other grants, provisioning stops with a permission error before tenant migrations run.
- By default, PostgreSQL lets all roles use `public` and call its functions. Run `REVOKE ALL ON SCHEMA public FROM PUBLIC` if you want to lock that down too.
- Enable `TENANCY_SCHEMA_ROLES` before creating tenants; existing schemas stay owned by your application's role.
- Because a tenant's connection switches to its role and dropping the tenant drops everything that role owns, the package strictly scopes which role names it touches: `TENANCY_DATABASE_PREFIX` cannot be empty, every tenant's schema must start with that prefix, and the schema name cannot match the role your application signs in as. When creating, connecting to, or dropping a tenant, any existing role of that name that can sign in, has privileges of its own (such as `SUPERUSER` or `CREATEROLE`), or belongs to another role is refused. Choose a prefix that does not collide with any other PostgreSQL role on the server.
- Each tenant's connection still signs in as your application's role and switches to the tenant's role with `SET ROLE`. Your application's role is a member of every tenant's role, so a connection can switch back: `RESET ROLE`, `SET ROLE NONE`, `RESET SESSION AUTHORIZATION`, or `DISCARD ALL` gives it your application's access to every schema again. Per-tenant roles stop accidental cross-schema queries and SQL injection that can only read or write, but not injection that can run any statement. Turn on [schema users](#a-user-for-each-tenant) to close that.

### A user for each tenant

To make each tenant's connection sign in as the tenant's own role, as `TENANCY_DATABASE_USERS` does in `database` mode, turn on schema users as well:

```ini
TENANCY_SCHEMA_ROLES=true
TENANCY_SCHEMA_USERS=true
```

The connection then has no other role to switch back to. `RESET ROLE` and `SET SESSION AUTHORIZATION` leave it as the tenant's role, and `RESET ALL` and `DISCARD ALL` reset its search path to the tenant's schema, because the package sets that as the role's own default too. Every new connection checks that it signed in as the tenant's role before it runs anything.

Details to keep in mind:

- Each role's password is worked out from `APP_KEY` and the tenant's primary key, so nothing needs to be stored and a later tenant given the same key gets a different password. PostgreSQL is sent a SCRAM verifier, never the password, so a server that logs statements logs nothing anyone can sign in with. If you rotate `APP_KEY`, run `tenants:migrate` in the same deployment to set every role's password again.
- `tenant.create_database()` makes the role able to sign in. Enable the setting before creating tenants, or run `tenants:migrate` afterward to update existing tenants. Turning it off and running `tenants:migrate` makes the roles unable to sign in again.
- The package marks each role it makes with a comment naming the tenant's primary key. A role in your prefix without the tenant's mark is refused unless it looks like one the package made before 0.16: it can't sign in, owns the tenant's schema, and was granted nothing on a table or sequence outside it. So a role a DBA made, or one marked as another tenant's, such as one a deleted tenant left behind, is refused: the package never sets its password or drops it.
- `tenant.drop_database()` stops the role signing in, ends its connections in every process, and waits until PostgreSQL shows none left, before it drops the schema and the role. Every process takes a lock on the role while it makes, checks, or drops it, so two processes never work on one role at once.
- Your server's `pg_hba.conf` must let the tenants' roles sign in with a password (`scram-sha-256`) from where your application runs.
- Requires schema tenants (including a mixed app) and `TENANCY_SCHEMA_ROLES=true`. The application refuses to start without them, or without `APP_KEY`.
- By default PostgreSQL lets every role use `public` and run the functions in it. Your central tables there aren't granted to tenants' roles, but run `REVOKE ALL ON SCHEMA public FROM PUBLIC` if you want to lock that down too.

### Check a managed PostgreSQL deployment

See the setup guides for [Neon](/guide/neon), [PlanetScale](/guide/planetscale) and [Supabase](/guide/supabase). Start with a disposable database and the same provisioning permissions you plan to deploy.

1. Run your central migrations. The application needs permission to create tables in its central schema as well as permission to create tenant schemas in the database.
2. Provision and migrate two tenants, `bluefinch` and `acme`. This exercises session advisory locks, role comments, membership grants, schema ownership and the identity marker. Keep the same provisioning role for later migrations and teardown.
3. Run the following query inside each [tenant scope](/guide/running-as-a-tenant), then repeat it for the first tenant after using the second.

```sql
SELECT session_user, current_user, current_schema();
```

With the default prefix and schema users enabled, all three values should be `tenant_bluefinch` for the first tenant and `tenant_acme` for the second. Write a different row in each tenant. Check that each reads only its own row and that explicitly qualified reads of the other tenant's private table and a private central table fail.

Leave a second worker connected to `bluefinch` and delete that tenant through your application. Verify that its sessions end, its schema and role disappear, and `acme` still reads its row. Teardown needs permission to disable logins and call `pg_terminate_backend` on tenant sessions. If a check fails, resolve the permissions or endpoint issue before deploying. Keep strict mode and tenant logins enabled.

### PostgreSQL connection usernames

If your provider routes connections by username, set `TENANCY_POSTGRES_USERNAME_SUFFIX` to the routing suffix, including the leading dot. With `.abc123xyz`, the role `tenant_bluefinch` signs in as `tenant_bluefinch.abc123xyz`. The SQL role, schema, password derivation and identity checks stay the same.

Use this with [schema logins](#a-user-for-each-tenant). The same setting works with [PostgreSQL database users](#a-role-for-each-tenant-on-postgresql). It affects only generated PostgreSQL logins. Central and administrative connections keep their original credentials. MySQL, MariaDB, SQLite, shared tables and connections using `SET ROLE` get no suffix.

- Omit the setting for ordinary PostgreSQL. Laravel reads an empty environment value as unset. No route is inferred from the hostname or username. To set it in Rust, use `config.section_mut::<tenancy::PostgresConfig>().username_suffix = Some(".abc123xyz".into());` in `with_config`.
- Use one leading dot followed by ASCII letters, digits, hyphens or underscores. Supply the literal suffix without URL encoding. Spaces, a second dot, URL delimiters and pooler selectors are refused.
- Name the central database explicitly, including in any read and write URLs. Keep the provider's hostname, port, TLS settings and options. A dotted central username must match the configured suffix. A tenant's [separate PostgreSQL server](/guide/tenants#a-database-server-of-the-tenant-s-own) must use the same explicit suffix for generated logins. The package refuses a different route and never retries with the central credentials.
- Rebuild application and worker pools when you change routes or credentials. Changing a suffix doesn't rotate a tenant password. When rotating `APP_KEY`, follow the [schema login instructions](#a-user-for-each-tenant).

#### Deploying on PlanetScale

Follow the [PlanetScale PostgreSQL guide](/guide/planetscale) to configure your branch, size tenant pools and check provisioning permissions.

## A database for each tenant

In `database` mode (the default), each tenant gets its own database on your database server (such as `tenant_acme`). This is the only supported mode on MySQL and SQLite. See the [tenants](/guide/tenants#the-tenant-s-database) and [migrations](/guide/migrations) guides for details.

### What a database doesn't stop on MySQL

PostgreSQL connections cannot query across databases, so a PostgreSQL tenant connection is strictly confined to its own database. MySQL *does* allow cross-database queries: because every tenant connection logs in as your application's MySQL user by default, raw SQL referencing `tenant_globex.projects` or your central database will succeed. Models and the query builder never write cross-database queries, so this matters for raw SQL and SQL injection.

To make MySQL block cross-database queries, enable per-tenant MySQL users:

```ini
TENANCY_DATABASE_USERS=true
```

With this enabled, `tenant.create_database()` creates a MySQL user named after the tenant's database with privileges restricted to that database alone, and tenant connections log in as that user. `tenant.drop_database()` drops both the user and the database.

Details to keep in mind:

- Each user's password is derived deterministically from `APP_KEY`, so nothing needs to be stored. If you rotate `APP_KEY`, run `tenants:migrate` in the same deployment to update every tenant user's password (`APP_PREVIOUS_KEYS` is not used here).
- Your application's MySQL user needs `CREATE USER` and `GRANT OPTION` so it can grant privileges on tenant databases, and `SELECT` on the `mysql` schema (`GRANT SELECT ON mysql.* TO ...`) so a [teardown](/guide/tenants#tearing-a-tenant-down-now) can check what the tenant's user was granted and that it's gone before it finishes. Without it, a teardown stops before it drops anything, with an error that says so. A tenant's user that was also granted anything beyond its own database (another database, a table elsewhere, a role, a server-wide privilege) is someone else's account too: the teardown leaves the user and the database, and stops with an error that lists those grants. Revoke them, then take the teardown up again.
- Password-setting queries run on a separate connection that bypasses your [query listeners](https://github.com/laravel/rust-framework/blob/0.x/docs/database.md#listening-for-queries), and errors never print the password, so credentials stay out of your logs.
- MySQL usernames are limited to 32 characters, and the username matches the full database name (including its prefix).
- Only supported with MySQL, MariaDB, or [PostgreSQL](#a-role-for-each-tenant-on-postgresql) in `database` mode. The application refuses to start if enabled on SQLite or in another isolation mode.
- Enable it before creating tenants, or run `tenants:migrate` afterward to create users for existing tenants.
- Because the package resets passwords and drops users when deleting tenants, it strictly scopes which usernames it will touch: `TENANCY_DATABASE_PREFIX` cannot be empty, every tenant database name must start with that prefix, and it can never match `root` or your application's own database user. Choose a prefix that does not collide with any other MySQL account on the server.

### A role for each tenant on PostgreSQL

A PostgreSQL connection can't read or write another database's tables, but by default every tenant connection signs in as your application's role, which owns every tenant's database. Through raw SQL or SQL injection, a tenant connection can then rename, change, or drop another tenant's database or your central one, create databases, and change your application's role (`ALTER ROLE CURRENT_USER PASSWORD ...`). The same setting gives each tenant a PostgreSQL role of its own:

```ini
TENANCY_DATABASE_USERS=true
```

With this enabled, `tenant.create_database()` creates a role named after the tenant's database and lets it sign in. The role has no powers of its own (no `SUPERUSER`, `CREATEDB`, or `CREATEROLE`). It may connect to the tenant's database, and to create and own objects in it, and the tenant's database is closed to every other role but your application's. Tenant connections, and tenant migrations, sign in as that role, so the tables they make are the role's own. PostgreSQL itself then refuses a tenant connection that tries to change another database, your central database, another role, or the server, however the SQL is written. A role can still change its own password, as every PostgreSQL role can; the package sets it again on the next `tenants:migrate`. `tenant.drop_database()` ends the role's connections and drops it with the database.

Details to keep in mind:

- It needs PostgreSQL 15 or later. Before 15, every role may create objects in the `public` schema of every database, your central one included. A server upgraded from an earlier version keeps that for the databases it had, so `create_database()` also checks your central database and the server's `postgres` database, and refuses until you run `REVOKE CREATE ON SCHEMA public FROM PUBLIC` in them. Other databases on the server that allow `CONNECT` to `PUBLIC` need the same.
- Your application's role needs `CREATEDB` and `CREATEROLE`, and doesn't need to be a superuser. It must own each tenant's database: PostgreSQL only warns when a role that doesn't own a database tries to close it to `PUBLIC`, so `create_database()` checks afterward and refuses a database it couldn't close.
- Each role's password is derived from `APP_KEY` and the tenant's primary key, so nothing needs to be stored, and a later tenant given the same key gets another password. PostgreSQL is sent a SCRAM verifier of the password, never the password itself, on a connection your query listeners don't hear. If you rotate `APP_KEY`, run `tenants:migrate` in the same deployment.
- To turn it on for existing tenants, run `tenants:migrate`. It creates each role, then hands it what your application's role owns in the tenant's database: schemas, tables, views, sequences, functions, and types. The [record of whose the database is](/guide/tenants#whose-database-it-is) stays your application's, and the tenant's role can't read or change it.
- Your application's role is made a member of each tenant's role, so turning the setting off again keeps every tenant working.
- A role that already exists and wasn't made by the package for that tenant (it has powers of its own, was granted another role, or is marked as another tenant's) is refused, and the tenant's database isn't created or dropped. The same naming rules as MySQL users apply: `TENANCY_DATABASE_PREFIX` can't be empty, and no role may be named after your application's own.
- Tenant roles can't use extensions that need a superuser, such as `postgis` on some servers. Create those in your template database, or as your application's role before turning the setting on.
- Like every PostgreSQL role, a tenant's role may connect to databases that allow `CONNECT` to `PUBLIC`, PostgreSQL's default. That includes `postgres` and, unless you change it, your central database. It can read nothing there that isn't granted to `PUBLIC`, but it can list every database and role on the server, tenant database names included. To close your central database, run `REVOKE CONNECT ON DATABASE your_central FROM PUBLIC` once, and grant `CONNECT` to the roles that need it.

## Connections

In all three isolation modes, each tenant gets its own small connection pool, opened lazily on first use and closed when idle. This applies to `rows` and `schema` modes too, because per-tenant pools are how PostgreSQL tracks which tenant a connection belongs to.

Size each process separately. A registered pool may have no physical connections.

| Setting | Default | What it limits |
| --- | --- | --- |
| `TENANCY_MAX_CONNECTIONS` | `3` | Maximum connections per tenant pool |
| `TENANCY_MAX_OPEN_TENANTS` | `20` | Target number of registered pools per process. Zero means unlimited |
| `TENANCY_OPEN_TENANT_WAIT` | `0` | Seconds work waits for a free pool when every open pool is in use. `0` opens one past the limit instead |

`TENANCY_DROP_WAIT` (default: `30` seconds) is how long `drop_database()` waits for work that's still using a tenant's connections before it gives up. See [Tenants](/guide/tenants).

Estimate connections per process as `target × connections per pool + central pool`. With ten central connections, the defaults give 70. Raising the tenant pool size to ten gives 210. Add the budgets of all web, queue and scheduler processes and leave room for administrative connections. The first binding attempts a budget check against the server limit. A burst can exceed the estimate.

At zero wait, if every pool is leased, another tenant can open a pool immediately. Releasing the last lease wakes waiters. The pool stays registered and warm work can keep reusing it. When a new pool needs room, the least recently used idle pools are evicted. Idle database sessions can close independently.

Use `let counts = tenancy::pool_counts().await;` to sample registered pools, how many are leased, and places reserved for openings. The fields are `registered`, `leased` and `reserved`. These counts exclude central, administrative and retired pools. They do not count physical sessions.

### A limit that holds under load

A positive wait applies to ordinary work acquiring a tenant pool. It does not limit query time or the wait for a connection within that pool.

```ini
TENANCY_MAX_OPEN_TENANTS=20
TENANCY_OPEN_TENANT_WAIT=5
```

When every open pool is in use, work for another tenant waits up to `TENANCY_OPEN_TENANT_WAIT` seconds for one to become idle, then the idle pool is closed and the new tenant's pool opens in its place. A request whose wait runs out gets a `503` with a `Retry-After` header of at most 5 seconds and nothing else: which tenant waited, and why, goes to your log (and, with `APP_DEBUG=true`, onto Laravel's debug page). A queued job whose wait runs out fails, and is retried under its own tries and backoff. `try_run` returns the error, and `run` panics with it, so use `try_run` in loops over many tenants. A pool that work is using is never closed to make room.

Work that already runs as a tenant never waits. A tenant's request or job that runs as another tenant (with `run`, or inside `tenancy::central`) could otherwise wait for its own pool to close, so it opens the pool past the limit instead. The limit is exceeded only by that nested work.

The application refuses to start with `TENANCY_OPEN_TENANT_WAIT` set and `TENANCY_MAX_OPEN_TENANTS=0`.

If you run many active tenants at once, you can also put a connection pooler like PgBouncer in session mode in front of PostgreSQL.

### Short-lived passwords

Laravel Rust 0.5 lets a connection sign in with a password that expires, such as an RDS IAM token, through a [`password_provider`](https://github.com/laravel/rust-framework/blob/0.x/docs/database.md#short-lived-passwords) on its config. Give your central connection one, and tenants' connections to the same server, as the same user, use it too: each tenant's pool asks it for a password whenever it opens a connection, and so do `create_database()`, `drop_database()`, and the package's checks.

A tenant that signs in as anyone else never gets it. A tenant with a [server of its own](/guide/tenants#a-database-server-of-the-tenant-s-own) signs in with the credentials in that server's URL, and tenants with users of their own (`TENANCY_DATABASE_USERS`, `TENANCY_SCHEMA_USERS`) sign in with the passwords the package gives them. Your provider is never asked for them, so your central login's password never goes to another server.

### Loops over every tenant

A tenant's pool counts toward the limit whether a request, a job, or a scheduled loop opened it. A loop over every tenant in your web process closes the idle pools your web requests were using, and they reopen, and are checked again, the next time they're needed. Run scheduled loops and queue workers in processes of their own: each process has its own pools and its own limit. Count every process when you compare `(TENANCY_MAX_OPEN_TENANTS * TENANCY_MAX_CONNECTIONS + central pool)` with your server's `max_connections`.

::: danger Never use a pooler in transaction mode with `rows`, `schema`, or PostgreSQL administration
In `rows` and `schema` modes, each connection in a tenant's pool configures its tenant once when it opens: `rows` sets the tenant for row-level security, `schema` sets the search path, and `TENANCY_SCHEMA_ROLES` sets the role. A pooler in transaction mode (PgBouncer's `pool_mode = transaction`, and many hosted "pooled" endpoints) hands that server connection to other clients between transactions, so another tenant's queries can run with this tenant's settings, and this tenant's next transaction can land on another tenant's connection. Connect directly or through a pooler in session mode. Use a direct or session-mode connection for PostgreSQL database and role administration in `database` mode too: a transaction-mode pooler can switch server sessions without the client reconnecting, dropping advisory locks and `SET ROLE` state.
:::

## Testing

The package's own test suite runs every isolation mode on PostgreSQL. When using Laravel's `refresh_database`, each test runs against an isolated copy of your central database, and `rows` and `schema` tenants share that copy.

In `rows` mode, a `refresh_database` test skips the connection's ownership lookup because the central test transaction never commits. The role check still runs. Use a test without `refresh_database` to verify reconnects after a key changes hands.

With `refresh_database`, each tenant connection runs inside its own transaction that rolls back when the test finishes. In a `rows` test, uncommitted writes made by a tenant are visible to that tenant, and invisible to the central context or other connections.

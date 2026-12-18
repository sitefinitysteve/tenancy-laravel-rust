# Tenants

A tenant is a row of your own model that implements `Tenantable`. The package does not care what extra columns you put on it: plans, billing details, feature flags, and settings are completely up to you.

## The tenant key

Every tenant has a short key, such as `acme`. The key is used to:

- name the tenant's database (`tenant_acme`),
- match incoming subdomains,
- tag every log line written during the tenant's work (`tenant="acme"`).

By default, the key comes from the model's `route_key` column (so with `#[model(route_key = "slug")]`, it is the tenant's `slug`). If you do not set `route_key`, the primary key is used instead.

Keys may only contain lowercase letters, digits, `-`, and `_`, and can be at most 48 characters long. Anything else is rejected before it ever reaches a database name. Uppercase letters are disallowed because `Acme` and `acme` collide as subdomains, and on some database servers they collide as database names too. A new tenant also cannot take a [reserved key](/guide/identification#reserved-keys), such as `www` or `admin`.

Keys must be unique. Give the key's column a unique index, as `table.string("slug").unique()` does. Two tenants with the same key would share one connection and one database, so the package [refuses to run either](/guide/isolation) while both exist.

Avoid reusing a deleted tenant's key for a new tenant. If you do, wait until the old tenant's jobs and requests have finished in every process. The package guards sessions, impersonation tokens, queued jobs, workflow runs, `tenancy::queue::as_tenant` steps, and the names its cache, Redis, storage, broadcast, and throttle helpers build, by recording the tenant's primary key alongside its key, so none of them carry over to a later tenant that reused the key. Names you build from the key yourself aren't guarded.

### A primary key is for good

The package tells a tenant apart from every tenant before it by its primary key. Sessions, jobs, tokens, signed URLs, synced records' attachments, settings, provisioning, and the record of whose database is whose all belong to the primary key. Never give a new tenant a primary key an earlier tenant had, even after that tenant is deleted, and never change a tenant's primary key. A tenant given the same primary key and key as a deleted tenant is that tenant, as far as anything can tell, and can be handed what it left behind, its database included.

- Use ULIDs or UUIDs, or an auto-incrementing key that never hands out a value twice. `table.id()` does that on every database Laravel Rust supports.
- On SQLite, an `INTEGER PRIMARY KEY` without `AUTOINCREMENT` gives a new row the highest primary key again once that row is deleted. `tenants:check` warns about it.
- Don't reset the sequence, restore it from an older backup, or empty the table with `TRUNCATE ... RESTART IDENTITY`. MySQL before 8.0 forgets its counter on restart.
- Don't insert tenants with primary keys you pick yourself.

Delete tenants through the model, and rename them with `rename`, never with queries or raw SQL. The model's events take a deleted tenant's attachments, settings and provisioning with it. A tenant created through the model starts with none of the rows a tenant deleted without them left under its primary key.

```rust
tenant.rename("acme-corp").await?;
```

`rename` carries the tenant's attachments and provisioning to its new key. It locks the tenant's row and refuses a value whose key isn't the row's any more, such as one loaded before another rename, or for a tenant removed since whose primary key another tenant was given: load the tenant again. It refuses a key another tenant has, and a key under which a provisioning or attachment is recorded for the tenant's primary key, as one a tenant removed without its model's events left: the new key would hand it over. It moves the tenant's attachments and provisioning, then saves the model as an update, so your `updating` hook runs and `Updated` is dispatched, and a listener that runs inside the transaction finds them under the new key. If the hook gives another key, the tenant gets that one, checked the same way, and until it's checked a listener inside the transaction can't run as the tenant, read its provisioning or change its attachments under that key; if it puts the old key back, or returns an error, nothing is renamed. Either way your value holds the tenant as it was saved, with anything else the hook changed. An `Updated` listener that runs once the transaction commits can still fail: `rename` then returns its error, a `laravel::db::AfterCommitError`, but the tenant is renamed and your value holds it. You can call `rename` anywhere, from a tenant's work too: it always runs in the central database. Inside your own central transaction it joins yours, which then decides: if yours rolls back, so does the rename, though your value keeps the new key, so load the tenant again; and a listener that runs after commit fails when yours commits, which returns its error. An update that changes the route key, such as `update!(tenant { slug: "acme-corp" })`, can't tell which key the row had before it, so when you sync resources or use provisioning, it returns an error and carries nothing: inside a transaction it's rolled back when you return that error. A tenant renamed by a query, or by such an update outside a transaction, keeps nothing: its attachments reach no one, and with [provisioning](/guide/provisioning) it's closed. Give it its old key back, then rename it. If its database is named from its key, the new key names another database: see [Renaming a tenant](/guide/provisioning#renaming-a-tenant). If you implement `Tenantable::tenant_key` to build the key from other columns, `rename` refuses the tenant.

### Validating keys at sign-up

When customers pick their own tenant key at sign-up, validate the input with the `TenantKey` rule and a `unique` rule:

```rust
use laravel::prelude::*;
use tenancy::validation::TenantKey;

use crate::models::Tenant;

#[laravel::input]
#[validate(anyone)]
pub struct SignUp {
    #[validate(bail, required, TenantKey, unique(Tenant::slug))]
    pub slug: String,
}
```

`TenantKey` checks both the key format (lowercase letters, digits, `-`, and `_`, at most 48 characters) and that the key is not [reserved](/guide/identification#reserved-keys). It does not query the database for uniqueness, so pair it with `unique(..)`. When a customer submits a reserved key, the rule responds with `"The :attribute has already been taken."` so your form does not reveal which names are reserved.

To check a key outside a validation struct, call `tenancy::is_reserved`:

```rust
if tenancy::is_reserved(&slug) {
    // Reject the key...
}
```

A row with an invalid or reserved key can still be inserted into the database directly, but `create_database()` refuses reserved keys and requests naming them return `404`.

To compute the key yourself, implement `tenant_key`:

```rust
impl Tenantable for Tenant {
    fn tenant_key(&self) -> String {
        format!("t{}", self.id)
    }
}
```

If you override `tenant_key`, make sure it matches the model's `route_key`, since incoming requests look up tenants by `route_key`.

## The tenant's database

By default, each tenant's database is named `<prefix><key>` (for example, `tenant_acme`). You can change the prefix with `TENANCY_DATABASE_PREFIX`.

To give a tenant a database name of its own, keep it in a column of your tenants table and point `database` at that column:

```rust
use tenancy::{Database, Tenantable};

impl Tenantable for Tenant {
    fn database() -> Database<Self> {
        Database::column(Tenant::database)
    }
}
```

The column can be a `String` or an `Option<String>`. A tenant whose column is `NULL` gets the default `<prefix><key>` name.

Custom database names may only contain lowercase letters, digits, `-`, and `_`, can be at most 63 characters long, and cannot match your central database name.

The name in the column is used exactly as it is stored. The one exception is your tests: in the `testing` environment each test adds a prefix of its own to it, the way it does to the default names, so two tests that store the same name never share a database. See [Tenant databases in tests](/guide/testing#tenant-databases-in-tests).

Because the name lives in a column, the package can check it against your other tenants. A tenant whose database is already another tenant's, by that tenant's column or by its key, is refused before its connection is first used, and before its database is created or dropped. The same name is refused even when the two tenants are on different servers. Add a unique index on the column too, so the mistake is caught when the row is saved.

A tenant's database also can't hold a table with the same name as your central tenants table. That table is how the package recognizes your central database, or a copy of it, behind a tenant's connection. See [How tenants are kept apart](/guide/isolation) for both checks, how often they are repeated (`TENANCY_CHECK_INTERVAL`), and what they don't catch.

By default, tenant databases live on the same server and use the same credentials as your central database. On SQLite, each tenant's database file sits next to your central database file.

### A database server of the tenant's own

A tenant can live on a separate database server or connect with its own credentials. Return that server's URL from `database_server`:

```rust
impl Tenantable for Tenant {
    fn database_server(&self) -> Option<String> {
        self.database_server.clone()   // postgres://acme:secret@db2.internal:5432
    }
}
```

The database name on that server still comes from the tenant's key or `database()`. This option applies to database-per-tenant mode.

### Creating and dropping

Bring the tenant operations (`create_database`, `migrate`, `drop_database`, `run`, `url`, `current`, `pull_pending`) into scope with `use tenancy::prelude::*;`:

```rust
use tenancy::prelude::*;

acme.create_database().await?;   // creates the database and runs tenant migrations
acme.migrate().await?;           // runs any pending tenant migrations
acme.drop_database().await?;     // drops the database and all of its data
```

`drop_database()` closes the tenant's connection pool first, so no new work starts on it, then waits for work that's still using the tenant's database, such as an open transaction or a streamed export, before it deletes anything. It waits up to `TENANCY_DROP_WAIT` seconds (default: `30`). If the work isn't done by then, nothing is dropped and `drop_database()` returns an error, so you can try again. That way a late write from a deleted tenant can't land in a database, schema, or set of rows that a new tenant later gets under the same key.

No new work starts as the tenant while the drop is under way. With `rows` or `schema` isolation, the drop waits for every piece of the tenant's work to end, so it's refused from the tenant's own work, which would wait for itself: call it from central work instead.

::: warning
Work in other processes isn't seen. Laravel Rust's pool (0.3 and 0.4) can still hand it a connection that a query was taking just as the pool closed. Stop a tenant's work before you delete it, and don't reuse its key straight away. See [Isolation](/guide/isolation).
:::

`create_database()` is idempotent. If the tenant's database already exists, it leaves existing data alone and only runs migrations that have not run yet, so you can safely retry it after a failure. It returns an error if the tenant's key is [reserved](/guide/identification#reserved-keys).

To build a new tenant's database and first records in the background, with the tenant closed until they're done, use [provisioning](/guide/provisioning) instead of calling `create_database()` at sign-up.

### Whose database it is

Each tenant's database (or schema) records which tenant it belongs to, by the tenant's primary key, in a small table called `tenancy_identity`. `create_database()` writes it into a database it has just made, or one that's still empty. A tenant runs on its database, is migrated, and has its database dropped only when that record names it.

This is what keeps a database left behind from reaching a new tenant. If you delete a tenant's row without calling `drop_database()`, its database stays under the same name. A new tenant given the same key would find it, but the record names the old tenant's primary key, so `create_database()`, `run`, `tenants:migrate`, and `drop_database()` all refuse it with an error. Drop the old database by hand, or give the new tenant another database.

A database that holds tables but no record, such as one made before version 0.17 or by something other than the package, is refused too. If you know it's the tenant's own, record it with [`tenants:adopt`](/guide/commands#tenants-adopt). The package always reads and writes the record as your application's role. With [`TENANCY_DATABASE_USERS`](/guide/isolation-modes#a-role-for-each-tenant-on-postgresql) on PostgreSQL, a tenant's role can't read or change it. With [schema roles](/guide/isolation-modes#what-a-schema-doesnt-stop), the tenant's role owns its schema, and a schema's owner may drop any table in it, the record included. That only locks the tenant out of its own schema: it gives no way into anyone else's. Don't name a table of your own `tenancy_identity`.

Inserting a tenant row does not automatically create its database. Database creation can fail midway, so you choose when to run it, whether directly during sign-up or in a background job.

Deleting a tenant row does not drop its database either, and neither does `migrate:fresh` (which wipes your central database and leaves tenant databases behind). Run [`tenants:drop`](/guide/commands#tenants-drop) before `migrate:fresh`.

### Connections

Each tenant gets its own connection pool, opened lazily the first time it is needed. A pool holds at most `TENANCY_MAX_CONNECTIONS` connections (default: `3`), and idle connections close after the same idle timeout as your central connection, so inactive tenants hold zero connections.

Up to `TENANCY_MAX_OPEN_TENANTS` tenants (default: `20`) keep an open pool at once. When another tenant becomes active, the least recently used idle pool is closed and reopened the next time that tenant is needed. Pools with an active request, job, or spawned task are never evicted, so by default the count can temporarily exceed the limit under heavy load. Set `TENANCY_OPEN_TENANT_WAIT` to make the limit hold under load too: see [Connections](/guide/isolation-modes#connections). Set `TENANCY_MAX_OPEN_TENANTS=0` to disable the limit.

## The current tenant

Inside a tenant request, job, or `run` block, `Tenant::current()` returns the active tenant:

```rust
use tenancy::prelude::*;

let tenant = Tenant::current().await?;   // Option<Tenant>
```

The tenant row is loaded from your central database at most once per request or job, no matter how many times you call `Tenant::current()`. In the central context, it returns `None`.

If you only need the tenant key, call `tenancy::key()`, which returns it immediately without querying the database.

In HTTP handlers, you can extract the tenant directly with `Current<Tenant>` (available from `tenancy::prelude::*` or `tenancy::http::Current`). Requests with no tenant automatically return `404` ([`TenantNotFound`](/guide/identification#custom-error-pages)), so you do not need `RequireTenant` on routes that use it:

```rust
use tenancy::prelude::*;

pub async fn show(tenant: Current<Tenant>) -> laravel::Result<Json<Settings>> {
    tracing::info!(tenant = %tenant.slug, "Showing settings");

    // ...
}
```

On a route shared by both central and tenant domains, take `Option<Current<Tenant>>`: it is `None` in the central context and `Some(tenant)` on a tenant's domain. `Current<T>` dereferences to `T`, implements `AsRef<T>`, provides `into_inner()` to unwrap the model, and serializes transparently as `T` so you can pass it straight into view or Inertia props.

### Loading relations with the tenant

If most of your code reaches for the same relations of the tenant, such as its plan or its domains, have them loaded with it. Name them on `TenancyServiceProvider` with `find_with`, the way you'd pass them to `with` on a query:

```rust
TenancyServiceProvider::<Tenant>::new()
    .migrations(tenant_migrations())
    .find_with((Tenant::plan, Tenant::domains));
```

`Tenant::current()` and `Current<Tenant>` then hand you the tenant with those relations already loaded:

```rust
pub async fn billing(tenant: Current<Tenant>) -> laravel::Result<String> {
    Ok(format!("{} is on the {} plan", tenant.name, tenant.plan.name))
}
```

The relations are read from your central database, next to the tenant, once per request or job. Pass a relation method or a tuple of them. Nested or constrained loads, such as `Tenant::domains.with(..)` or `Tenant::domains.query(..)`, aren't accepted here: load those yourself with `tenancy::central(tenant.load(..))`.

## Maintenance mode

Maintenance mode is an opt-in capability. Store that state on your tenant model, implement `MaintenanceMode`, and enable it on `TenancyServiceProvider`:

```rust
use laravel::model::update;
use laravel::time::Timestamp;
use tenancy::MaintenanceMode;

impl MaintenanceMode for Tenant {
    fn is_down_for_maintenance(&self) -> bool {
        self.down_since.is_some()
    }

    async fn put_down_for_maintenance(&mut self) -> laravel::Result<()> {
        update!(self { down_since: Some(Timestamp::now()) }).await
    }

    async fn bring_up_from_maintenance(&mut self) -> laravel::Result<()> {
        update!(self { down_since: None }).await
    }
}
```

```rust
// src/app.rs
TenancyServiceProvider::<Tenant>::new()
    .migrations(tenant_migrations())
    .maintenance_mode()
```

While a tenant is in maintenance mode, all HTTP requests to it return `503` ([`TenantDownForMaintenance`](/guide/identification#custom-error-pages), which is not reported to your error log). Its queued jobs and console commands still run, so you can migrate or repair it while it is offline. Clear the column to bring it back up, or toggle it from the CLI:

```shell
laravel tenants:down --tenant acme
laravel tenants:up --tenant acme
```

Omitting `--tenant` applies the command to every tenant. Without `.maintenance_mode()` on `TenancyServiceProvider`, `tenants:down` and `tenants:up` return an error telling you to add it. If you use [`TENANCY_LOOKUP_CACHE`](/guide/identification#remembering-the-tenant), cached servers will pick up the maintenance change once the cache entry expires.

## Pending tenants

Creating and migrating a new tenant database can take a moment, which slows down sign-up forms. Instead, you can pre-provision a pool of ready-to-use tenants ahead of time and hand one out whenever a customer signs up.

Pending tenants are opt-in. Implement `HasPending` on your tenant model and enable it on `TenancyServiceProvider`:

```rust
use laravel::model::create;
use laravel::time::Timestamp;
use tenancy::HasPending;

impl HasPending for Tenant {
    fn is_pending(&self) -> bool {
        self.pending_since.is_some()
    }

    async fn create_pending() -> laravel::Result<Self> {
        create!(Tenant {
            slug: laravel::str::random(12).to_lowercase(),
            name: "",
            pending_since: Some(Timestamp::now()),
        })
        .await
    }

    async fn claim_pending(&mut self) -> laravel::Result<bool> {
        let claimed = Tenant::query()
            .filter(Tenant::id.eq(self.id))
            .filter(Tenant::pending_since.is_not_null())
            .update()
            .pending_since(None)
            .await?;
        self.pending_since = None;

        Ok(claimed == 1)
    }

    // Optional: with many tenants, query only pending rows instead of loading every tenant.
    // Read from the writer, so a tenant made a moment ago isn't missed while a replica catches up.
    async fn only_pending() -> laravel::Result<Vec<Self>> {
        Tenant::query()
            .filter(Tenant::pending_since.is_not_null())
            .use_write_connection()
            .get()
            .await
    }
}
```

```rust
// src/app.rs
TenancyServiceProvider::<Tenant>::new()
    .migrations(tenant_migrations())
    .pending_tenants()
```

Pending tenants return `404` to HTTP requests, just as if they did not exist. `tenants:migrate` still runs on them so their databases stay up to date while waiting.

Implement `claim_pending` with a single conditional update that only clears the pending column if the row is still pending, and returns whether it updated a row. That ensures two concurrent sign-ups never claim the same tenant.

During sign-up, claim a ready tenant with `Tenant::pull_pending()` (brought into scope by `use tenancy::prelude::*;`), falling back to creating one on the spot if the pool is empty:

```rust
use tenancy::prelude::*;

let tenant = match Tenant::pull_pending().await? {
    Some(tenant) => tenant,
    None => {
        let tenant = create!(Tenant { /* .. */ }).await?;
        tenant.create_database().await?;
        tenant
    }
};
```

`pull_pending()` claims the first pending tenant whose migrations have finished and that nobody else has claimed, preventing sign-ups from receiving half-built databases. Keep the claimed tenant's key unchanged, since its database is already named after it. To give it the customer's key instead, keep each tenant's database name in a [column](#the-tenants-database), set when the pending tenant is created: the name then stays the same when the key changes.

`pull_pending()` and the `tenants:pending-*` commands find pending tenants with `only_pending()`. By default it reads every tenant from your central database's writer and filters them with `is_pending()`. Any non-pending tenant returned by a custom `only_pending()` is skipped, so it is never handed out or deleted. Without `.pending_tenants()` on `TenancyServiceProvider`, `Tenant::pull_pending()`, `tenants:pending-create`, and `tenants:pending-clear` return an error telling you to add it.

Keep the pool stocked with the CLI commands:

```shell
laravel tenants:pending-create --count 10
laravel tenants:pending-clear
```

`tenants:pending-create` creates pending tenants and builds their databases until at least `--count` exist (default: `5`). Run it on a schedule to keep the pool topped up. If database creation fails for a tenant, the command deletes that tenant row automatically. Make sure `create_pending()` always returns a row where `is_pending()` is `true`; otherwise the command stops immediately so an unclaimed tenant cannot start serving requests.

`tenants:pending-clear` claims each pending tenant, deletes its row, and drops its database. Any tenant claimed by a sign-up in the meantime is left untouched.

## Closing tenants

A customer who cancels usually gets a grace period before their data goes. Give your tenants table a nullable timestamp column, and name it on the provider:

```rust
// a central migration
table.timestamp("closes_at").nullable();
```

```rust
// src/app.rs
TenancyServiceProvider::<Tenant>::new()
    .migrations(tenant_migrations())
    .closing_tenants(Tenant::closes_at)
```

Then close a tenant, and reopen it if the customer comes back:

```rust
use laravel::time::ToSpan;
use tenancy::prelude::*;

let closes_at = tenant.close_in(30.days()).await?;

if tenant.reopen().await? {
    // It was closing, and now it isn't.
}
```

A closing tenant keeps working until its time comes. Then `tenants:prune`, which the provider schedules hourly, deletes its row and drops its database, as `tenants:pending-clear` does. Make sure your [scheduler](https://laravel.com/rust/docs/scheduling) runs. Deleting the row goes through your model, so its `deleting` hook runs, its synced copies and settings go with it, and `DatabaseDropped` is dispatched.

Closing tenants isn't offered with [shared tables](/guide/isolation-modes#shared-tables) yet: the application refuses to boot with `.closing_tenants` and `TENANCY_ISOLATION=rows`.

Closing an already closing tenant moves its time. `close_in` refuses a span in the past. `reopen` returns `false` when the tenant wasn't closing, or when `tenants:prune` got to it first: a reopen that comes while the tenant is being pruned waits for the prune, and finds no tenant. A tenant reopened after the prune read its list is kept.

From the console:

```shell
laravel tenants:close --tenant acme --in 30d
laravel tenants:reopen --tenant acme
laravel tenants:prune --dry-run
```

## Settings

A tenant often has a handful of settings, such as a plan, a brand colour or a feature switch, that don't each deserve a column. Keep them in a central table made by a migration that holds only the package's `table!`, and turn them on:

```rust
// database/migrations/2026_12_14_000000_create_tenant_settings_table.rs
tenancy::settings::table!();
```

```rust
// src/app.rs
TenancyServiceProvider::<Tenant>::new()
    .migrations(tenant_migrations())
    .settings()
```

Read and write them through the tenant, from anywhere:

```rust
use tenancy::prelude::*;

acme.settings().put("plan", "pro").await?;
let plan: Option<String> = acme.settings().get("plan").await?;
acme.settings().forget("plan").await?;
```

Or, in work that runs as a tenant, such as a request or a job, through `tenancy::settings()`:

```rust
let seats = tenancy::settings().get::<u32>("seats").await?.unwrap_or(5);
```

A value is anything `serde` can write as JSON. Settings are written to the central database straight away, outside any transaction you have open on the tenant's database. `tenancy::settings()` in the central context is an error, since central work belongs to no tenant.

A setting belongs to the tenant's primary key, not its key, so a later tenant given a deleted tenant's key never reads its settings, and a deleted tenant's settings are deleted with it. A setting you query on, or read on every request, is better as a column of your tenant model.

## Events

The package dispatches an event as a tenant's database is built, migrated and dropped, and as a tenant goes down for maintenance and comes back up. Each event carries your tenant model:

| Event | When |
| --- | --- |
| `DatabaseCreated<T>` | A new database is created and migrated. Not dispatched when `create_database` finds the database already there. |
| `DatabaseMigrated<T>` | At least one tenant migration ran. Has `migrations`, how many. |
| `DatabaseDropped<T>` | A tenant's database was dropped. |
| `MaintenanceModeEnabled<T>` | `tenants:down` put the tenant down. |
| `MaintenanceModeDisabled<T>` | `tenants:up` brought it back up. |

```rust
use laravel::event::{Event, listener};
use tenancy::events::DatabaseCreated;
use tenancy::prelude::*;

#[listener]
pub async fn seed_new_tenant(event: Event<DatabaseCreated<Tenant>>) -> laravel::Result<()> {
    event.tenant.run(async { Category::seed_defaults().await }).await
}
```

Listeners run in the central context, after the work is done and before the method or command that did it returns. A listener's error is that method's or command's error. The tenant is read from the central database by its primary key, so a listener never acts for a later tenant given the same key. With shared tables (`TENANCY_ISOLATION=rows`) there's no database of a tenant's own, so the database events aren't dispatched.

`DatabaseCreated` comes from the call that created the database, once that call has migrated it. Two things to plan for:

- If that first build fails, say a migration errors, the call returns the error and the event isn't dispatched later, when a retry finds the database already there. Seed by hand after fixing it, or drop the database and build it again.
- Two `create_database` calls at once for the same new tenant, such as a retried job and a sign-up, can each dispatch it. Write listeners that do no harm when they run twice, like a seeder that skips what's there.

The maintenance events come from `tenants:down` and `tenants:up`. Changing your tenant model's maintenance column yourself dispatches nothing. Each event carries the tenant as the command saved it, read again from your central database's writer: relations your maintenance method loaded, and fields it changed without saving, aren't on it, so a listener loads the relations it reads.

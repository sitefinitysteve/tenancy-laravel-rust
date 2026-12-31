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
- On SQLite, an `INTEGER PRIMARY KEY` without `AUTOINCREMENT` gives a new row the highest primary key again once that row is deleted. `tenants:check` warns about it. Even with `AUTOINCREMENT`, a row inserted in a transaction that rolls back gives its primary key to the next row, so on SQLite the package refuses to create a tenant's database inside a central transaction.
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

### Choosing a language

After identification, set the caller's language (or fall back to the tenant's default) once in your request middleware:

```rust
laravel::lang::set_locale("fr");
let title = laravel::lang::get!("Projects");
```

Put translations in `lang/<locale>.json` (for example, `lang/fr.json`). Translating `"The :attribute has already been taken."` (such as `{"The :attribute has already been taken.": "Ce nom est déjà pris."}`) localizes `TenantKey` rejections for reserved keys as well as uniqueness failures. The package's signed-link refusal messages (`"this link was signed for a tenant"` and `"this link was signed for another tenant"`) read from your translations too.

Entering another tenant or calling `tenancy::central(..)` from a tenant copies the caller's language. Changes in that new context stay there. Re-entering the current tenant or calling `central` while already central can reuse the caller's context, so language changes can persist after the block returns. Tasks sharing a context share its language. Queued jobs carry the dispatching locale to the worker. A locale never identifies a tenant.

## The tenant's database

On PostgreSQL, [choose a schema or a database at signup](/guide/isolation-modes#mixing-schemas-and-databases) with `Tenantable::isolation_column()`. The optional `database()` column names the target in either case. Changing your plan or the application's default leaves the tenant's stored choice alone.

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

Because the name lives in a column, the package can check it against your other tenants. A tenant whose database is already another tenant's, by that tenant's column or by its key, is refused before its connection is first used, and before its database is created or dropped. The same name is refused even when the two tenants are on different servers. Add a unique index on the column too, so the mistake is caught when the row is saved, and the check finds the name without reading every tenant. Inside your central transaction the check sees what that transaction changed. It takes no locks, so inside a transaction at repeatable read, MySQL's default, it can miss a tenant given the name since the transaction began: the database's own record of whose it is still keeps that tenant out. With shared tables (`rows` isolation) there's no such record, and the unique index on the key column is what keeps two tenants apart.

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

Call `drop_database()` from central work (a central route, a central job, or a console command). In every isolation mode it waits for all work bound to the tenant in this process, including work between queries or waiting for a retry. Calling it from the tenant's own work would wait for itself and fails immediately.

::: warning Drain other processes before reuse
`drop_database()` can wait only for work in its own process. Before deleting a tenant or reusing its key or database name, stop new work, drain in-flight requests and jobs on every server and worker, and wait for `TENANCY_LOOKUP_CACHE` to expire. See [How tenants are kept apart](/guide/isolation).
:::

`create_database()` is idempotent. If the tenant's database already exists, it leaves existing data alone and only runs migrations that have not run yet, so you can safely retry it after a failure. It returns an error if the tenant's key is [reserved](/guide/identification#reserved-keys).

To build a new tenant's database and first records in the background, with the tenant closed until they're done, use [provisioning](/guide/provisioning) instead of calling `create_database()` at sign-up.

### Whose database it is

Each tenant's database (or schema) records which tenant it belongs to, by the tenant's primary key, in a small table called `tenancy_identity`. `create_database()` writes it into a database it has just made, or one that's still empty. A tenant runs on its database, is migrated, and has its database dropped only when that record names it.

This is what keeps a database left behind from reaching a new tenant. If you delete a tenant's row without calling `drop_database()`, its database stays under the same name. A new tenant given the same key would find it, but the record names the old tenant's primary key, so `create_database()`, `run`, `tenants:migrate`, and `drop_database()` all refuse it with an error. Drop the old database by hand, or give the new tenant another database.

A database that holds tables but no record, such as one made before version 0.17 or by something other than the package, is refused too. If you know it's the tenant's own, record it with [`tenants:adopt`](/guide/commands#tenants-adopt). The package always reads and writes the record as your application's role. With [`TENANCY_DATABASE_USERS`](/guide/isolation-modes#a-role-for-each-tenant-on-postgresql) on PostgreSQL, a tenant's role can't read or change it. With [schema roles](/guide/isolation-modes#what-a-schema-doesn-t-stop), the tenant's role owns its schema, and a schema's owner may drop any table in it, the record included. That only locks the tenant out of its own schema: it gives no way into anyone else's. Don't name a table of your own `tenancy_identity`.

Inserting a tenant row does not automatically create its database. Database creation can fail midway, so you choose when to run it, whether directly during sign-up or in a background job.

Deleting a tenant row does not drop its database either, and neither does `migrate:fresh` (which wipes your central database and leaves tenant databases behind). Run [`tenants:drop`](/guide/commands#tenants-drop) before `migrate:fresh`.

### Connections

Each tenant gets its own connection pool, opened lazily the first time it is needed. A pool holds at most `TENANCY_MAX_CONNECTIONS` connections (default: `3`), and idle connections close after the same idle timeout as your central connection, so inactive tenants hold zero connections.

Each process targets `TENANCY_MAX_OPEN_TENANTS` registered pools (default 20, zero for unlimited). Busy pools stay open. By default a burst can exceed the target and the extra pools stay registered until another opening needs room. Set a positive `TENANCY_OPEN_TENANT_WAIT` to make ordinary work wait. Nested work can still exceed the target. See [Connections](/guide/isolation-modes#connections) for sizing and `tenancy::pool_counts()`.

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

`tenants:down` and `tenants:up` call your two methods inside a central transaction, with the tenant's row locked until the change commits. Write through the model or a query on its connection, as above, so the write joins that transaction. A write through another connection to the central database would wait for the lock the command holds, and the command would wait for it.

While a tenant is in maintenance mode, all HTTP requests to it return `503` ([`TenantDownForMaintenance`](/guide/identification#custom-error-pages), which is not reported to your error log). Its queued jobs and console commands still run, so you can migrate or repair it while it is offline. A job that should wait until it's back up instead takes [`TenantAware.wait_for_maintenance()`](/guide/queues#waiting-out-maintenance). Clear the column to bring it back up, or toggle it from the CLI:

```shell
laravel tenants:down --tenant acme
laravel tenants:up --tenant acme
```

### Saying when to retry

If you know when the tenant will be back, return the time from `maintenance_ends_at`. Here every maintenance is expected to take half an hour:

```rust
use laravel::prelude::*;

impl MaintenanceMode for Tenant {
    // ...

    fn maintenance_ends_at(&self) -> Option<Timestamp> {
        self.down_since.map(|since| since + 30.minutes())
    }
}
```

To choose the time for each maintenance, keep it in a nullable timestamp column of its own and return that.

The tenant's `503` responses then have a `Retry-After` header with the seconds left. Clients and search engines use it to decide when to try again. It's also on the response when you [render the error yourself](/guide/identification#custom-error-pages).

The header is only a hint. The tenant stays down until you bring it back up, and once the time has passed the header is left out. It's only on responses to requests that named this tenant. Other tenants, your central application, and pending or missing tenants never send it. A tenant's `503` that reaches other work, such as a central page building the tenant's link, doesn't carry it either. When `TENANCY_LOOKUP_CACHE` is on, a changed time can take that long to reach every process, as going down does.

Omitting `--tenant` applies the command to every tenant. Without `.maintenance_mode()` on `TenancyServiceProvider`, `tenants:down` and `tenants:up` return an error telling you to add it. If you use [`TENANCY_LOOKUP_CACHE`](/guide/identification#remembering-the-tenant), cached servers will pick up the maintenance change once the cache entry expires.

## Pending tenants

Creating and migrating a new tenant database can take a moment, which slows down sign-up forms. Instead, you can pre-provision a pool of ready-to-use tenants ahead of time and hand one out whenever a customer signs up.

Pending tenants are opt-in. Implement `HasPending` on your tenant model, enable it on `TenancyServiceProvider`, and add the [lifecycle tables](#the-lifecycle-tables):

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

Implement `claim_pending` with a single conditional update that only clears the pending column if the row is still pending, and returns whether it updated a row. That ensures two concurrent sign-ups never claim the same tenant. Make it on the model's own connection, with nothing else: `pull_pending()` and `tenants:pending-clear` call it inside a central transaction with the tenant's row locked, so an update through another connection would wait for that lock for good.

If you [mix schemas and databases](/guide/isolation-modes#mixing-schemas-and-databases), build the pool in the mode set by `TENANCY_ISOLATION`. A signup skips a pending tenant if its mode differs or its server setting is invalid for that mode. Use `tenants:check` to find those configuration errors.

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

`pull_pending()` claims the first pending tenant whose migrations have finished and that nobody else has claimed, preventing sign-ups from receiving half-built databases. It locks the tenant's row to claim it, and passes over one whose key, database or server changed after it was listed, and one this application is handing out already in a transaction that hasn't ended. It also passes over a tenant whose row another transaction holds a lock on, rather than waiting for it, which needs MySQL 8.0 or later, or MariaDB 10.6 or later, as Laravel's database queue does. So `None` means no tenant is free right now, not always that the pool is empty: create one on the spot, as below. Called from another tenant's work while a central transaction is open, the claim needs a second central connection, so don't set `DB_MAX_CONNECTIONS` to 1 if you sign up that way. Hand tenants out with `pull_pending()`, not by calling `claim_pending()` yourself: from the moment `pull_pending()` claims a tenant, no event kept about its database runs as it, even before your transaction commits.

Called in central work inside a central transaction, the claim commits or rolls back with it. Called from another tenant's work, such as inside `acme.run(..)`, with another connection selected by `db::using_connection`, or in strict mode outside `tenancy::central(..)`, `pull_pending()` runs in a central context of its own, outside your transaction, so its claim commits on its own and stays claimed if your transaction rolls back. What's written to the tenant's database never follows your central transaction: a tenant's database isn't part of your central transaction. If the sign-up rolls back, the tenant goes back to the pool with whatever was written to it, and the next customer is given it. So write the customer's own data only once your outermost central transaction has committed: after it returns, or from a callback registered with `tx.after_commit(..)` on the handle of the transaction, or savepoint, that called `pull_pending()`. That callback waits for the outermost commit, and goes if that savepoint rolls back, even when the transaction around it commits. One registered on an outer transaction's handle would still run. Don't use `laravel::db::after_commit` for it, or dispatch a job, from inside a transaction on another connection: Laravel ties those to the innermost transaction on any connection, so they run when that one commits, even if your central transaction then rolls back.

```rust
laravel::db::transaction(async |tx| {
    let tenant = Tenant::pull_pending().await?.expect("a pending tenant");
    // .. record the sign-up centrally ..
    tx.after_commit(move || async move {
        tenant.run(async { create!(Project { name: "Welcome" }).await.map(drop) }).await
    })
    .await
})
.await?;
```

Finish the pool's own setup, such as seeding, while the tenant is still pending, before any sign-up can claim it. Keep the claimed tenant's key unchanged, since its database is already named after it. To give it the customer's key instead, keep each tenant's database name in a [column](#the-tenant-s-database), set when the pending tenant is created: the name then stays the same when the key changes.

`pull_pending()` and the `tenants:pending-*` commands find pending tenants with `only_pending()`. By default it reads every tenant from your central database's writer and filters them with `is_pending()`. Any non-pending tenant returned by a custom `only_pending()` is skipped, so it is never handed out or deleted. Without `.pending_tenants()` on `TenancyServiceProvider`, `Tenant::pull_pending()`, `tenants:pending-create`, and `tenants:pending-clear` return an error telling you to add it.

Keep the pool stocked with the CLI commands:

```shell
laravel tenants:pending-create --count 10
laravel tenants:pending-clear
```

`tenants:pending-create` creates pending tenants and builds their databases until at least `--count` exist (default: `5`). Run it on a schedule to keep the pool topped up. If database creation fails for a tenant, the command deletes that tenant row automatically. Make sure `create_pending()` always returns a row where `is_pending()` is `true`; otherwise the command stops immediately so an unclaimed tenant cannot start serving requests.

`tenants:pending-clear` claims each pending tenant and deletes its row in one locked transaction, then drops its database. Any tenant claimed by a sign-up in the meantime is left untouched, and so is any tenant renamed or given a listed key while the command runs.

## Closing tenants

A customer who cancels usually gets a grace period before their data goes. Give your tenants table a nullable timestamp column, name it on the provider, and add the [lifecycle tables](#the-lifecycle-tables):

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

A closing tenant keeps working until its time comes. Then `tenants:prune`, which the provider schedules hourly, tears it down: it closes the tenant to new work, waits for the work under way to finish, drops its database, and then deletes its row through your model, so its `deleting` hook runs and its synced copies and settings go with it. Make sure your [scheduler](https://laravel.com/rust/docs/scheduling) runs. `DatabaseDropped` is dispatched once the database is gone, and [`TenantDeprovisioned`](#tenantdeprovisioned) once the teardown is done.

Closing tenants isn't offered with [shared tables](/guide/isolation-modes#shared-tables) yet: the application refuses to boot with `.closing_tenants` or `.deprovisioning` and `TENANCY_ISOLATION=rows`.

Closing an already closing tenant moves its time. `close_in` refuses a span in the past. `reopen` returns `false` when the tenant wasn't closing, or when its teardown has begun: once `tenants:prune` claims a tenant, it's closed for good, and `close_in` returns an error. A tenant reopened before the prune claims it is kept. A [pending tenant](#pending-tenants) doesn't close: `close_in` refuses one, and a value loaded while it was pending, since a sign-up may have been handed it meanwhile. A closing time a pending tenant had is cleared when a sign-up is handed it, so the new customer never inherits it. `tenants:pending-clear` removes pending tenants you don't need.

From the console:

```shell
laravel tenants:close --tenant acme --in 30d
laravel tenants:reopen --tenant acme
laravel tenants:prune --dry-run
```

### Tearing a tenant down now

To retire a tenant at once and keep its row, for billing or audit, turn on `.deprovisioning()` and call `deprovision`. `.closing_tenants` turns it on too.

```rust
// src/app.rs
TenancyServiceProvider::<Tenant>::new()
    .migrations(tenant_migrations())
    .deprovisioning()
```

```rust
use tenancy::prelude::*;

let teardown = tenant.deprovision().await?;

if !teardown.is_complete() {
    // Another process, such as `tenants:prune`, is tearing it down right now.
}
```

`deprovision` finishes the teardown before it returns, unless a step fails, which returns the error, or another process is working on it at that moment. Then it returns the teardown as it is, and that process finishes it.

It drops the tenant's database or schema, and its database user or role when it has one of its own. The row stays, and the tenant is closed for good: a request to it gets a `404`, even when it's down for maintenance, `run` and jobs refuse it, and nothing builds, migrates, provisions, renames or adopts it again. A command run for every tenant, such as `tenants:migrate`, leaves it out. A closing date it had is cleared, so `tenants:prune` never deletes it later. Calling `deprovision` again returns the same teardown. To serve the customer again, give them a new tenant.

`deprovision` runs centrally: call it from a central request, a central job, or a command. It returns an error in a tenant's work, including `tenancy::central` inside it and a job a tenant dispatched, which carries its tenant, and inside a central transaction, since nothing it drops can be rolled back. It also refuses a [pending tenant](#pending-tenants), a value loaded while the tenant was pending, even once a sign-up has been handed it, a tenant still being [provisioned](/guide/provisioning), and a value loaded before the tenant was renamed or moved: load it again. A pending tenant past a closing date isn't torn down either: `tenants:prune` reports it, and `tenants:pending-clear` removes it.

A teardown drops the database and the accounts only. Files under the tenant's [storage](/guide/files-and-urls) path, its cache entries and its queued jobs stay. No tenant can reach them, since a primary key is never used again, but they take up space: clean them up from a [`TenantDeprovisioned`](#tenantdeprovisioned) listener.

### When a teardown stops partway

A teardown is recorded before anything is dropped, and moves on one step at a time. A process that stops partway, or a step that fails, never leaves the tenant open: it stays closed, and the teardown is taken up again where it stopped, by `tenants:prune` every hour, or at once by `retry`:

```rust
use tenancy::lifecycle::Status;

if let Some(teardown) = tenant.deprovisioning().await? {
    if teardown.status() == Status::Failed {
        teardown.retry().await?;
    }
}
```

`retry` returns `true` when it took the teardown up and finished it, and `false` when it's complete already or another process is working on it.

The usual reason a teardown stops is work as the tenant that's still running when `TENANCY_DROP_WAIT` (30 seconds by default) runs out, such as a long export. The teardown waits for it, gives up without dropping anything, and is taken up again later. A teardown checks the database is the tenant's own, by the mark the package left in it, before it drops it, and drops a PostgreSQL role only when it's marked as this tenant's. A role that owns anything the teardown didn't make, such as a table you gave it in another schema, is left too, with an error that says so: reassign or drop what it owns, then retry. Anything that isn't the tenant's stops the teardown with an error and is left for you. A step that already happened isn't repeated when the teardown is taken up again: once a teardown has recorded that it dropped the database, or found it gone, a database made or restored under its name later stops the teardown with an error and is left for you. The one gap is a worker killed in the instant between dropping the database and recording it: if a backup is restored before the teardown is taken up again, the teardown can't tell it from the database it dropped, and drops it too. Don't restore a tenant's database while its teardown is unfinished.

Work begun as the tenant before it was [renamed](/guide/provisioning#renaming-a-tenant) holds the teardown up too, as work begun under its new key does.

`tenants:check` reports a failed teardown as `deprovision-failed`, one nothing has moved on for a while as `deprovision-stalled`, and a finished teardown whose database or schema is back, as after restoring a backup, as `deprovision-leftover`, whether the tenant's row was kept or deleted. It finds such a database by its name alone, so it changes nothing: find out what made it, such as a restored backup, before you drop it by hand.

Deleting a tenant's row yourself starts no teardown, and drops nothing. Nor does a claimed teardown stop if you change the closing column yourself: `reopen` and `close_in` refuse a tenant whose teardown has begun, and so should you.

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

On MySQL and MariaDB, a tenant whose text primary key ends in a space has no settings, and can't be [provisioned](/guide/provisioning): reading or writing them is an error. The package's central tables compare keys with `utf8mb4_bin`, which ignores trailing spaces, so they can't tell `abc ` from `abc`. Settings that such a tenant saved with an earlier release stay its own: `abc` neither reads nor overwrites them, and they're deleted with `abc ` when its row is.

### Mail identity

Enable [settings](#settings). Store both addresses together under the tenant's primary key.

```rust
use laravel::mail::Address;
use tenancy::mail::Identity;

tenant.settings().put("mail.identity", Identity {
    from: Address::new("billing@acme.example").with_name("Acme"),
    reply_to: Some(Address::new("accounts@acme.example")),
}).await?;
```

Inside the tenant's request or [tenant-required job](/guide/queues), start a Laravel message. Here `approved` is an application-owned map of verified identities keyed by tenant ID. Keep that allowlist independent of editable settings.

```rust
let message = tenancy::mail::message(|id, identity| {
    approved.get(id) == Some(identity)
}).await?.to(customer).subject("Invoice").text(body);

laravel::mail::send(message).await?;
```

The helper reads the central writer and checks the current tenant before applying your approval rule. Missing settings, a missing tenant, a closed tenant or denied approval fail the call. Verify both addresses and their display names. Laravel validates the message when it renders it. Your mail provider must authorize the sender.

Build the message in the sending job so it uses the settings at execution. The returned message is an ordinary snapshot. Don't reuse it in another tenant's work. No process-wide mail settings change.

## Events

For command, migration rollout and disk scan notifications, see [events and logging](/guide/observability). Those hooks are best effort and cannot enter tenant scope.

The package dispatches an event as a tenant's database is built, migrated and dropped, and as a tenant goes down for maintenance and comes back up. Each event names the tenant by its key and primary key:

| Event | When |
| --- | --- |
| `DatabaseCreated` | The tenant's database was created, or an empty one already there was claimed for it, and migrated. Not dispatched when `create_database` finds a database that's already the tenant's. |
| `DatabaseMigrated` | At least one tenant migration ran. `migrations()` says how many. |
| `DatabaseDropped` | A tenant's database was dropped. Not dispatched when there was no database to drop. |
| `MaintenanceModeEnabled` | `tenants:down` put the tenant down. |
| `MaintenanceModeDisabled` | `tenants:up` brought it back up. |
| `ImpersonationSignedIn` | Someone signed in through [an impersonation link](/guide/impersonation). |
| `ImpersonationEnded` | Someone ended an impersonation with [`finish`](/guide/impersonation#ending-a-visit). |
| `TenantReady` | A tenant is ready for its customer: its [provisioning](/guide/provisioning) finished, or a sign-up was handed it with [`pull_pending`](#pending-tenants). See [below](#tenantready). |
| `TenantDeprovisioned` | A tenant's [teardown](#tearing-a-tenant-down-now) finished. See [below](#tenantdeprovisioned). |

```rust
use laravel::event::{Event, listener};
use tenancy::events::DatabaseCreated;

#[listener]
pub async fn seed_new_tenant(event: Event<DatabaseCreated>) -> laravel::Result<()> {
    event.run(async { Category::seed_defaults().await }).await
}
```

Every event has `tenant_key()` and `tenant_id()`, the tenant's primary key as text. None of them carries your model. When you need it, reload it by primary key, from the writer, and expect it to be gone, since the tenant can be deleted before a queued listener runs:

```rust
let id: i64 = event.tenant_id().parse()?;
let tenant = tenancy::central(async {
    Tenant::query().filter(Tenant::id.eq(id)).use_write_connection().first().await
})
.await?;
```

Listeners run in the central context, once the work is done. Outside a transaction, that's before the method or command that did it returns: a listener's error is that method's or command's error, and the listeners after it don't run. Inside a central transaction, the database events wait for it to commit, as Laravel's own events do, and a rollback drops them, even for listeners marked `at_dispatch`, and even when the work ran inside a transaction on another connection that committed first. A listener then sees what was committed: a tenant created in the same transaction is there, and a hand-out or a write that was rolled back isn't. A listener's error comes back from the central transaction then, as an `AfterCommitError`, with the transaction's data saved. A database that was made or dropped stays made or dropped after a rollback, since databases aren't part of a transaction, but no event announces it. Inside a transaction on another tenant's database, with no central transaction, the events wait for that one. The package reads the tenant for its events inside your central transaction, even from another tenant's work or with another connection selected, so a tenant created there is announced.

On SQLite, a tenant's database is created or claimed only once the tenant is committed: SQLite gives a rolled-back row's primary key to the next row, which would be handed the database. Inside a central transaction, and from work that can't see the tenant's row, such as another tenant's work inside the transaction that creates it, `create_database()` only migrates a database that's already the tenant's own, and returns an error otherwise, even for an empty file that's already there. Create the database once the transaction commits. A tenant isn't built or migrated inside a transaction on its own database either: `migrate()` and `create_database()` return an error there, before they change anything.

`tenants:down` and `tenants:up` make each tenant's change in a transaction of its own, and dispatch `MaintenanceModeEnabled` or `MaintenanceModeDisabled` once it has committed. A listener's error is shown for that tenant, and the command goes on to the next. `ImpersonationSignedIn` is dispatched once the admin is signed in, whatever transaction is around it, and a listener's error is reported rather than returned, so the sign-in still goes through. `ImpersonationEnded` works the same way, once the user is signed out.

| Event | No transaction | Central transaction | Rolled back | A listener's error |
| --- | --- | --- | --- | --- |
| `DatabaseCreated`, `DatabaseMigrated`, `DatabaseDropped` | At once | After it commits | Dropped | Returned by the call, or by the transaction as `AfterCommitError` |
| `MaintenanceModeEnabled`, `MaintenanceModeDisabled` | After the change commits | After the change commits, in a transaction of its own | Not dispatched if the change's own transaction rolls back; still dispatched if yours around the command does | Shown by the command for that tenant |
| `ImpersonationSignedIn` | After sign-in | After sign-in | Dispatched | Reported |
| `ImpersonationEnded` | After sign-out | After sign-out | Dispatched | Reported |

`TenantReady` and `TenantDeprovisioned` work differently, and have sections of their own: [`TenantReady`](#tenantready) and [`TenantDeprovisioned`](#tenantdeprovisioned).

A queued listener's errors follow the queue's retries either way. With shared tables (`TENANCY_ISOLATION=rows`) there's no database of a tenant's own, so the database events aren't dispatched.

### Running as the tenant

`run` reads the tenant again from your central database's writer, and runs the work as the tenant only while it's still the tenant the event is about: the same primary key, the same key, the same database. Otherwise it returns `tenancy::events::StaleTenantEvent`, and the work never starts. That's for good, so a queued listener can stop retrying when it sees one:

```rust
match event.run(async { seed().await }).await {
    Err(error) if error.is::<tenancy::events::StaleTenantEvent>() => Ok(()),
    result => result,
}
```

What `run` lets through depends on where the listener runs:

- **Where the event is dispatched**, a listener can set the tenant up or repair it under the same rules as `tenant.run`: while a new [pending tenant](#pending-tenants) hasn't been handed out yet, and while the tenant is down for the maintenance the event announced. Once a pending tenant is handed out, even an event you kept refuses.
- **On the queue**, with `#[listener(queued)]`, the listener gets a copy of the event and runs as the tenant only while the tenant takes requests. While the tenant is down for maintenance, `run` returns the `503` error a request would get, so the job can try again later, if you gave it `tries` or `retry_for`. An event about a pending tenant or its database, and one about putting a tenant down, never run from the queue: `run` returns `StaleTenantEvent`. They're records.
- `DatabaseDropped` never runs as the tenant, even once the database is built again.
- With [provisioning](/guide/provisioning), work as a tenant waits until it's ready, so do setup in a step of your recipe.

A queued listener starts as a job with no tenant, so adding `TenantAware` to it doesn't give it the event's tenant. Use `run`, or [`tenancy::central`](/guide/central) for central work.

`DatabaseCreated` comes from the call that created the database, once that call has migrated it. Two things to plan for:

- If that first build fails, say a migration errors, the call returns the error and the event isn't dispatched later, when a retry finds the database already there. Seed by hand after fixing it, or drop the database and build it again.
- Two `create_database` calls at once for the same new tenant, such as a retried job and a sign-up, can each dispatch it. Write listeners that do no harm when they run twice, like a seeder that skips what's there.

Likewise, two drops of the same database at once, such as `tenants:drop` run twice, can each dispatch `DatabaseDropped`. Write its listeners to do no harm when they run twice.

The maintenance events come from `tenants:down` and `tenants:up`, once the change is committed. Changing your tenant model's maintenance column yourself dispatches nothing, and neither does putting down a tenant that's down already. The commands change only the tenants they selected: a tenant renamed, moved, or deleted and replaced under the same key while they run is left as it is, and reported as an error. Two runs at once announce the change once.

### `TenantReady`

`TenantReady` says a tenant is ready for its customer. It comes from two places:

- a [provisioning](/guide/provisioning) recipe that finished: `id()` is the provisioning's ID;
- [`pull_pending`](#pending-tenants) handing a sign-up a pending tenant: `was_pending()` is `true`, and `id()` is an ID of the hand-out's own.

Tenants that were ready before you upgraded, adopted with `provisioning:adopt`, or moved or put right later get none.

```rust
use laravel::event::{Event, listener};
use tenancy::events::TenantReady;

#[listener(queued, retry_for = 1.hours(), backoff = 1.minutes())]
pub async fn welcome(event: Event<TenantReady>) -> laravel::Result<()> {
    event
        .run(async { WelcomeMail::send_once(event.id()).await })
        .await
}
```

The event is saved in your central database, in the same transaction that makes the tenant ready or hands it out. It goes out only once that transaction commits, and a rollback drops it. A process that stops right after the commit doesn't lose it. A queued job delivers it as soon as a worker is free, and `tenants:dispatch-events`, which the provider schedules every minute, delivers any that are left. On the `sync` or `discard` queue there's no job, so the scheduled command delivers it at its next run. Each run delivers up to 100 events, oldest first, so a backlog takes a few runs. The `discard` queue throws away a queued listener's job like any other, so there, listen without `queued`, or send queued listeners to a connection that keeps its jobs.

It's delivered at least once. It counts as delivered once every listener has returned `Ok`, and a queued listener's job has been queued. From then on, a queued listener is retried only as its own job options say, and by default a job runs once: give it `tries` or `retry_for`, as above, so it outlasts a tenant that's down for maintenance. If a listener that isn't queued fails, or panics, all of them run again later: after 10 seconds, then 20, doubling to once an hour, for as long as it takes. A process that stops mid-delivery leaves it to be delivered again a minute later, and so does a delivery that takes longer than a minute: the next sweep starts it again, and the slower one leaves the record to it. Those times come from the clock of the server that runs each delivery, so a server whose clock runs more than a minute ahead of another's can start a delivery that's still running elsewhere: keep your servers' clocks in sync. So key anything that mustn't happen twice by `id()`, which stays the same every time the event is delivered. Listeners run in the central context, outside any transaction, and each delivery starts with an empty `laravel::context`: nothing a listener adds to it reaches the next tenant's event.

`run` reads the tenant again first, and runs the work only while the tenant is the same tenant, under the same key, at the same database, taking requests, and still ready in the way the event says. For a recipe, that means the tenant still has that provisioning, and it's ready. For a hand-out, the tenant mustn't be pending again. A tenant that was deleted, renamed, moved or put back in the pool gets `StaleTenantEvent`. One that's down for maintenance gets the `503` error a request would get, so the event is tried again later. A deleted tenant's event is still delivered, so a listener can clean up centrally.

To run several jobs in order from it, start a [chain](/guide/queues#chains-and-batches) inside `run`.

### `TenantDeprovisioned`

`TenantDeprovisioned` says a tenant's [teardown](#tearing-a-tenant-down-now) finished: its database is gone, and its row was deleted by `tenants:prune` or kept by `deprovision`. It's saved in the same transaction that finishes the teardown, and delivered the way `TenantReady` is: at least once, with the same retries. `id()` is the teardown's ID, the same every time, and `tenant_id()` and `tenant_key()` name the tenant it was. It has no `run`, since the tenant is closed for good. Use it for central cleanup:

```rust
use laravel::event::{Event, listener};
use tenancy::events::TenantDeprovisioned;

#[listener(queued, retry_for = 1.hours(), backoff = 1.minutes())]
pub async fn remove_exports(event: Event<TenantDeprovisioned>) -> laravel::Result<()> {
    Exports::delete_for(event.tenant_id(), event.id()).await
}
```

It's delivered even after the tenant's row is deleted and its key given to a new tenant, so find what to clean up by `tenant_id()`, never by looking the key up.

### The lifecycle tables

`TenantReady`, `TenantDeprovisioned` and [teardowns](#tearing-a-tenant-down-now) keep their records in two central tables. If you turn on provisioning, pending tenants, closing tenants or deprovisioning, add a central migration that holds only the macro, and run it:

```rust
// database/migrations/2026_12_19_000000_create_tenant_lifecycle_tables.rs
tenancy::lifecycle::tables!();
```

The tables aren't checked at boot. They're checked the first time work runs as a tenant, and again every `TENANCY_CHECK_INTERVAL` (60 seconds by default). Until they're there, no work runs as a tenant, and the error names the connection, the table and this migration. It's never a `404`. `pull_pending`, `tenants:dispatch-events`, `tenants:prune` and `provisioning:dispatch` return the same error, even when they have nothing to do, and `tenants:check` reports it as `lifecycle-tables`.

## Holding a tenant for export

A hold closes a ready tenant to new work without changing its maintenance setting, scheduled close or provisioning history. Install the lifecycle tables and enable deprovisioning and [migration coordination](/guide/migrations#coordinating-processes-on-one-machine) in every process first. Use central work outside a transaction.

```rust
let hold = tenant.hold("customer-export").await?;
hold.export(|| write_archive()).await?;
hold.resume().await?;
```

Use a public reason code of 1–32 lowercase ASCII letters, digits or hyphens. A busy database returns `MigrationBusy`. The hold persists if you cancel the export or restart the process. Call `hold` again to recover the same operation. The original reason stays in effect.

New requests, tenant jobs and ordinary runs cannot enter. Export drains the local pools and checks ownership before starting. Finish all export work inside the callback. It runs with normal tenant permissions, including writes. Drain existing work on other processes separately. Resume checks that the original storage still exists and belongs to this tenant. A scheduled close that came due while held can run after resume.

To retire the tenant permanently, call `hold.finalize().await?` in place of resume. This starts the usual resumable teardown, keeping the tenant row. After the transition commits, pruning can finish an interrupted teardown. An old handle cannot undo that decision or act on a subsequent hold.

# Upgrading

Using a coding agent? [Install the `upgrading-tenancy` skill](/guide/agent-skills#upgrade-tenancy). It checks your installed version and applies each upgrade below in order.

## To 0.19 from 0.18

0.19 closes five ways work could cross from a tenant to central data or to another tenant, asks every application to run in strict mode, and adds optional [provisioning](/guide/provisioning) for new tenants.

Using a coding agent? See [Upgrading with a coding agent](/guide/upgrade-with-an-agent#to-0-19-from-0-18) for a prompt you can paste into it.

### Turn on strict mode

**Impact:** Medium. Recommended for every application. Nothing changes until you turn it on.

Without [strict mode](/guide/central#strict-mode), work that loses its tenant, such as a job without `TenantAware`, runs on your central database. `tenants:check` now warns about it, with the code `strict-off`. To turn it on:

1. Set `TENANCY_STRICT=true` in every environment.
2. Run central migrations and seeders on your central connection by name: `laravel migrate --database postgres`.
3. Wrap central queries in your console commands and scheduled tasks in `tenancy::central(..)`.
4. Give every job `TenantAware`, central ones included. A central job that tenant work dispatches, such as a report for your own staff, is dispatched inside `tenancy::central(..)`, or it runs as the tenant.

**What to search for:** `#[job]` impls without `TenantAware`, `.dispatch()` calls for central jobs in tenant requests, `#[command]` handlers and `schedule()` tasks that query central models, and `migrate` in deploy scripts.

### Workflow starts belong to the tenant that builds them

**Impact:** Medium if runs are unfinished when you deploy. Low otherwise.

`tenancy::workflow::start` now returns `tenancy::workflow::PendingStart`, with the same methods as Laravel's, instead of Laravel's own. A start built as one tenant and awaited as another, or centrally, returns an error. `find` and `waiting_for` check the same way when they're awaited.

Each run now records its owner in a `tenancy.owner` attribute, signed with `APP_KEY`, central runs included, and `find` and `waiting_for` go by that alone. Rotating `APP_KEY` leaves waiting runs found by no one, so let them finish first. The `tenant` attribute stays as a label for `workflow:list`, and `tenant_id` is gone. Naming `tenant` or `tenancy.owner` in `.attribute(..)` is an error. `.unique(..)` and `.claim(..)` now make the key the tenant's own, so `.unique(tenancy::workflow::token(..))` still works, and so does a plain key. Central keys and tokens get a prefix too: `tenancy::workflow::token("report")` now returns `central:report` in the central context, and a central `.unique(..)` or `.claim(..)` is prefixed the same way. Build central tokens you resume with `token`, never by hand.

A run started before 0.19 has no owner, so `find` and `waiting_for` don't return it, and a handler that looks a run up before resuming it, as the [queues guide](/guide/queues#workflows) shows, can't resume it. Before you deploy, let every unfinished run finish, or cancel it: pending, delayed and waiting runs alike, and runs that claimed a token. An unfinished run from 0.18 can hold a `unique` key or a claimed token that's now the text of a tenant's. A `unique` start that finds such a run returns an error instead of its ID, but a resume would still reach it. `workflow:list --status pending`, `--status waiting` and `--status running` show what's left. Don't open the upgraded application to workflow traffic until that list is empty: an ordinary 0.19 resume could otherwise deliver a tenant's value to an old run.

```rust
// Before: built as Acme, awaited as Globex, its steps ran as Globex.
let start = acme.run(async { tenancy::workflow::start(Report) }).await;
globex.run(async { start.await }).await?;

// After: await it as the tenant that built it.
acme.run(async { tenancy::workflow::start(Report).await }).await?;
```

**What to search for:** `tenancy::workflow::start`, `find` or `waiting_for` whose result is stored or returned before it's awaited, `laravel::workflow::PendingStart` in type annotations next to it, and `"tenant_id"` read from a run's attributes.

### Primary keys with capital letters get new names

**Impact:** Low. Only for tenant models whose primary key is text with capital letters in it. Integers, UUIDs and ULIDs aren't affected.

MySQL compares text without regard to case by default, and so do the file systems macOS and Windows use by default. A tenant whose primary key is `AbC` shared names there with a later tenant given the key `abc`. Each capital in a primary key now goes in names as `=` and the letter in lowercase, so `AbC` is written `=ab=c`: in `tenancy::cache::key`, `tenancy::redis::key`, `tenancy::storage::path`, `tenancy::broadcast::channel` and `prefix`, and `tenancy::workflow::token`. Before you deploy, stop every worker and process that writes files, and keep them stopped until the new version runs, so an old one can't recreate a directory you've cleared. Then list the directories under `tenants/<key>/` whose name has capitals in it. Move each live tenant's to its new name. Delete or set aside those whose tenant no longer exists: on a case-insensitive disk, a later tenant given the key, whose primary key is the same letters in lowercase, would read them. Do the same for Redis keys you keep without an expiry, which start `tenant:<key>:<id>:`. Expect the cache of such a tenant to start empty.

**What to search for:** your tenant model's primary key type. Only a `String` key with capitals needs anything.

### Synced memberships compare tenants exactly on MySQL

**Impact:** Medium on MySQL and MariaDB, if you sync resources and your tenant model's primary key, or a synced model's, is text. None otherwise.

The table of synced memberships compared tenants' primary keys without regard to case on MySQL and MariaDB, so a tenant `abc` could receive the copies a deleted tenant `AbC` left behind. `tenancy::sync::tables!()` now makes the table compare exactly, and the package checks each key itself, so an existing table no longer leaks while you upgrade it. Change your existing table's collation with a new central migration:

```rust
// database/migrations/2026_12_18_000000_make_tenant_resources_compare_exactly.rs
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query(
        "ALTER TABLE tenant_resources \
         MODIFY resource varchar(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL, \
         MODIFY resource_id varchar(191) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL, \
         MODIFY tenant_id varchar(191) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL, \
         MODIFY tenant_key varchar(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL",
    )
    .statement()
    .await
    .map(drop)
}
```

Until you do, `tenants:check` fails with `attachments-ignore-case`, and attaching a record to a tenant is refused while the table holds another tenant's attachment of it under a key that differs only in case, rather than changing that tenant's attachment. Skip this on PostgreSQL and SQLite, which compare exactly already.

A synced model whose primary key is text is now compared with the key it was read by, so a central table that ignores case never has `X1`'s columns copied in for `x1`. Nothing to change for that.

**What to search for:** `tenancy::sync::tables!()` in your central migrations, on an application that runs on MySQL or MariaDB.

### Jobs with half a tenant don't run

**Impact:** Very low.

A job or workflow run that carries a tenant's primary key without its key, as only a forged or damaged one does, now fails instead of running centrally.

### Signed links to routes that can't identify a tenant

**Impact:** Low.

On a central domain, only a route that identifies its tenant can check that a signed link is its tenant's: one with `IdentifyTenantByPath` outside the `api` group, or one in the `api` group with `TENANCY_HEADER` or `TENANCY_ORIGIN` set. `tenancy::url::signed_route` and `temporary_signed_route` now return an error for a link on a central domain to any other route, such as one signed in a queued job for a tenant on its own domain. Those links were always refused with a `403` when used, and the handler of a route in neither group could run first.

A link like that, made before you upgraded, is refused before its handler runs. So is a link to a route with a `{tenant}` parameter that doesn't run `IdentifyTenantByPath`, which was let through before. Because Laravel doesn't let a package see which route will answer until it runs, a tenant's link on a central domain is also refused when a route outside both groups could answer its path, such as a catch-all or a fallback outside the `web` group. Register fallbacks in the `web` group, and move such catch-alls there too if your tenants' signed links stop working.

**What to search for:** `tenancy::url::signed_route` and `temporary_signed_route` in jobs, commands and central requests. Point them at a route with `IdentifyTenantByPath` outside the `api` group, or in the `api` group with `TENANCY_HEADER` or `TENANCY_ORIGIN` set, or sign the link during a request to the tenant's domain.

### Rename tenants with `rename`

**Impact:** Only if you sync resources and rename tenants.

A synced record's attachment used to follow a tenant to a new key however its key changed. It now follows only `tenant.rename("acme-corp")`, which checks the tenant's row, locked, before it moves anything. An update that changes the model's route key, such as `update!(tenant { slug: "acme-corp" })`, returns an error and carries nothing, since it can't tell which key the row had before it: inside a transaction it's rolled back when you return the error. If you implement `Tenantable::tenant_key` to build the key from other columns, `rename` refuses the tenant. A tenant renamed by a query, or by an update outside a transaction, can't be told apart from a new tenant given a deleted tenant's primary key, so the attachments made under its old key reach no one, and `tenants:check` warns about them (`attachments-under-another-key`). Give such a tenant its old key back, then rename it.

0.19 also makes a rule explicit: a tenant's primary key is never given to another tenant, even after it's deleted. Use ULIDs or UUIDs, or an auto-incrementing key that never hands out a value twice, delete tenants through the model, and rename them with `rename`. `tenants:check` warns about a SQLite tenants table that reuses primary keys (`primary-keys-reused`). See [A primary key is for good](/guide/tenants#a-primary-key-is-for-good).

**What to search for:** `update!` of your tenant model that sets its route key, and updates of that column with `Tenant::query()...update()`, `db::table("tenants")` or raw SQL. Replace each with `tenant.rename(..)`.

### `tenants:check` warns about shared cache stores

**Impact:** Low. Nothing changes until you read the warnings.

`tenants:check` now warns when your default cache store, or a store it fails over to, is shared by every tenant: memory, Redis or a custom store, or the database store in `rows` mode (`cache-shared` and `cache-failover-shared`). It also warns about a database store with `DB_CACHE_CONNECTION` set (`cache-pinned`), and with `DB_CACHE_LOCK_CONNECTION` set (`cache-locks-pinned`): keep the second if you set it for [unique jobs](/guide/queues#unique-jobs), and name your locks with `tenancy::cache::key`. If your tenants have users of their own, switch to `CACHE_STORE=database` with the cache tables in your tenant migrations. Otherwise check that every key goes through `tenancy::cache::key`, built inside the tenant's work. See [Cache](/guide/cache#tenants-check-warns-about-shared-stores).

**What to search for:** `CACHE_STORE` and `DB_CACHE_CONNECTION` in your environments, `cache::lock(` names without `tenancy::cache::key`, and `cache::flush()` in tenant code.

### A migration history that can't be read has its own code

**Impact:** Low, unless a script reads `tenants:check --json`.

`tenants:check` used to report a tenant whose migration history it couldn't read as `migrations-pending`. It now reports it as `migrations-unverified`, since running `tenants:migrate` can't fix it. Both are still warnings. A script that looks for `migrations-pending` to hold a deploy should look for both codes, or run `tenants:check --require-migrated`, which fails on either. See [Holding a deploy until every tenant is migrated](/guide/commands#holding-a-deploy-until-every-tenant-is-migrated).

**What to search for:** `migrations-pending` in deploy scripts and CI.

### Maintenance events carry the tenant as saved

**Impact:** Low, unless a listener reads a relation.

`MaintenanceModeEnabled` and `MaintenanceModeDisabled` used to carry the model your `put_down_for_maintenance` or `bring_up_from_maintenance` method left behind. They now carry the tenant read again from your central database's writer after the method runs, so the event matches what was saved even when your method writes with a query. Relations the method loaded aren't on it. A listener that reads one should load it first, as Laravel's [Reading loaded relationships](https://github.com/laravel/rust-framework/blob/0.x/docs/model-relationships.md) describes.

**What to search for:** listeners for `MaintenanceModeEnabled` and `MaintenanceModeDisabled` that read relations.

### Turning on provisioning

**Impact:** None unless you turn it on.

0.19 adds [provisioning](/guide/provisioning): a new tenant's database and first records are set up in the background, and the tenant stays closed until they're done. If you turn it on with `.provision_with::<R>()`:

1. Add a central migration with `tenancy::provisioning::table!();` and, unless you have the workflow tables already, one with `laravel::workflow::tables!();` on the connection your workflow store uses (central unless you've set `DB_WORKFLOW_CONNECTION`), each in its own file, and run them. Nothing checks at boot that they're there.
2. Before traffic reaches the new version, run `laravel provisioning:adopt --tenant <key>` for every tenant you already have. A tenant with no provisioning is closed.
3. Move work your listeners of `DatabaseCreated` do as the tenant into a step of your recipe. A provisioning tenant isn't ready when its database is created, so that work is refused.
4. Replace the code that calls `create_database()` and `migrate()` at sign-up with `tenant.provision()`.
5. If you move tenants to another database, run `laravel provisioning:adopt --tenant <key>` after each move. A ready tenant is closed at a database it wasn't set up at until it's checked there, and its status is `NeedsAdoption`. Rename tenants with `rename`: one renamed by a query is closed too, and so is one whose database is named from its key, until its database is moved to the new name and checked there.

**What to search for:** `create_database()` and `migrate()` in your sign-up code, and listeners of `tenancy::events::DatabaseCreated`.

## To 0.18 from 0.17

0.18 moves to Laravel Rust 0.4, and supports the features 0.4 adds that would otherwise cross tenants.

Using a coding agent? See [Upgrading with a coding agent](/guide/upgrade-with-an-agent#to-0-18-from-0-17) for a prompt you can paste into it.

### Laravel Rust 0.4

**Impact:** High.

0.18 works with Laravel Rust 0.4 releases only. Update both together, keeping your features:

```toml
laravel-rust = { version = "0.4", features = ["database-postgres"] }
tenancy = { package = "tenancy-laravel-rust", version = "0.18" }
```

Then follow Laravel Rust's own [upgrade guide](https://github.com/laravel/rust-framework/blob/0.x/docs/upgrade.md#v0-4-0). Do the same to your tenant migrations as to your central ones, such as the validation rules that now take an array. Users who chose "remember me" sign in once more when their sessions end, as Laravel's guide says.

### `run` and `try_run` need a `Send` result

**Impact:** Low.

`Tenant::run` and `try_run` now require the future's output to be `Send`, because it's held while the tenant's [finish callbacks](#finish-callbacks-run-as-their-tenant) run. A block that returns an `Rc` or a `MutexGuard` no longer compiles: return owned data instead.

### ULID primary keys

**Impact:** Medium, for tenant models keyed by `laravel::str::Ulid`. Nothing for any other key.

Laravel Rust 0.4 writes ULIDs in lowercase where 0.3 wrote them in uppercase, so a tenant's primary key reads in lowercase from now on. Laravel's guide has you lowercase the keys you stored, in a migration. Do that for your tenants table, then for the package's own central tables, which record tenants' primary keys too:

```sql
UPDATE tenant_settings SET tenant_id = lower(tenant_id);
UPDATE tenant_resources SET tenant_id = lower(tenant_id);
```

Run the second only if you [sync resources](/guide/syncing). If a synced central model is keyed by a ULID as well, lowercase `resource_id` there too, and the column on each tenant's copy that links it back.

The package still recognizes the uppercase ULIDs it recorded before the upgrade, so these need nothing from you: each tenant's database record (`tenancy_identity`), jobs waiting in the queue, sessions, impersonation tokens, and signed URLs. `tenants:check` warns about settings and memberships still in uppercase. Some names are made from the primary key, though, and now come out in lowercase:

- **Files.** `tenancy::storage::path` gives `tenants/acme/01kc.../` now. On a disk that tells case apart, such as S3 or a Linux file system, move each tenant's folder to its lowercase name.
- **Cache and Redis.** Keys from `tenancy::cache::key` and `tenancy::redis::key`, and `Throttle` counts, start empty once.
- **Channels.** `tenancy::broadcast::channel` names change: pages open during the deploy subscribe to the new names when they reload.
- **Workflows.** A run waiting for a token made with `tenancy::workflow::token` before the deploy waits for the uppercase token, and a token made now doesn't match it, and `tenancy::workflow::find` doesn't return runs started before the deploy. Let tenants' workflow runs finish before you deploy.

### Finish callbacks run as their tenant

**Impact:** Low.

Laravel Rust 0.4 adds `laravel::context::on_finish`. A callback registered in a tenant's request, job, or `run` block runs as that tenant when that work ends, before the response is sent or `run` returns. Laravel alone would run a request's callbacks after the tenant's middleware had returned, on the central connection, and never run those registered in `run`. See [How tenants are kept apart](/guide/isolation#what-s-guaranteed).

### Unique jobs and login throttles

**Impact:** Low.

Two features new in Laravel Rust 0.4 name their locks and counts without a tenant:

- A [unique job](/guide/queues#unique-jobs)'s lock: put the tenant in `unique_id` with `tenancy::cache::key`. With the database cache store in `database` or `schema` isolation, also set `DB_CACHE_LOCK_CONNECTION` to your central connection, or the lock is never let go of.
- `auth.attempt(..).throttle(..)`: on a cache store every tenant shares, or with `rows` isolation, count attempts yourself. See [Login attempts](/guide/central#login-attempts).

### `db::transaction` outside `run`

**Impact:** Low.

`db::transaction(..)` takes its connection when it's called, not when it's awaited, in Laravel Rust 0.3 and 0.4 alike. Built outside `acme.run(..)` and awaited inside it, it runs on the connection outside, usually your central one. On SQLite, Laravel Rust 0.4 starts every transaction with `BEGIN IMMEDIATE`, so such a transaction now also holds your central database's write lock. Build it inside: `acme.run(async { db::transaction(..).await })`. See [Running code as a tenant](/guide/running-as-a-tenant).

### Deleting a tenant

**Impact:** Medium with `rows` or `schema` isolation. Low otherwise.

While `drop_database()` runs, no new work starts as that tenant: a request for it gets a `503`, a job fails and is retried, `run` panics, and `try_run` returns an error. With `rows` or `schema` isolation, the drop now also waits for every piece of the tenant's work to end, within `TENANCY_DROP_WAIT`, and is refused from the tenant's own work, such as a "delete my account" route on the tenant's domain. Delete tenants from central work: a central request, a job without `TenantAware`, or a command. See [Creating and dropping](/guide/tenants#creating-and-dropping).

### Isolated commands in `tenants:run`

**Impact:** Low.

A command marked `isolated` that you run with [`tenants:run`](/guide/commands#tenants-run) now takes its lock for each tenant apart, so a run still going for one tenant skips only that tenant.

## To 0.17 from 0.16

Using a coding agent? See [Upgrading with a coding agent](/guide/upgrade-with-an-agent#to-0-17-from-0-16) for a prompt you can paste into it.

### Record whose each database is

**Impact:** High.

Each tenant's database now records which tenant it belongs to, and a tenant whose database doesn't say runs nowhere: `run`, `tenants:migrate`, and `drop_database()` refuse it with an error naming `tenants:adopt`. Databases made by earlier versions don't say yet. After you deploy 0.17, and before tenants take traffic, run:

```shell
laravel tenants:adopt --force
```

It records each tenant's existing database as its own. Run it only once you're sure each tenant's database is really its own: one that a deleted tenant left behind under the same key would be adopted too. See [Whose database it is](/guide/tenants#whose-database-it-is). New tenants need nothing: `create_database()` records it.

### A role for each tenant on PostgreSQL

**Impact:** Low.

`TENANCY_DATABASE_USERS` now works on PostgreSQL 15 or later too, with `database` isolation: each tenant's connection signs in as a role of its own. It's off by default. An application that turned it on with PostgreSQL in 0.16 failed to boot; it now boots. Before you turn it on, check that your application's role owns each tenant's database, and that no role but yours may create in the `public` schema of your central database: `create_database()` refuses otherwise. See [A role for each tenant on PostgreSQL](/guide/isolation-modes#a-role-for-each-tenant-on-postgresql).

### Tenant connections kept from a tenant's work

**Impact:** Low.

A query on a tenant's connection that doesn't come from that tenant's work is now refused with an error: a connection handle or model kept from one tenant's request and used by another, by central work, or by a raw `tokio::spawn` task. Run that work as the tenant with `run`. See [How tenants are kept apart](/guide/isolation).

The application also refuses to boot if one of your own database connections has a name that starts with `tenant_` and contains `#`, the names the package gives tenants' connections. Rename it.

### SQLite `ATTACH` on a tenant's connection

**Impact:** Low.

On SQLite, a tenant's connection now refuses `ATTACH`, `DETACH`, and `VACUUM INTO`, which reach other database files. If tenant work attached another file on purpose, read that data through its own connection instead. See [How tenants are kept apart](/guide/isolation).

### Impersonation redirects and stored tokens

**Impact:** Low.

An impersonation token now only sends its bearer to a path on the tenant's domain. `token(&tenant, user_id, "https://...")`, or a path that starts with `//`, now returns an error: pass a path such as `/dashboard`. The tokens table now keeps a hash of each token instead of the token, with no change to the table. Tokens made before you deploy, which live a minute, stop working. See [User impersonation](/guide/impersonation).

### The `_tenant` query parameter

**Impact:** Low.

[Signed URLs for one tenant](/guide/files-and-urls#signed-urls-for-one-tenant) name their tenant in a `_tenant` query parameter. A request to a tenant that carries `_tenant` naming any other tenant now gets a `403`. So does a request on a central domain that carries `_tenant` and reaches no tenant: a route that identifies tenants by header, or any central route that doesn't identify one by path. If your own URLs use a parameter called `_tenant`, rename it. The application refuses to boot when `APP_SIGNED_URL_IGNORE` lists `_tenant`.

### New commands

**Impact:** Low.

The package now registers `tenants:run`, `tenants:check`, `tenants:close`, `tenants:reopen`, and `tenants:prune`. If your application has commands with those names, rename yours. `tenants:prune` is only scheduled when you turn on [closing tenants](/guide/tenants#closing-tenants).

## To 0.16 from 0.15

0.16 adds settings you turn on when you want them, and needs no changes to most applications.

### Sessions from before 0.8

**Impact:** Low.

A tenant's session that names only the tenant's key, as sessions made before 0.8 did, is no longer taken as the tenant's. It's replaced with a new one, so anyone still signed in with a session that old signs in once more. Sessions made since 0.8 also name the tenant's primary key, and are unaffected.

### New settings in `TenancyConfig`

**Impact:** Low.

`TenancyConfig` has three new fields: `open_tenant_wait`, `schema_users`, and `central_jobs`. Code that builds a `TenancyConfig` with every field named, or takes one apart field by field, must name them too. Changing fields of the config Laravel gives you, in `with_config`, needs no change.

### Impersonation tokens

**Impact:** Low.

`tenancy::impersonation::token` now returns a `PendingToken` that makes the token when you await it, so you can name who's impersonating with `.impersonator(admin.id)`. `token(..).await?` works as before.

A `PendingToken` can be awaited (`IntoFuture`), but isn't a `Future` itself. Where you pass `token(..)` to something that wants a `Future` without awaiting it, such as `join!`, `try_join!`, or `join_all`, call `.into_future()` on it (with `use std::future::IntoFuture;`).

To name impersonators, a tokens table made with `table!` before 0.16 needs an `impersonator_id` column. See [Who's impersonating](/guide/impersonation#who-s-impersonating) for the migration. Without it, tokens that name nobody keep working.

## To 0.15 from 0.14

Using a coding agent? See [Upgrading with a coding agent](/guide/upgrade-with-an-agent#to-0-15-from-0-14) for a prompt you can paste into it.

### Laravel Rust 0.3

**Impact:** High. 0.15 works with Laravel Rust `0.3` releases only.

Upgrade your application to Laravel Rust `0.3` first, following its [upgrade guide](https://laravel.com/rust/docs/upgrade). Then change your tenant migrations the same way as your central ones: they take `&mut Transaction<'_>`, or `&Connection` when they run without a transaction.

**What to search for:** `AnyTransaction` and `AnyConnection` in `database/migrations/tenant/`.

```rust
// Before
use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {

// After
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
```

`make:tenant-migration` writes the new form.

### Deleting a tenant

**Impact:** Low.

Laravel Rust 0.3's connection pool can hand out a connection that a query was taking just as the pool closed, after `drop_database()` has stopped waiting for the tenant's work. Stop a tenant's work before you delete it, and don't give its key to a new tenant straight away. See [Isolation](/guide/isolation).

### Another tenant's session

**Impact:** Low.

A state-changing request that brings a session from another tenant, or from a central domain, is refused the way Laravel 0.3 refuses a stale CSRF token: with its `TokenMismatch` error, a `403` response and an `X-CSRF-Error: token-mismatch` header. It used to get `419`.

**What to search for:** `419` in your tests and frontend. Check for `TokenMismatch` on the server, or the `X-CSRF-Error` header in the browser, as Laravel's upgrade guide describes. An `errors.render(|_: &TokenMismatch, ..|)` handler that redirects expired Inertia forms handles these requests too.

### Throttle counts

**Impact:** Low.

`tenancy::http::Throttle` names a tenant's counts after its limits in a new way when you give it no `bucket`. Inside a tenant, those counts start again from zero once, at deploy.

### Database URLs

**Impact:** Low.

The URL tenants' connections are made from can't set `dbname`, `user`, or `password` in its query string, and a SQLite one can't set `mode=memory`. Laravel 0.3 reads these options over the database and user in the URL itself, so tenants could have connected to the database the option names, or all shared one in-memory database. Tenants' work fails with an error until you remove the option. Put the database and user in the URL itself.

## To 0.14 from 0.13

### Names carry the tenant's primary key

**Impact:** High if you keep tenant files, cache entries, or Redis keys made with the package's helpers, or broadcast on tenant channels.

`tenancy::cache::key`, `tenancy::redis::key`, `tenancy::storage::path`, `tenancy::broadcast::channel`, and `tenancy::http::Throttle` now put the tenant's primary key beside its key. A new tenant given a deleted tenant's key used to get the same names, and so read the old tenant's cache entries and files and heard on its channels. Now it starts clean.

For the `acme` tenant whose primary key is `7`:

| Helper | 0.13 | 0.14 |
| --- | --- | --- |
| `tenancy::cache::key("report")` | `tenant:acme:report` | `tenant:acme:7:report` |
| `tenancy::redis::key("visits")` | `tenant:acme:visits` | `tenant:acme:7:visits` |
| `tenancy::storage::path("logo.png")` | `tenants/acme/logo.png` | `tenants/acme/7/logo.png` |
| `tenancy::broadcast::channel("orders")` | `acme.orders` | `acme@7.orders` |
| `tenancy::http::Throttle` counts | `tenant:acme:…` | `tenant:acme:7:…` |

**What to search for:** `tenancy::storage::path`, `tenancy::cache::key`, `tenancy::redis::key`, `tenancy::broadcast::channel`, and names you build by hand in the old formats, such as `"tenants/`, `"tenant:`, and channel names in your frontend (`Echo.private(`, `useEcho(`).

What to do:

- **Files.** Move each tenant's files from `tenants/{key}/` into `tenants/{key}/{primary key}/` before you deploy, or your application won't find them. `tenancy::storage::asset` serves from the new place too. Stop writes while you move them: put the application in maintenance mode and stop its queue workers. For each row in your tenants table, first list every file under `tenants/{key}/`, then move each one to the same place under `tenants/{key}/{primary key}/`. List before you move: a tenant may already have a folder named like its primary key (`tenants/acme/7/avatar.png`, saved with `tenancy::storage::path("7/avatar.png")`), and it has to move to `tenants/acme/7/7/avatar.png` like everything else. Record each tenant you finish and skip it if the script runs again, since a second pass would nest its files once more.
- **Deleted tenants' leftovers.** Delete whatever tenants you've already deleted left under the 0.13 names: folders in `tenants/` with no tenant row, and `tenant:{key}:…` cache and Redis keys for keys no tenant has. A leftover such as `tenants/acme/7/…`, written by an old `acme` with `tenancy::storage::path("7/…")`, would read as the files of a new `acme` whose primary key is `7`.
- **Cache and Redis.** Entries under the old names are no longer read. Most caches refill on their own. Copy any Redis data you keep for good (counters, lists) to the new names, then delete the old ones.
- **Throttles.** Counts start again from zero once, at deploy.
- **Channels.** Your `{tenant}.orders` channel patterns keep working: `{tenant}` now matches `acme@7`. Update your frontend to subscribe to the new names: pass it the names `tenancy::broadcast::channel` returns, or `tenancy::broadcast::prefix()` when it builds several. `prefix()` returns `"acme@7."` inside a tenant and `""` centrally, so `` `${prefix}orders` `` matches `channel("orders")`. A page still subscribed under the old name is refused.
- **Primary keys.** These helpers, `tenancy::broadcast::prefix`, and `tenancy::workflow::token` panic for a tenant whose primary key is empty, longer than 64 characters, or holds anything but ASCII letters, digits, `-`, and `_`. `Throttle` returns an error instead, and `TenantChannel` refuses the subscription. Integers, UUIDs, and ULIDs are fine. If your primary keys mix upper and lower case, such as NanoIDs, and your files are on a disk that ignores case (macOS and Windows file systems usually do), two tenants given the same key one after the other could get the same folder: keep such keys in one case.

### Work that names a tenant without its primary key

**Impact:** Low. Only work that was queued before 0.4.0, or whose context you build by hand, is affected.

A job that carries a tenant's key (`tenancy.tenant`) without its primary key (`tenancy.tenant_id`) now fails without running under `TenantAware` and `tenancy::queue::as_tenant`. The `tenancy::workflow` helpers panic in such work instead of treating it as central. Jobs dispatched since 0.4.0 carry both.

**What to search for:** `tenancy.tenant` and `add_hidden`. Dispatch inside `tenant.run(..)` instead of writing these values yourself, and drain queues left from before 0.4.0.

### Deleting a tenant waits for its work

**Impact:** Low.

`drop_database()` now closes the tenant's connections and waits up to `TENANCY_DROP_WAIT` seconds (default `30`) for work still using them. If work still holds one after that, nothing is dropped and it returns an error. Handle the error where you delete tenants, and try again later. See [Creating and dropping](/guide/tenants#creating-and-dropping).

## To 0.13 from 0.12

**Impact:** Low. There are no API changes. Three checks got stricter, and only matter if one of these is true for you:

- **`drop_database()` checks the database first.** It, and the commands that call it (`tenants:drop`, `tenants:migrate-fresh`, `tenants:pending-clear`), fail for a database that has a table named like your central tenants table, or that exists and can't be reached for the check (PostgreSQL and SQLite). Rename the table, or drop an unreachable database yourself once you've made sure it isn't your central database.
- **A duplicate key stops a tenant at once.** When a second row with a tenant's key appears, the first tenant stops right away rather than up to a minute later. Remove the duplicate and put a unique index on the key column.
- **`TENANCY_SCHEMA_ROLES=true` checks the role too.** Every recheck also checks the tenant's role, which adds one central query per tenant each `TENANCY_CHECK_INTERVAL`.

## To 0.12 from 0.11

### Naming a tenant's database

**Impact:** Medium, and only if your tenant model implements `database`.

`Tenantable::database` now names the column that holds the tenant's database name, instead of returning the name. The package needs the name to be data so it can ask your central database whether another tenant already uses it, and refuse a tenant that would share another's database.

**What to search for:** `fn database(&self)`

```rust
// Before
impl Tenantable for Tenant {
    fn database(&self) -> Option<String> {
        self.database_name.clone()
    }
}

// After
use tenancy::Database;

impl Tenantable for Tenant {
    fn database() -> Database<Self> {
        Database::column(Tenant::database_name)
    }
}
```

If you computed the name in Rust instead of reading a column, store it in a column first. If you only added a prefix, set `TENANCY_DATABASE_PREFIX` and drop the method. See [The tenant's database](/guide/tenants#the-tenants-database).

### Tenant databases are checked before they are used

**Impact:** Low for most applications. Read the list to see whether one of the cases is yours.

Before a tenant's connection pool is first used, and once a minute while it stays in use, the package now checks that the tenant's database is its own. A tenant that fails a check gets an error instead of a connection. See [How tenants are kept apart](/guide/isolation).

- **A tenant database with a table named like your central tenants table is refused.** The table is how the package recognizes your central database, or a copy of it. If your tenant migrations create a table with that name (for a `Tenant` model, `tenants`), rename it, or rename your central table.
- **Two tenants with the same key are refused.** Give the key's column a unique index if it has none.
- **Two tenants whose column names the same database are refused, even on different servers.** In 0.11 nothing checked this. Give each tenant a database name of its own.
- **A tenant whose database doesn't exist, or can't be reached, fails when work starts as it.** In 0.11, it failed at its first query, so a `run` that made no queries succeeded.

`TENANCY_CHECK_INTERVAL` sets how many seconds a tenant's open pool goes between checks. The default is `60`. Set it to `0` to check every time work starts as the tenant.

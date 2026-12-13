# Upgrading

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

Using a coding agent? See [Upgrading with a coding agent](/guide/upgrade-with-an-agent) for a prompt you can paste into it.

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

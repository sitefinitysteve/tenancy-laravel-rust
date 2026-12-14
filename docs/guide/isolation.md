# How tenants are kept apart

This page lists what the package guarantees for tenant isolation, what remains your application's responsibility, and how those guarantees are verified.

## What's guaranteed

These guarantees hold across all three [isolation modes](/guide/isolation-modes) (`rows`, `schema`, and `database`). See that page for the database-level limits specific to shared tables and schemas.

**Every piece of work is bound to one tenant for its entire lifetime.** A request, a job, or a `run` block enters a tenant scope once and never mutates it. Running code as another tenant starts a separate scope instead of switching the current one, so concurrent work for different tenants can run on the same threads without interfering.

This holds across all async control flow:

- Spawned tasks started with `laravel::task::spawn` keep their tenant, even after the parent task finishes.
- Interleaved futures (`join!`, `select!`, and async streams) each stay bound to their own tenant.
- Nested blocks (such as `acme.run` inside `globex.run` inside `acme.run`) each run in the tenant they specify.
- Database transactions stay on the database where they started. Calling `globex.run` inside a transaction on `acme`'s database does not join `acme`'s transaction.
- Panics, timeouts, and dropped futures clean up automatically, leaving the caller in its original scope.
- Streamed response bodies (such as file or CSV exports) continue reading from the tenant's database after the handler returns.

**Work that outlives its tenant never reaches the next tenant given its key.** A tenant can be deleted while some of its work is still running, such as a slow job, a spawned task, or a streamed export. Every connection pool a tenant opens gets a name no pool had before, and work keeps the name of the pool it started on. Once the tenant's pool is closed, as `drop_database()` does, that work's queries fail instead of reaching the database of a new tenant that reuses the key. `Tenant::current()` returns an error there rather than the new tenant.

**A tenant given a deleted tenant's key inherits nothing left under the old tenant's names.** `tenancy::cache::key`, `tenancy::redis::key`, `tenancy::storage::path`, `tenancy::broadcast::channel`, and the tenant [`Throttle`](/guide/central#rate-limits) put the tenant's primary key in every name beside its key (`tenant:acme:7:report`, `tenants/acme/7/`, `acme@7.orders`). The new tenant starts with an empty cache, no files, and its own throttle counts, and `TenantChannel` refuses it the old tenant's channels. A tenant whose primary key is empty, longer than 64 characters, or holds anything but ASCII letters, digits, `-`, and `_` makes these helpers, `tenancy::broadcast::prefix`, and `tenancy::workflow::token` panic (`Throttle` returns an error, and `TenantChannel` refuses), since such a key could make two names the same.

**A tenant's database is dropped only once its work is done with it.** `drop_database()` closes the tenant's pool, then waits up to `TENANCY_DROP_WAIT` (default: `30` seconds) for work still holding one of its connections, such as an open transaction. Past that, nothing is dropped and it returns an error. With shared tables, this is what stops a transaction that commits during the delete from leaving rows that a new tenant with the key would take for its own.

::: warning A gap in Laravel Rust 0.3
Laravel Rust 0.3 has a gap here that the package can't close. A query that was just starting to take a connection as the pool closed can still get one after `drop_database()` stopped waiting, so it may run after the tenant's rows or schema are gone. The window is a moment wide, and is wider for a connection that sat unused for a minute. With `rows` or `schema` isolation, such a late write could be left for a new tenant given the same key. Stop a tenant's work before you delete it, for example by putting it in maintenance mode and letting its requests and jobs finish, and don't give its key to a new tenant straight away. With a database for each tenant on PostgreSQL, the database is dropped with `WITH (FORCE)`, which ends such a connection.
:::

**Work that names a tenant without its primary key runs as no one.** A job or workflow step that carries a tenant's key and not its primary key can't be told apart from one dispatched by an earlier tenant with that key. A `TenantAware` job like that fails without running, and `tenancy::workflow` helpers panic rather than treat it as central.

**A tenant that's deleted isn't remembered by a lookup that was under way.** With `TENANCY_LOOKUP_CACHE` on, a request that read a tenant just before `drop_database()` ran doesn't put it back in the cache when it finishes.

**A burst of work checks a tenant once.** When a tenant's check is due and many requests arrive together, one runs the check and the rest wait for its answer, instead of each opening a connection of its own outside `TENANCY_MAX_CONNECTIONS`.

**Code outside the application context never guesses.** A task started with raw `tokio::spawn` loses the application context and the tenant along with it. Queries run there panic instead of falling back to the central database. `tenancy::cache::key`, `tenancy::redis::key`, `tenancy::storage::path`, `tenancy::broadcast::channel`, `tenancy::broadcast::prefix`, and `tenancy::workflow::token` also panic there rather than returning unprefixed shared names. Read-only helpers (`tenancy::key()` and `Tenant::current()`) simply return `None`.

**A tenant's connection works only for that tenant's work.** Every query and transaction on a tenant's connection is checked just before it runs: it has to come from work bound to that tenant's connection. A connection handle, model, or query builder kept from one tenant's work can't be used anywhere else. Another tenant's work, central work (including `tenancy::central` inside the tenant's own request), and a task started with raw `tokio::spawn` all get an error, and nothing reaches the database. The tenant's own work, and tasks it spawns with `laravel::task::spawn`, use it as usual. Tenants' connections are told apart by name (`tenant_acme#3`), so the application refuses to boot if one of your own connections has a name that starts with `tenant_` and contains `#`. Connections you open yourself with `db::manager().connect(..)` aren't tenants' connections, and aren't checked.

**A tenant's SQLite connection refuses statements that reach another database file.** SQLite lets any connection open another file the process can read: `ATTACH` joins your central database, or another tenant's, to the connection, and `VACUUM INTO` writes a copy of the tenant's database anywhere. The tenant's connection, the one tenant work gets from the database manager, refuses both, along with `DETACH`, before the statement runs. It reads the statement the way SQLite does: comments, quoted text and other statements before it don't hide it, and text SQLite couldn't read, or that holds a NUL character, is refused too. Only statements that are an `ATTACH` or `DETACH`, or a `VACUUM ... INTO`, are refused, so a column named `attach` works. SQLite's `load_extension()` stays turned off, as SQLite ships it. This can't be turned off. A connection your application configures and opens itself, under its own name, isn't checked: don't point one at a tenant's file.

**A database left behind never reaches a new tenant.** Each tenant's database or schema records the primary key of the tenant it was made for, in a `tenancy_identity` table. `create_database()` writes it only into a database that holds no tables yet, and every check before a tenant runs (the same checks as below, before a pool's first use and every `TENANCY_CHECK_INTERVAL`) confirms it. A database that names another tenant, or holds tables and names no one, is refused: by `create_database()`, by `run`, by `tenants:migrate`, and by `drop_database()`, which also won't drop it. So a tenant deleted without its database being dropped can't hand its data to the next tenant given its key, and a tenant row edited to point at another tenant's database can't use it. In schema isolation the record is written and read only through the central connection, so tenant roles can't touch it. This doesn't apply in `rows` isolation.

**With `TENANCY_DATABASE_USERS` on PostgreSQL, a tenant's connection can manage nothing beyond its own database.** Each tenant's connection signs in as a role of its own, with no powers of its own, that may connect only to the tenant's database (and databases open to `PUBLIC`, where it reads nothing that isn't granted to everyone). PostgreSQL then refuses its attempts to change another tenant's database, your central database, your application's role, or the server, however the SQL is written. See [A role for each tenant on PostgreSQL](/guide/isolation-modes#a-role-for-each-tenant-on-postgresql).

**No tenant can be pointed at central or system data.** A tenant database cannot share the central database's name (regardless of capitalization) or use a system database name like `postgres`. A tenant schema cannot be `public` or any schema in `TENANCY_SEARCH_PATH`. Creating, connecting to, and dropping a tenant database all enforce these checks. The database URL tenants' URLs are made from can't name another database or user in its query string (`dbname`, `user`, `password`), or open SQLite in memory (`mode=memory`), because Laravel reads those over the tenant's database in the URL.

**No tenant can use the central database, or a copy of it, under another name.** The name check can't see a second hostname for the same server, a symlinked SQLite file, or a restored backup. So before a tenant's connection pool is first used, the package asks the tenant's database whether it has a table or view with the name of your tenants table (`tenants`, for a `Tenant` model). A database that has one is the central database or a copy of it, and the tenant is refused. The package asks the database's catalog and reads no rows, so an old or empty copy is refused too. On PostgreSQL every schema of the tenant's database counts, so a copy that keeps its tables in a schema other than `public` is found. With `schema` isolation only the tenant's own schema counts, because the central tables share its database. A tenant whose database can't be reached or checked doesn't run. `drop_database()` asks too, so a tenant row pointed at a copy of your central database can't get it dropped. A database that doesn't exist has nothing to drop, and one that exists but can't be checked isn't dropped. This doesn't apply in `rows` isolation, where tenants share the central database by design.

**No two tenants share a database.** Two tenants with the same key would get the same connection and the same database, so a tenant whose key another tenant also has is refused. When your tenants keep their database names in a [column](/guide/tenants#the-tenants-database), a tenant whose database is already another tenant's, named by that tenant's column or by its key, is refused too. That holds even when the two tenants name different servers, because one server can be written many ways. The other tenants are read from your central database's writer, never a read replica that may be behind. Both checks run before a tenant's pool is first used, and before its database is created or dropped, so an edited row can't get another tenant's database dropped. When a second row with a tenant's key is found, the first tenant is checked again the next time it runs too, and is refused, rather than carrying on until its next check.

**Both checks are repeated while a tenant is in use, once a minute.** `TENANCY_CHECK_INTERVAL` is how many seconds a tenant's open pool goes between checks (default: `60`). With `TENANCY_CHECK_INTERVAL=0`, the checks run every time work starts as the tenant: each request, job, and `run`. That costs one query on the tenant's database and one to three on your central database each time. A tenant whose database name or server changes gets a new pool, which is checked before it is used, whatever the interval.

Here is what these checks don't catch:

- A tenant database that is replaced by a copy of your central database while its pool is open stays in use until the tenant's next check, up to `TENANCY_CHECK_INTERVAL` later.
- When a second tenant is pointed at a database, the second tenant is refused at once. The tenant that already had the database keeps running until its next check, and is refused from then on. Neither runs again until the rows are put right.
- A request or job that has already started is never interrupted. The checks run when work starts.
- A copy of your central database whose tenants table has been renamed or removed doesn't look like one.
- The checks rely on the tenant's key matching its model's `route_key`, which is the default.
- On MySQL and MariaDB, a database only lists the tables its user has a privilege on. The users the package makes with `TENANCY_DATABASE_USERS`, and any user that may use a whole database, see every table in it. A tenant whose server signs in as a user granted only some tables of a database could miss a tenants table among the rest.

Because a tenants table marks a database as the central one, your tenant migrations can't create a table with the same name as your central tenants table. Rename one of them.

**With `TENANCY_DATABASE_USERS=true`, MySQL tenant connections can only access their own database.** Each connection authenticates as a dedicated MySQL user with privileges limited to that database, so MySQL rejects SQL referencing another tenant's database or your central database.

**`tenancy::storage::asset` only serves public files on the tenant's own domain.** It returns `404` on central domains, refuses files outside the tenant's `public/` folder, and blocks path traversal attempts.

**Database search stays inside the tenant.** With Laravel's default `database` search driver, searches run inside a tenant context only return that tenant's rows.

**Tenant schema dumps contain no tenant data.** `tenants:dump` exports only the schema and the `migrations` table, never application rows.

**A tenant's domain never runs the central application.** Tenant identification runs globally on every request regardless of route group, and any host that is neither a central domain nor a known tenant returns `404`. With [strict mode](/guide/central#strict-mode), unscoped work cannot query any database at all.

**Tenant lookup requires an exact, valid key.** Unknown subdomains return `404`. Keys containing uppercase letters, spaces, or slashes return `404` without even querying the database. Central domains always remain central no matter what tenant keys exist.

**Reserved keys never resolve to a tenant.** A request naming a [reserved key](/guide/identification#reserved-keys) (from the built-in list, `TENANCY_RESERVED_KEYS`, or the first label of a central domain nested under another) returns `404` by subdomain, path, or header before any database lookup. `create_database()` and `tenants:pending-create` also refuse to provision a tenant with a reserved key.

**Sessions stay bound to the tenant where they started**, across [every session driver](/guide/identification#sessions). A session records the tenant's primary key as well as its key, so it isn't taken over by a later tenant that reuses a deleted tenant's key. A session that names a key without a primary key, as one from before 0.8 does, is treated as another tenant's and replaced.

**Impersonation tokens stay bound to their tenant and cannot outlive it.** Each token stores the tenant's primary key (`tenant_id`) alongside its key, works once, and expires by Laravel's clock (`laravel::now()`). A token issued for a deleted tenant is refused at a later tenant that reused the same key, and attempting to redeem a token on the wrong tenant consumes it immediately. The table keeps only a hash of each token, and a token only redirects to a path on the tenant's own domain. `sign_in` and `impersonation::url` refuse a user model kept on a connection of its own, such as `central`, so a token only ever signs in one of the tenant's own users.

**A tenant's signed URL works only at that tenant.** `tenancy::url::signed_route` and `temporary_signed_route` put the tenant's primary key in the signature, and a request that brings the URL to another tenant, or to a later tenant given the same key, is refused with a `403` when its tenant is identified. On a central domain, a tenant's signed URL reaches no route that would run centrally: it's refused with a `403` unless the route identifies its tenant by path. Signing for a route whose own path has a `{_tenant}` parameter is an error. The application refuses to boot when `APP_SIGNED_URL_IGNORE` leaves the tenant out of the signature.

**A tenant's settings are its own.** [Settings](/guide/tenants#settings) belong to the tenant's primary key, so a later tenant given a deleted tenant's key reads none of them, and they're deleted with the tenant. `tenancy::settings()` in central work is an error, never another tenant's settings. On MySQL the table compares tenants' primary keys exactly, so `Acme` never reads `acme`'s settings.

**A closing tenant is deleted only once it's due, and only it.** `tenants:prune` locks each due tenant's row and checks it's still due before deleting it, so a tenant reopened in the meantime is kept. Its database is dropped after its row, through the same checks as `drop_database()`, so a database another tenant now claims isn't dropped. Closing is refused with shared tables (`TENANCY_ISOLATION=rows`), where a key would be free again before the tenant's rows were gone.

**`tenants:run` runs each tenant's command as that tenant.** Each tenant gets a scope of its own, one after another, as `run` does.

**Event listeners run centrally, with the tenant they're about.** The package's [events](/guide/tenants#events) carry the tenant read by its primary key, and their listeners run in the central context, so a listener acts for the tenant it was told about and no other.

**Internal errors do not tell API clients how tenants are kept.** Internal failures (such as a bad database name or connection setup error) return `laravel::Error::msg` rather than an HTTP abort message, so Laravel redacts them to a generic `Server Error` when `APP_DEBUG=false`.

**Tenant jobs and workflow runs wait in the central database**, where your workers poll for them. A `TenantAware` job runs as its tenant on every retry attempt, and checks the tenant's primary key so it never runs under a newer tenant that reused the same key. Runs started with `tenancy::workflow::start` and tokens built with `tenancy::workflow::token` carry both the tenant's key and primary key; `tenancy::workflow::find` and `tenancy::workflow::waiting_for` return only runs owned by the current tenant (or runs no tenant started, when called centrally).

**With `TENANCY_SCHEMA_ROLES=true`, the package only uses roles under `TENANCY_DATABASE_PREFIX` and refuses privileged existing roles.** A role name must start with `TENANCY_DATABASE_PREFIX` and cannot be the role your application signs in as. When creating, connecting to, or dropping a tenant, any existing role of that name that has privileges of its own (such as `SUPERUSER` or `CREATEROLE`) or belongs to another role is refused, and so is one that can sign in, unless it carries the mark the package gives the roles it makes for that tenant. PostgreSQL does not record who made a role, so dedicate `TENANCY_DATABASE_PREFIX` to tenant roles.

**With `TENANCY_SCHEMA_USERS=true` as well, a tenant's connection can't switch its way into another schema.** It signs in as the tenant's own role, so `RESET ROLE`, `SET SESSION AUTHORIZATION`, `RESET ALL`, and `DISCARD ALL` leave it as the tenant's role, in the tenant's schema. Without it, a connection signs in as your application's role, and a statement that resets the role reaches every schema. See [A user for each tenant](/guide/isolation-modes#a-user-for-each-tenant).

**Synced resources only reach attached tenants and flow one way.** In `database` and `schema` isolation (`TENANCY_ISOLATION=rows` is refused at boot), only tenants explicitly attached to a central record receive a copy; unattached tenants receive nothing. At boot, the package verifies that the central model is pinned to the central connection, `TenantModel` is not pinned to central, and `columns()` is non-empty and excludes the copy's primary key and link column; unregistered models fail closed if you call `attach`, `detach`, `attached_tenants`, or `tenancy::sync::resync` on them. Memberships store the tenant's primary key alongside its key, so a later tenant that reuses a deleted tenant's key never receives old copies, and a tenant whose key changes keeps its own. Rolled-back central writes never sync, because membership marks roll back with the transaction and sync jobs dispatch only after commit. See [Syncing resources](/guide/syncing).

## What's yours to do

Laravel Rust does not yet provide hooks for a package to enforce these automatically. Each item links to the guide that covers it:

- Give your tenant key's column a unique index, and the column that names a tenant's database too, if you have one. The package refuses tenants that share a key or a database when it checks them, but an index refuses the row when it is saved. See [Tenants](/guide/tenants#the-tenant-key).
- Add `TenantAware` to every job that touches tenant data. Without it, the job runs against the central database (a worker logs a warning when this happens). See [Queues](/guide/queues).
- Pass IDs, not model instances, to tenant jobs. Model payloads are reloaded from the central database before the job enters the tenant's context. See [Queues](/guide/queues#give-jobs-ids-not-models).
- Wrap tenant queries inside a job's `failed` hook in `tenancy::queue::as_tenant`. See [Queues](/guide/queues#the-failed-hook).
- For durable workflows, wrap each step that touches tenant data in `tenancy::queue::as_tenant`, start tenant runs with `tenancy::workflow::start`, build wait tokens and `unique` keys with `tenancy::workflow::token`, and look up runs with `tenancy::workflow::find` or `tenancy::workflow::waiting_for`. `laravel::workflow::cancel(id)` cancels by raw ID without checking ownership, so call `tenancy::workflow::find(id)` first. See [Queues](/guide/queues#workflows).
- With `rows` or `schema` isolation, connect to PostgreSQL directly or through a pooler in session mode. Each tenant's connection names its tenant, search path, or role once when it opens, and a pooler in transaction mode hands that connection to other clients. See [Isolation modes](/guide/isolation-modes#connections).
- With Laravel's `database` feature flag store in `database` or `schema` isolation, a flag's value follows the current connection: add `laravel::feature::table!()` to your tenant migrations so tenant values stay in the tenant's database and central values stay in the central one. In `rows` mode, with `DB_FEATURE_CONNECTION` set, or with `FEATURE_STORE=memory` or a custom shared store, every tenant shares one store, so include the tenant in each flag's scope yourself.
- Prefix keys on shared cache stores (like Redis) with `tenancy::cache::key`. See [Cache](/guide/cache).
- Prefix Redis keys with `tenancy::redis::key`. See [Cache](/guide/cache#redis).
- Use the `database` search driver for tenant models. Meilisearch, Typesense, and Turbopuffer share a single index across tenants. With semantic search, leave `SEARCH_QUEUE` off. See [Search](/guide/search).
- Prefix tenant file paths on shared disks with `tenancy::storage::path`. See [Files and URLs](/guide/files-and-urls).
- Prefix broadcast channel names with `tenancy::broadcast::channel` and require `TenantChannel` in channel authorization handlers. All tenants share one Reverb server, so `TenantChannel` blocks a user on one tenant from subscribing to another tenant's channel. See [Broadcasting](/guide/broadcasting).
- Add `ScopeSessions` to path-identified routes when each tenant has its own users. See [Tenant identification](/guide/identification#sessions-with-path-identification).
- Wrap the work of a notification channel of your own that touches tenant data, such as an in-app inbox, in `tenancy::queue::as_tenant`. Laravel queues each notification's delivery as a job of its own, without `TenantAware`. See [Queues](/guide/queues#notifications-and-mail).
- Implement `claim_pending` with a single conditional update so concurrent sign-ups cannot claim the same pending tenant. See [Pending tenants](/guide/tenants#pending-tenants).
- Use the database cache driver when tenants have their own users, because Laravel stores password reset tokens in the cache keyed by user ID. See [Cache](/guide/cache#what-laravel-keeps-in-the-cache-for-you).
- Do not copy `users` rows with their password hashes between tenants. If two tenants have identical user rows and password hashes, anyone with the password on one tenant can sign in on the other.
- Call `tenancy::sync::resync(..)` (or run `laravel tenants:sync`) after quiet writes, bulk query writes, or raw SQL on a synced central model, and add the optional `Hooks` guards on the copy model if you want to prevent accidental local edits to synced columns (guards protect the copy's integrity rather than isolation, and `tenants:sync` repairs any drift). See [Syncing resources](/guide/syncing#bulk-writes-and-repairing-drift).
- Before you give a deleted tenant's key to a new tenant, let the old tenant's jobs and requests finish in every process, and wait out `TENANCY_LOOKUP_CACHE`. A process other than the one that deleted the tenant keeps its pools until its work ends. See [What the tests don't prove](/guide/proof#what-the-tests-don-t-prove).
- Authorize the caller for the tenant. Identification selects a database; it does not prove the caller has permission to use it. This is especially important for [header](/guide/identification#a-header-that-names-the-tenant) and [origin](/guide/identification#the-page-that-made-the-request) identification.

## Middleware around identification

The provider registers tenant identification in your global middleware right after Laravel's built-in middleware. Global middleware you `append` runs after identification, inside the tenant's context, before and after the route handler.

Global middleware you `prepend` runs around identification instead: both before the tenant is identified and after the response returns, it runs on the central database with `tenancy::key()` returning `None`. However, it still shares the same request context with the tenant portion of the request, which has three consequences:

- Jobs dispatched from prepended middleware still inherit the request's tenant. Wrap central dispatches in `tenancy::central(..)` to detach them.
- Values memoized with `laravel::once` or `laravel::cache::memo()` last for the whole request, on both sides of identification: a value prepended middleware memoized before identification is what the tenant's handler gets, and a value the handler memoized is what prepended middleware gets after the response. Never read the same memoized key on both sides, and avoid querying the database in prepended middleware. Two tenants never share one: a request is only ever bound to one tenant.
- Log lines written in prepended middleware still include the tenant tag, which is usually what you want for request logging.

## How it's tested

`tests/isolation.rs` has a regression test for every guarantee on this page, except those of features with test files of their own: `tests/sync.rs` for synced resources, `tests/signed.rs` for signed URLs, `tests/settings.rs` for settings, `tests/closing.rs` for closing tenants, `tests/events.rs` for events, `tests/http.rs` for impersonation, and `tests/commands.rs` for `tenants:run`. `tests/load.rs` puts them under load: many tenants at once on few connections, work on several threads, and bursts of requests, jobs, checks, and reused keys. The test suite deliberately creates `projects` and `members` tables in the central database with the same names as the tenants' tables: if any query accidentally strays to the central database, it returns central rows and fails the test immediately.

The full suite runs on SQLite, PostgreSQL, and MySQL, including a test that starts a real queue worker and verifies that both a tenant job and its `failed` hook execute against the right tenant database.

[The tests behind each guarantee](/guide/proof) links every guarantee to the tests that prove it, and says how to run them yourself.

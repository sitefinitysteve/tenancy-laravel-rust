# How tenants are kept apart

This page says what the package guarantees, what it leaves to you, and how each guarantee is tested.

## What's guaranteed

This page holds whichever way you [keep tenants' data apart](/guide/isolation-modes): shared tables, a schema each, or a database each. Shared tables and schemas each have limits of their own, which that page lists.

**A piece of work runs as one tenant, from start to finish.** A request, a job, or a `run` block is bound to its tenant once and never changes. Running as another tenant starts a separate piece of work instead of switching the current one, so two tenants' work can run at the same moment, on the same thread, without seeing each other.

That holds through everything async code does:

- **Spawned tasks** keep their tenant when you spawn them with `laravel::task::spawn`, even after the code that spawned them has finished.
- **Interleaved work**, with `join!`, `select!`, or a stream of futures, stays on each future's own tenant.
- **Nested blocks**, such as `acme.run` inside `globex.run` inside `acme.run`, each run as the tenant they name.
- **Transactions** stay in the database they began in. A `globex.run` block inside a transaction on `acme`'s database isn't part of that transaction.
- **A panic, a timeout, or a dropped future** leaves nothing behind. The caller is back where it was.
- **A response body read after the request**, such as a streamed export, is read on the tenant's database.

**Work with no tenant doesn't guess.** A task started with a bare `tokio::spawn` leaves the application behind, and the tenant with it. A query there panics. It never falls back to the central database. `tenancy::cache::key`, `tenancy::redis::key`, `tenancy::storage::path`, and `tenancy::broadcast::channel` panic there too, where they would otherwise return a name every tenant shares. `tenancy::key()` and `Tenant::current()` only answer a question, so there they answer `None`.

**No tenant can be pointed at the central application's data.** A tenant's database can't have the central database's name, however it's capitalized, or the name of a database the server keeps for itself, such as `postgres`. A tenant's schema can't be `public`, or a schema on `TENANCY_SEARCH_PATH`. Creating, connecting to, and dropping a tenant's database all refuse.

**With `TENANCY_DATABASE_USERS`, a MySQL tenant's connection reaches its own database and no other.** It signs in as a user of the tenant's own, so SQL that names another tenant's database, or yours, is refused by MySQL.

**A tenant's files are served only from its public folder, and only on its own domain.** `tenancy::storage::asset` serves nothing on a central domain, nothing outside the tenant's `public` folder, and no path that leaves it.

**A search inside a tenant finds only the tenant's rows**, with Laravel's default `database` search engine.

**A tenant schema dump holds no tenant's rows.** Every new tenant is built from it, so it holds the schema and the `migrations` table, and nothing else.

**A tenant's domain never runs the central application.** The tenant is identified on every request, whichever group its route is in, or none. A host that's neither a central domain nor a tenant's gets a `404`. With [strict mode](/guide/central#strict-mode), work that has lost its tenant reaches no data at all.

**A request reaches a tenant only by naming it exactly.** A subdomain that isn't a tenant gets a `404`. A key with a capital letter, a space, or a slash gets a `404` without a query. A central domain is always central, whichever tenants exist.

**A session stays in the tenant it began in**, with [every session driver](/guide/identification#sessions).

**A tenant's jobs wait in the central database**, where your workers look for them, and a job with `TenantAware` runs as its tenant on every attempt, and never as a later tenant that was given the same key.

## What's yours to do

Laravel Rust has no hook for a package to do these for you. Each one links to the page that covers it.

- **Add `TenantAware` to every job that touches tenant data.** Without it, the job runs on the central database. A worker logs a warning when that happens. See [Queues](/guide/queues).
- **Give a tenant's jobs IDs, not models.** A model in a job is reloaded from the central database before the job is on the tenant's. See [Queues](/guide/queues#give-jobs-ids-not-models).
- **Wrap a `failed` hook's tenant work in `TenantAware::run`.** See [Queues](/guide/queues#the-failed-hook).
- **Name the tenant in keys on a shared cache.** Redis and the other stores that aren't a database hold one value for each key. See [Cache](/guide/cache).
- **Name the tenant in Redis keys** with `tenancy::redis::key`. See [Cache](/guide/cache#redis).
- **Search tenants' models with the `database` engine.** Meilisearch, Typesense, and Turbopuffer share one index between tenants. See [Search](/guide/search).
- **Give each tenant a directory on a shared disk.** See [Files and URLs](/guide/files-and-urls).
- **Name the tenant in broadcast channels, and take `TenantChannel` in their handlers.** Every tenant shares your Reverb server, and a user on one tenant's domain can ask to join another tenant's channel by name. `TenantChannel` refuses that, in the handlers that take it. See [Broadcasting](/guide/broadcasting).
- **Add `ScopeSessions` to path-identified routes** when each tenant has users of its own. See [Tenant identification](/guide/identification#sessions-with-path-identification).
- **Claim pending tenants with one conditional update.** `pull_pending` gives each tenant to one sign-up only when your `claim_pending` changes the row just while it's still pending. See [Pending tenants](/guide/tenants#pending-tenants).
- **Use the database cache store when tenants have users of their own.** Laravel keeps password reset tokens in the cache under the user's ID. See [Cache](/guide/cache#what-laravel-keeps-in-the-cache-for-you).
- **Don't copy users between tenants with their password hashes.** Two tenants whose `users` rows are the same, hash and all, share a password, and whoever has it at one can sign in at the other. That's true of any application, and no session check can change it.
- **Check that the caller may act for the tenant.** Identification chooses a database. It isn't authorization. This matters most for [header](/guide/identification#a-header-that-names-the-tenant) and [origin](/guide/identification#the-page-that-made-the-request) identification, where the caller names the tenant.

## Middleware around identification

The provider identifies the tenant in your global middleware, after Laravel's own. A global middleware you append runs after it, as the request's tenant, before and after the rest of the request. What it reads, memoizes, and dispatches is the tenant's.

A global middleware you `prepend` runs around identification instead. Before the request reaches a tenant, and again once the response comes back, it's on the central database, and `tenancy::key()` is `None` there. It still shares the request's context with the tenant's part of the request, and three things follow:

- **A job dispatched there still carries the request's tenant.** Wrap central work in `tenancy::central(..)`, which leaves the tenant behind entirely.
- **Memoized values cross over.** A value memoized with `laravel::once`, or read through `laravel::cache::memo()`, before the tenant is identified is served to the tenant's handler. Don't read the database in a middleware you put ahead of identification.
- **Log lines there still name the tenant**, which is what you want from a request log.

## How it's tested

The package's `tests/isolation.rs` has a test for each guarantee above. The central database in those tests has a table with the same name as a tenant's, so a query that strays there finds rows and fails the test, where it would otherwise fail quietly.

The suite runs on SQLite, PostgreSQL, and MySQL. One test starts a real queue worker, and checks that each tenant's job, and its `failed` hook, ran on its own database.

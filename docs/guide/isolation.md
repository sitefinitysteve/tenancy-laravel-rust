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

**Code outside the application context never guesses.** A task started with raw `tokio::spawn` loses the application context and the tenant along with it. Queries run there panic instead of falling back to the central database. `tenancy::cache::key`, `tenancy::redis::key`, `tenancy::storage::path`, and `tenancy::broadcast::channel` also panic there rather than returning unprefixed shared names. Read-only helpers (`tenancy::key()` and `Tenant::current()`) simply return `None`.

**No tenant can be pointed at central or system data.** A tenant database cannot share the central database's name (regardless of capitalization) or use a system database name like `postgres`. A tenant schema cannot be `public` or any schema in `TENANCY_SEARCH_PATH`. Creating, connecting to, and dropping a tenant database all enforce these checks.

**With `TENANCY_DATABASE_USERS=true`, MySQL tenant connections can only access their own database.** Each connection authenticates as a dedicated MySQL user with privileges limited to that database, so MySQL rejects SQL referencing another tenant's database or your central database.

**`tenancy::storage::asset` only serves public files on the tenant's own domain.** It returns `404` on central domains, refuses files outside the tenant's `public/` folder, and blocks path traversal attempts.

**Database search stays inside the tenant.** With Laravel's default `database` search driver, searches run inside a tenant context only return that tenant's rows.

**Tenant schema dumps contain no tenant data.** `tenants:dump` exports only the schema and the `migrations` table, never application rows.

**A tenant's domain never runs the central application.** Tenant identification runs globally on every request regardless of route group, and any host that is neither a central domain nor a known tenant returns `404`. With [strict mode](/guide/central#strict-mode), unscoped work cannot query any database at all.

**Tenant lookup requires an exact, valid key.** Unknown subdomains return `404`. Keys containing uppercase letters, spaces, or slashes return `404` without even querying the database. Central domains always remain central no matter what tenant keys exist.

**Sessions stay bound to the tenant where they started**, across [every session driver](/guide/identification#sessions).

**Tenant jobs wait in the central queue**, where your workers poll for them. A `TenantAware` job runs as its tenant on every retry attempt, and checks the tenant's primary key so it never runs under a newer tenant that reused the same key.

## What's yours to do

Laravel Rust does not yet provide hooks for a package to enforce these automatically. Each item links to the guide that covers it:

- Add `TenantAware` to every job that touches tenant data. Without it, the job runs against the central database (a worker logs a warning when this happens). See [Queues](/guide/queues).
- Pass IDs, not model instances, to tenant jobs. Model payloads are reloaded from the central database before the job enters the tenant's context. See [Queues](/guide/queues#give-jobs-ids-not-models).
- Wrap tenant queries inside a job's `failed` hook in `TenantAware::run`. See [Queues](/guide/queues#the-failed-hook).
- Prefix keys on shared cache stores (like Redis) with `tenancy::cache::key`. See [Cache](/guide/cache).
- Prefix Redis keys with `tenancy::redis::key`. See [Cache](/guide/cache#redis).
- Use the `database` search driver for tenant models. Meilisearch, Typesense, and Turbopuffer share a single index across tenants. See [Search](/guide/search).
- Prefix tenant file paths on shared disks with `tenancy::storage::path`. See [Files and URLs](/guide/files-and-urls).
- Prefix broadcast channel names with `tenancy::broadcast::channel` and require `TenantChannel` in channel authorization handlers. All tenants share one Reverb server, so `TenantChannel` blocks a user on one tenant from subscribing to another tenant's channel. See [Broadcasting](/guide/broadcasting).
- Add `ScopeSessions` to path-identified routes when each tenant has its own users. See [Tenant identification](/guide/identification#sessions-with-path-identification).
- Implement `claim_pending` with a single conditional update so concurrent sign-ups cannot claim the same pending tenant. See [Pending tenants](/guide/tenants#pending-tenants).
- Use the database cache driver when tenants have their own users, because Laravel stores password reset tokens in the cache keyed by user ID. See [Cache](/guide/cache#what-laravel-keeps-in-the-cache-for-you).
- Do not copy `users` rows with their password hashes between tenants. If two tenants have identical user rows and password hashes, anyone with the password on one tenant can sign in on the other.
- Authorize the caller for the tenant. Identification selects a database; it does not prove the caller has permission to use it. This is especially important for [header](/guide/identification#a-header-that-names-the-tenant) and [origin](/guide/identification#the-page-that-made-the-request) identification.

## Middleware around identification

The provider registers tenant identification in your global middleware right after Laravel's built-in middleware. Global middleware you `append` runs after identification, inside the tenant's context, before and after the route handler.

Global middleware you `prepend` runs around identification instead: both before the tenant is identified and after the response returns, it runs on the central database with `tenancy::key()` returning `None`. However, it still shares the same request context with the tenant portion of the request, which has three consequences:

- Jobs dispatched from prepended middleware still inherit the request's tenant. Wrap central dispatches in `tenancy::central(..)` to detach them.
- Values memoized with `laravel::once` or `laravel::cache::memo()` before identification carry over into the tenant's handler. Avoid querying the database in prepended middleware.
- Log lines written in prepended middleware still include the tenant tag, which is usually what you want for request logging.

## How it's tested

`tests/isolation.rs` has a regression test for every guarantee on this page. The test suite deliberately creates a `projects` table in the central database with the same name as the tenant table: if any query accidentally strays to the central database, it returns central rows and fails the test immediately.

The full suite runs on SQLite, PostgreSQL, and MySQL, including a test that starts a real queue worker and verifies that both a tenant job and its `failed` hook execute against the right tenant database.

# Design decisions

This page explains why the package is built the way it is. Every decision follows one rule: **tenants never see each other's data, and whenever the package cannot tell whose data a piece of work belongs to, it fails loudly.**

## A tenant is a scope, not a switch

Tenancy for Laravel switches the application to a tenant and switches it back when done. That works in PHP because a process handles one request at a time. A Laravel Rust server handles many requests concurrently on the same threads, so switching global state would bleed across requests.

Here, each piece of work (a request, a job, or a `run` block) is bound to one tenant for its entire lifetime. Running code as another tenant starts a separate scope rather than mutating the current one. There is no `initialize()` and no `end()`, so there is nothing you can forget to undo.

## Every host is central, a tenant's, or nobody's

Early versions of this package identified tenants inside the `web` and `api` middleware groups. That meant routes outside those groups (such as package routes) ran as the central application even on a tenant's domain.

Which tenant a request belongs to is a property of its host, not its route group. Identification therefore runs in global middleware so no route can skip it. Any host that is neither a central domain nor a known tenant returns `404`: your central application never responds on an unrecognized hostname. This replaces Tenancy for Laravel's `PreventAccessFromUnwantedDomains` without requiring you to remember a middleware.

Header and `Origin` identification are the exception: they only apply on `api` routes, because browsers attach cookies and sessions to `web` routes, and letting a header pick the tenant there would let a cross-site request target another tenant's data with an active session.

## Central is the default connection

Tenancy for Laravel uses a separate `central_connection` setting and a `CentralConnection` trait, which often leads to connection names that vary across environments.

Here, your central database stays your default connection (`DB_CONNECTION`), and central models pin themselves to it with Laravel's own `#[model(connection = "..")]`. Having one connection name and one pool means central transactions span all central models, and built-in tools like `migrate`, `db:seed`, and `refresh_database` target central automatically.

## Strict mode parks the default connection

The tradeoff with central being the default connection is that code which accidentally loses its tenant context falls back to central data. The obvious alternative is a second connection: a named central connection alongside a default connection that fails. We built that first and replaced it for three reasons:

- Two names for the central database meant two separate pools, so transactions on one did not cover the other.
- Every application had to configure a dummy connection whose only purpose was to fail.
- `refresh_database` prepares the default connection's database, so the safeguard had to be disabled in tests, right where you want it most.

Instead, `TENANCY_STRICT=true` renames the default connection *after* Laravel initializes the database, pointing it at a nonexistent connection name while leaving your central connection untouched. Any query run outside both a tenant context and `tenancy::central(..)` fails, and because Laravel's error message includes the missing connection name, the error itself tells you what to do: *run this as a tenant, or inside `tenancy::central(..)`*.

It takes a single environment variable, requires no extra config code, and behaves identically in tests and production.

## Central can leave `public`

In schema-per-tenant mode, a tenant's search path cannot include the schema holding your central tables, or a missing tenant table would silently fall back to the central table of the same name. When central tables live in `public`, that rules out `public`, which is where PostgreSQL installs extensions by default.

`TENANCY_CENTRAL_SCHEMA` moves central tables into their own schema. The isolation rule stays the same (the central schema is never allowed on a tenant's search path), while `public` becomes safe for extensions again. The provider creates the central schema itself, because a migration cannot create the schema that holds its own `migrations` table.

## Sessions belong to where they began

Browsers send session cookies to whatever matching host receives them, and shared session stores hold every tenant's sessions together. To keep them apart, each session stores the tenant key where it was created. If a request presents that session to a different tenant or to a central domain, the package replaces it with a fresh empty session. State-changing requests are refused the way a stale CSRF token is (`403`, with an `X-CSRF-Error: token-mismatch` header), because they were built for the original session.

## Names follow Laravel, then Tenancy for Laravel

Where Laravel Rust already has a naming convention, this package follows it: `strict`, `TenantAware` alongside `Queueable`, `RequireTenant` alongside `RequireVerifiedEmail`, and `Current<Tenant>` alongside `Authenticated<User>`. Where Laravel has no counterpart, the package keeps Tenancy for Laravel's names: `run`, `central`, `ScopeSessions`, and `tenants:migrate`. See [Coming from stancl/tenancy](/guide/coming-from-stancl) for the full mapping.

## What the package won't guess

Laravel Rust does not yet provide hooks for a package to attach middleware to every job, scope every cache store, or intercept how jobs reload models. Wherever that is the case, this package gives you an explicit one-liner and documents the gap clearly rather than shipping a brittle approximation that fails silently. See [How tenants are kept apart](/guide/isolation) for the complete list.

# The central application

Your central application is everything that does not belong to a single tenant: your marketing site, sign-up flow, admin panel, and the `tenants` table itself. This page explains where central code runs and how to prevent unscoped code from accidentally hitting your central database.

## Where central code runs

Every incoming host falls into one of three buckets:

| Host | Request runs as |
| --- | --- |
| One of your [central domains](/guide/identification#how-a-request-is-identified) | Central application |
| A tenant's subdomain or custom domain | That tenant |
| Anything else | Rejected with `404` |

The service provider enforces this in global middleware, so it covers every route: `web`, `api`, package routes, and ungrouped routes. Routes cannot opt out. On `acme.example.com`, every route runs as `acme`. On an unknown host (such as a nonexistent subdomain or a deleted tenant's domain), every route returns `404`.

If your central app is reachable under more than one hostname (such as `www.example.com`, or `127.0.0.1` in local development), list them all in `TENANCY_CENTRAL_DOMAINS`. Laravel's built-in health check (`routing.health("/up")`) responds on any host.

Console commands, scheduled tasks, and jobs dispatched outside a tenant run in the central context by default. Inside tenant code, use [`tenancy::central`](/guide/running-as-a-tenant#reaching-the-central-database) when you need to query the central database.

## Strict mode

Turn strict mode on in every new application: the [installation guide](/guide/installation#turn-on-strict-mode) does, and `tenants:check` warns while it's off. By default, code with no tenant context runs against your central database. That requires the least setup, but it has a downside: if code *accidentally* loses its tenant context (for example, a job that forgot [`TenantAware`](/guide/queues)), it silently queries your central database instead. If the central database happens to have a table with the same name (such as `users`), those queries succeed against the wrong data.

Strict mode makes unscoped work fail instead:

```ini
TENANCY_STRICT=true
```

With strict mode enabled, every piece of code runs in one of three explicit states:

| State | What runs here | Database & helper behavior |
| --- | --- | --- |
| Tenant | Tenant requests, `tenant.run(..)`, and `TenantAware` jobs dispatched by a tenant | Queries hit the tenant's database; helpers prefix with the tenant key |
| Central | Requests to a central domain, `tenancy::central(..)`, and `TenantAware` jobs dispatched centrally | Queries hit the central database; helpers return unprefixed names |
| Unscoped | Everything else (plain commands, scheduled tasks, jobs without `TenantAware`, workflow steps without `tenancy::queue::as_tenant`) | Queries fail with an error telling you to run as a tenant or wrap in `tenancy::central(..)`. `tenancy::cache::key`, `tenancy::redis::key`, `tenancy::storage::path`, `tenancy::broadcast::channel`, `tenancy::broadcast::prefix`, and `tenancy::workflow::token` panic instead of returning shared names, and a [tenant cache store](/guide/cache#tenant-stores) returns an error |

You do not need an extra database connection. Your central connection stays your default `DB_CONNECTION` with a single pool, and your central models stay pinned to it by name.

What changes when you turn on strict mode:

- Run central migrations and seeders with an explicit connection name: `laravel migrate --database central` (using your central connection's name).
- Wrap central queries in console commands and scheduled tasks inside `tenancy::central(..)`, since commands start unscoped. The built-in `tenants:*` commands already do this.
- Add `TenantAware` to every job, including central ones. A `TenantAware` job dispatched with no tenant runs in the central context, while a job without `TenantAware` fails. That guarantees a tenant job that forgets `TenantAware` fails loudly instead of touching central tables.
- Wrap workflow steps in `tenancy::queue::as_tenant`. A workflow's `handle` and its unwrapped steps start unscoped and fail. See [Queues](/guide/queues#workflows).
- The scheduler takes the overlap locks of `without_overlapping` and `on_one_runner` unscoped, so they fail on a store on the default connection, such as Laravel's `database` store as it comes, and on a [tenant store](/guide/cache#tenant-stores), and those tasks don't run. That includes the provider's own scheduled `tenants:prune` and `provisioning:dispatch`. Give the scheduler a `database` store on the central connection by name, or Laravel's `redis` store, as [The scheduler](/guide/cache#the-scheduler) shows.
- With a tenant store as your default cache, Laravel's queue worker can't release a central unique job's lock, `queue:restart`, `queue:pause` and `queue:continue` fail, and `max_errors` counts nothing. See [Strict mode](/guide/cache#strict-mode) in the cache guide.

Strict mode works with Laravel's `refresh_database` in tests, so your tests enforce the exact same rules as production.

## Central in a schema of its own

When using [a schema for each tenant](/guide/isolation-modes#a-schema-for-each-tenant) on PostgreSQL, you can move your central tables into their own schema so `public` stays free for extensions:

```ini
TENANCY_CENTRAL_SCHEMA=central
TENANCY_SEARCH_PATH=public
```

The provider creates the `central` schema and sets your central connection's search path to `central`, followed by `TENANCY_SEARCH_PATH`. Your central migrations then create their tables in `central` on both new and existing databases.

With central tables out of `public`, `schema` tenants can safely include `public` on their search path, so extensions installed in `public` (like `pg_trgm`) work for every tenant without being relocated. In `schema` mode, tenants are still blocked from using the central schema or adding it to their search path.

With [shared tables](/guide/isolation-modes#shared-tables) (`TENANCY_ISOLATION=rows`), the shared tables live in the central schema, so tenant connections use it as their search path too.

When using `TENANCY_CENTRAL_SCHEMA`, do not replace the central connection in your app configuration; modify the one the package gives you.

## Rate limits

Laravel's built-in `Throttle` middleware tracks request counts by user ID or client IP in your default cache store. With a [tenant store](/guide/cache#tenant-stores) as your default, each tenant's counts are its own. With the database cache driver in `database` or `schema` isolation, each tenant gets its own cache table automatically. On a shared cache store like Redis, user `1` at one tenant and user `1` at another tenant would share the same counter.

Use the package's `Throttle` middleware instead. It accepts the same limits (including `per_second`, `per_minute`, `per_hour`, `per_day`, and `per(max, span)` with Laravel's spans) and isolates counters per tenant on every cache store:

```rust
use laravel::time::ToSpan;
use tenancy::http::Throttle;

route.post("/messages", messages::store).middleware(Throttle::per_minute(60));
route.post("/exports", exports::store).middleware(Throttle::per(5, 10.minutes()));
```

If you call `laravel::rate_limit` directly, prefix the key with `tenancy::cache::key`:

```rust
let key = tenancy::cache::key(&format!("login:{}", user.id));
```

### Login attempts

To verify credentials without signing anyone in (for example, on an API route or before checking extra account rules), call `auth.validate(&email, &password).await?` after the tenant is identified. When your `User` model uses the tenant connection, `auth.validate` checks only the identified tenant's users; identification is not authorization, so verify the caller's access to the tenant separately.

Laravel's `auth.attempt(..).throttle(limit)` counts attempts under `login:{email}|{network}` (an IPv4 address or an IPv6 `/64` network), with no tenant in the key. With a [tenant store](/guide/cache#tenant-stores) as your default, the store puts the tenant in the key, so it's fine. With the database cache store in `database` or `schema` isolation, that count is kept in the tenant's own database, so it's fine too. On a store every tenant shares, such as Redis or Laravel's `database` store with `rows` isolation, two tenants with a user `ada@example.com` share one count. A successful login at one tenant then clears the count at the other: someone who can sign in to their own tenant with that email can keep guessing the password at yours.

On a shared store, count login attempts yourself with the tenant in the key and `ip_network()` for IPv6 `/64` grouping. This is Laravel's [clearing attempts](https://github.com/laravel/rust-framework/blob/0.x/docs/rate-limiting.md#clearing-attempts) example, with `tenancy::cache::key` added:

```rust
let key = tenancy::cache::key(&format!(
    "login:{}|{}",
    login.email.ascii().to_lowercase(),
    login.request().ip_network()
));

rate_limit::attempt(&key, Limit::per_minute(5)).await??;
auth.attempt(&login.email, &login.password).await?;
rate_limit::clear(&key).await?;
```

## Constructing work centrally

Use `tenancy::central(tenancy::defer(|| db::transaction(async |tx| save(tx).await))).await?` when constructing the transaction selects its connection.

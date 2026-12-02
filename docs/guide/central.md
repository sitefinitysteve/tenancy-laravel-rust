# The central application

Your central application is everything that isn't a tenant's: your marketing site, your sign-up page, your admin, and the `tenants` table itself. This page covers where it runs, and how to keep work that has lost its tenant from landing in it.

## Where central code runs

Every host is one of three things:

| Host | A request to it |
| --- | --- |
| One of your [central domains](/guide/identification#how-a-request-is-identified) | Runs the central application |
| A tenant's subdomain, or a domain a tenant owns | Runs as that tenant |
| Anything else | Gets a `404` |

The provider decides this in your global middleware, so it applies to every route: the ones in your `web` and `api` groups, a package's routes, and routes in no group at all. A route can't opt out of it. On `acme.example.com`, every route runs as `acme`. On a host that's nobody's, such as a subdomain that isn't a tenant, or a domain whose tenant you've deleted, every route answers `404`.

If you reach your central application by more than one name, such as `www.example.com`, or `127.0.0.1` in development, list them all in `TENANCY_CENTRAL_DOMAINS`. Laravel's own health check, `routing.health("/up")`, answers on any host.

A command, a scheduled task, and a job dispatched with no tenant run in the central context too. Inside a tenant, reach the central database with [`tenancy::central`](/guide/running-as-a-tenant#reaching-the-central-database).

## Strict mode

By default, work with no tenant runs on your central database. That's the least to set up, and it has one cost. Work that has *lost* its tenant, such as a job that forgot [`TenantAware`](/guide/queues), runs on the central database too, and when a table of the same name exists there, such as `users`, it reads and writes those rows without an error.

Strict mode makes that work fail instead:

```ini
TENANCY_STRICT=true
```

With it, work has to say where it runs. There are three places it can be:

| Where | What runs there | Queries reach |
| --- | --- | --- |
| A tenant | A tenant's requests, `tenant.run(..)`, a `TenantAware` job a tenant dispatched | The tenant's data |
| Central | Requests to a central domain, `tenancy::central(..)`, a `TenantAware` job dispatched with no tenant | Your central data |
| Nowhere | Everything else | Nothing: the query fails, and the error says to run it as a tenant or inside `tenancy::central(..)`. `tenancy::cache::key`, `tenancy::redis::key`, `tenancy::storage::path`, and `tenancy::broadcast::channel` panic there, where they'd otherwise give a name every tenant shares |

There's nothing else to configure. Your central connection stays your default connection in `DB_CONNECTION`, with one pool, and your central models stay pinned to it by name.

What changes for you:

- **Run your central migrations and seeders on the central connection by name:** `laravel migrate --database central`, with your connection's name.
- **Wrap central work in commands and scheduled tasks in `tenancy::central(..)`.** A command starts nowhere. The `tenants:*` commands already do this.
- **Give every job `TenantAware`**, central ones too. A job dispatched with no tenant runs centrally with it, and fails without it. That's the point: a tenant's job that forgets it fails too, instead of running on central data.

Strict mode works with Laravel's `refresh_database` in your tests, so what you test is what runs in production.

## Central in a schema of its own

With [a schema for each tenant](/guide/isolation-modes#a-schema-for-each-tenant), your central tables can have a schema too, which leaves `public` for your extensions:

```ini
TENANCY_CENTRAL_SCHEMA=central
TENANCY_SEARCH_PATH=public
```

The provider creates the schema, and puts your central connection in it, followed by the schemas of `TENANCY_SEARCH_PATH`. Your migrations then build your central tables there, on a new database as well as an existing one.

With your central tables out of `public`, `public` can be on a tenant's search path, so an extension installed the usual way, such as `pg_trgm`, works for every tenant without being moved. No tenant can be given the central schema, and it can't be on a tenant's search path.

Don't replace the central connection in your own configuration when you use this setting. Change the one you're given.

## Rate limits

Laravel counts a client's requests under the signed-in user's ID, or the client's address, in your default cache store. With the database cache store and a database or schema for each tenant, each tenant has its own counts. On a store every tenant shares, the user with ID `1` at one tenant and the user with ID `1` at another share a count.

Use the package's `Throttle` in place of Laravel's. It takes the same limits, and counts each tenant's requests apart on any store:

```rust
use tenancy::http::Throttle;

route.post("/messages", messages::store).middleware(Throttle::per_minute(60));
```

When you count attempts yourself with `laravel::rate_limit`, put the tenant in the key:

```rust
let key = tenancy::cache::key(&format!("login:{}", user.id));
```

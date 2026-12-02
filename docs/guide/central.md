# The central application

Your central application is everything that isn't a tenant's: your marketing site, your sign-up page, your admin, and the `tenants` table itself. This page covers where it runs, and how to keep work that's lost its tenant from landing in it.

## Where central code runs

A request runs in the central context when its host is one of your [central domains](/guide/identification#how-a-request-is-identified). A command, a scheduled task, and a job dispatched with no tenant run there too.

A request to a tenant's domain never does. The provider identifies the tenant in your global middleware, so it applies to every route: the ones in your `web` and `api` groups, a package's routes, and routes in no group at all. A route can't opt out of it. On `acme.example.com`, every route runs as `acme`, and on a subdomain that isn't a tenant, every route answers `404`.

Inside a tenant, reach the central database with [`tenancy::central`](/guide/running-as-a-tenant#reaching-the-central-database).

## A central connection of its own

By default, central is your default connection: whatever runs with no tenant runs on your central database. That's the least to set up, and it has one cost. Work that has lost its tenant, such as a job that forgot [`TenantAware`](/guide/queues), runs on the central database, and when a table of the same name exists there, such as `users`, it reads and writes those rows without an error.

To make that work fail instead, give central a connection with a name of its own, and point your default connection nowhere:

```ini
TENANCY_CENTRAL_CONNECTION=central
```

```rust
// src/app.rs
Application::configure()
    .with_config(|config, _| {
        // Your central connection, under its own name, and a default that reaches no tables.
        let central = config.database.connections["central"].clone();
        config.database.add_connection(
            "nowhere",
            central.initialize("SET search_path TO nowhere"),
        );
        config.database.default = "nowhere".to_owned();
    })
```

The `nowhere` connection here is your central PostgreSQL database with a search path that names a schema that doesn't exist, so a table name finds nothing. On MySQL or SQLite, point it at an empty database.

Pin your tenant model, and your other central models, to the central connection by name, as you already do:

```rust
#[model(connection = "central", route_key = "slug")]
pub struct Tenant { /* ... */ }
```

From then on there are three places work can be:

| Where | What runs there | Queries reach |
| --- | --- | --- |
| A tenant | A tenant's requests, `tenant.run(..)`, a `TenantAware` job a tenant dispatched | The tenant's data |
| Central | Requests to a central domain, `tenancy::central(..)`, a `TenantAware` job dispatched with no tenant | Your central data |
| Neither | Everything else | Nothing: the query fails |

What changes for you:

- **Run your central migrations on the central connection:** `laravel migrate --database central`.
- **Wrap central work in commands and scheduled tasks in `tenancy::central(..)`.** A command starts in neither place. The `tenants:*` commands already do this.
- **Give every job `TenantAware`**, central ones too. A job dispatched with no tenant runs centrally with it, and fails without it. That's the point: a tenant's job that forgets it fails too, instead of running on central data.
- **Only a central domain runs the central application.** A request to a host that's neither a central domain nor a tenant's stays in neither place.
- **Jobs still wait in the central database.** The provider points the database queue, failed jobs, and batches at the central connection you named.

### In tests

Laravel's `refresh_database` gives the default connection a copy of its database for each test, and no other connection. Keep your tests on the simple setup: leave `TENANCY_CENTRAL_CONNECTION` unset in the `testing` environment, with `DB_CONNECTION=central`, so that central is the default connection there. Your models stay pinned to `central` in both.

## Central in a schema of its own

With [a schema for each tenant](/guide/isolation-modes#a-schema-for-each-tenant), your central tables can live in a schema of their own too, which leaves `public` empty:

```rust
.with_config(|config, _| {
    let central = config.database.connections["central"].clone();
    config.database.add_connection(
        "central",
        central.initialize("SET search_path TO central, extensions"),
    );
})
```

```ini
TENANCY_SEARCH_PATH=extensions
```

Create the `central` and `extensions` schemas before you run your migrations. Nothing else changes: each tenant's connection starts from the central connection's settings and then sets its own search path, which is the tenant's schema and `extensions`. No tenant can be given a schema that's on the central connection's search path.

## Rate limits

Laravel's rate limiter counts attempts in your default cache store. With the database cache store and a database or schema for each tenant, each tenant counts its own. On a store every tenant shares, a key such as a user's ID is one bucket for that ID in every tenant. Put the tenant in the key:

```rust
let key = tenancy::cache::key(&format!("login:{}", user.id));
```

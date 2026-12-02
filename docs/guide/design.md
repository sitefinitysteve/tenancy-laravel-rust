# Design decisions

This page records why the package is shaped the way it is. Each decision starts from the same rule: **tenants never see each other's data, and when the package can't tell whose data a piece of work is for, the work fails.**

## A tenant is a scope, not a switch

Tenancy for Laravel switches the application to a tenant and switches it back. That's sound in PHP, where a process handles one request at a time. A Laravel Rust server runs many requests at once on the same threads, so a switch would be seen by all of them.

Here a piece of work, a request, a job, or a `run` block, is bound to one tenant for its whole life. Running as another tenant starts a separate piece of work. There's no `initialize()` and no `end()`, and so nothing to forget to undo.

## Every host is central, a tenant's, or nobody's

The package first identified tenants in the `web` and `api` middleware groups. A route outside them, such as a package's, then ran as the central application on a tenant's domain.

A request's tenant is a fact about its host, not about which group its route is in. So identification is in the global middleware, where no route can skip it. A host that's neither a central domain nor a tenant's gets a `404`: the central application never answers on a name it wasn't given. This is what Tenancy for Laravel's `PreventAccessFromUnwantedDomains` is for, without a middleware to remember.

The header that names a tenant is the exception. It's read on `api` routes only, because on a `web` route a browser's session comes along, and a header would choose whose data that session acts on.

## Central is the default connection

Tenancy for Laravel has a `central_connection` setting, and central models carry a `CentralConnection` trait. Applications end up with a connection name that differs between environments.

Here, central is your default connection, and a central model is pinned to it with Laravel's own `#[model(connection = "..")]`. There's one name and one pool, so a central transaction covers every central model. Laravel's tools, `migrate`, `db:seed`, and `refresh_database`, all act on the default connection, so they act on central without being told.

## Strict mode parks the default connection

The cost of that default is that work which has lost its tenant runs on central data. The obvious fix is a second connection: a named central one, and a default that points nowhere. We built that first and replaced it, for three reasons.

- A second name for the central database is a second pool, and a transaction on one name doesn't cover the other.
- The application had to configure a connection that exists only to fail.
- `refresh_database` sets up the default connection's database, so the guard had to be turned off in tests, where you most want it.

`TENANCY_STRICT` instead renames the default once Laravel has set its database up, to a name no connection has. The central connection is untouched. A query with neither a tenant nor `tenancy::central` around it fails, and because Laravel's error quotes the connection's name, the name is the instruction: *run this as a tenant, or inside tenancy::central(..)*.

It's one setting, it needs no configuration code, and it's the same in tests as in production.

## Central can leave `public`

With a schema for each tenant, a tenant's search path can't include the schema that holds the central tables, or a tenant that's missing a table would read the central one. When central is in `public`, that rules out `public`, which is where PostgreSQL installs extensions.

`TENANCY_CENTRAL_SCHEMA` moves the central tables to a schema of their own. The rule doesn't change: the central schema can't be on a tenant's path. What it applies to does, so `public` is free for extensions again. The provider creates the schema itself, because a migration can't create the schema its own bookkeeping table has to be in.

## Sessions belong to where they began

A session cookie is honoured by whichever host receives it, and a shared session store holds every tenant's sessions. So each session records the tenant it began in, and a request that brings a session somewhere else gets a new, empty one. A request that writes is refused instead, with a `419`, since it was written for the session it came with.

## Names follow Laravel, then Tenancy for Laravel

Where Laravel has a word, the package uses it: `strict`, `TenantAware` beside `Queueable`, `RequireTenant` beside `RequireVerifiedEmail`, `Current<Tenant>` beside `Authenticated<User>`. Where it doesn't, the package keeps Tenancy for Laravel's: `run`, `central`, `ScopeSessions`, `tenants:migrate`. Every name that differs from Tenancy for Laravel's is listed in [Coming from Tenancy for Laravel](/guide/coming-from-stancl).

## What the package won't guess

Laravel Rust has no hook for a package to add middleware to every job, to scope every cache store, or to change how a job reloads its models. Where that's so, the package gives you one line to write, and says so in a warning, instead of approximating the behaviour and being wrong sometimes. [How tenants are kept apart](/guide/isolation) lists each of them.

# Installation

This guide adds tenancy to a new application created with `laravel new example-app --rust`. Each tenant gets its own database, and requests to `acme.example.com` automatically run against the `acme` tenant's database. For shared tables, a PostgreSQL schema per tenant, or a [mix of schemas and databases](/guide/isolation-modes#mixing-schemas-and-databases), read [Shared tables, schemas, or databases](/guide/isolation-modes) first.

::: warning Before you start
Tenancy `0.27` through `0.30` support Laravel Rust `0.7` (`>=0.7.0, <0.8`). If your application is on Laravel Rust `0.6`, stay on tenancy `0.26` (`0.26.x`) until you [upgrade both together](/guide/upgrade#to-0-27-from-0-26). Running tenant migrations uses internal framework APIs, so CI tests the oldest and newest supported releases every day, and a release that breaks the package gets a fix here quickly.
:::

Check [platform support and Laravel Cloud](/guide/platforms) for database permissions, worker settings and features that depend on your isolation mode.

If you run strict queue workers on Laravel Rust 0.7.0, check [Queue cache](/guide/queue-cache) before deploying. It covers an optional community component. Skip it for an ordinary install.

## Set up with a coding agent

You can also [install the `adding-tenancy` skill](/guide/agent-skills#add-tenancy) and ask your agent to add tenancy to your project.

To add tenancy to an application you already have, you can paste this prompt into your coding agent at the application's root instead of following the steps below by hand. It has the agent read this guide, ask you the choices only you can make, wire the package in, and prove with a test that two tenants can't see each other's data.

```text
Add multi-tenancy to this Laravel Rust application with the tenancy-laravel-rust crate. Follow these steps in order. Never run commands against production or staging databases, never edit secrets in .env files, and never print secrets or credentials.

0. Read before you write.
   Read https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/installation, https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation (what the package guarantees, and the list under "What's yours to do"), and the pages they link to for each step you take. Check the laravel-rust version in Cargo.toml: the package needs the Laravel Rust minor version named at the top of the installation guide. If the app is on another one, stop and tell the human. Use only APIs those pages and the installed crates' docs show; don't guess from Laravel PHP or stancl/tenancy.

1. Ask the human, before changing anything:
   - How tenants are kept apart: a database for each tenant (the default, and the only choice on SQLite or MySQL), a PostgreSQL schema for each tenant, a mix of PostgreSQL schemas and databases, or shared tables with row-level security (PostgreSQL). Link https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes.
   - How a request finds its tenant: subdomain (acme.example.com), path (/acme/...), or both. Link https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification.
   - Which existing tables belong to each tenant and which stay central (users, billing, and so on). Suggest a split from the models and migrations you find, and wait for their answer.

2. Wire the package in, following the installation guide:
   - Add `tenancy = { package = "tenancy-laravel-rust", version = "<the version the guide shows>" }` and run `cargo build`.
   - Create the tenant model and its central migration, and give the tenant key's column a unique index.
   - Register `TenancyServiceProvider` with the tenant migrations, and move the tables the human chose into database/migrations/tenant/.
   - Set the TENANCY_* settings for the choices in step 1 in .env.example (not .env), with the names the docs give, and set TENANCY_STRICT=true there too (see "Turn on strict mode" in the installation guide). Wrap central queries in console commands and scheduled tasks in `tenancy::central(..)`, give every job `TenantAware`, and run central migrations with `--database` and the central connection's name.

3. Go through "What's yours to do" on the isolation page, item by item, against this codebase:
   - Jobs that touch tenant data get `TenantAware` and take IDs, not models.
   - Cache, Redis, file paths, and broadcast channels on shared stores get the tenant in the name (`tenancy::cache::key`, `tenancy::redis::key`, `tenancy::storage::path`, `tenancy::broadcast::channel`).
   - Unique jobs and login throttles get the tenant in their keys.
   - Routes that use a header to find the tenant are authorized for it.
   For each item, change the code or say why it doesn't apply.

4. Prove it with tests, following https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/testing:
   - Create two tenants and write a row as each.
   - Read as each, by request and with `tenant.run(..)`, and assert each sees only its own row.
   - Assert the central database has none of those rows.
   - Run a queued job as one tenant, and assert it wrote only to that tenant.
   Run `cargo build`, `cargo clippy --all-targets`, and `cargo test`.

5. Report back to the human:
   - The choices from step 1.
   - Each file changed.
   - Each "What's yours to do" item, and what you did about it.
   - The settings to add to .env in every environment, without values.
   - The test results, and anything you weren't sure of.
```

## Add the package

The crate is published on crates.io as [`tenancy-laravel-rust`](https://crates.io/crates/tenancy-laravel-rust). Add it under the alias `tenancy`, which this guide uses throughout:

```toml
# Cargo.toml
[dependencies]
tenancy = { package = "tenancy-laravel-rust", version = "0.29" }
```

## Create your tenant model

Tenants are stored as rows of a model you own, just like users. Start with a migration in `database/migrations`:

```rust
// database/migrations/2026_12_01_000000_create_tenants_table.rs
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("tenants", |table| {
            table.id();
            table.string("slug").unique();
            table.string("name");
            table.timestamps();
        })
        .await
}
```

Next, define the model and implement `Tenantable`:

```rust
// src/models/tenant.rs
use laravel::model::model;
use laravel::time::Timestamp;
use tenancy::Tenantable;

#[model(connection = "postgres", route_key = "slug")]
pub struct Tenant {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Tenantable for Tenant {}
```

Two attributes on `#[model]` are required here:

- `connection` must match the name of your default central connection (`DB_CONNECTION`). That keeps the `tenants` table in your central database no matter which tenant a request runs as. If it is missing or wrong, the application refuses to start and tells you what value to use.
- `route_key` sets the column that holds each tenant's [key](/guide/tenants#the-tenant-key). Subdomains like `acme.example.com` are matched against this column.

## Register the provider

Register `TenancyServiceProvider` in `src/app.rs` and point it at your tenant migrations directory:

```rust
use tenancy::TenancyServiceProvider;

use crate::models::Tenant;

laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant");

Application::configure()
    .with_providers(|providers| {
        providers.add(
            TenancyServiceProvider::<Tenant>::new()
                .migrations(tenant_migrations()),
        );
    })
```

Create the `database/migrations/tenant` directory. See the [migrations guide](/guide/migrations) for what goes in it.

That is the entire setup. The provider registers tenant identification middleware automatically, so you do not need to wire up any middleware by hand.

## Turn on strict mode

Turn on [strict mode](/guide/central#strict-mode) from the start:

```ini
TENANCY_STRICT=true
```

Without it, work that loses its tenant, such as a job that forgets `TenantAware`, runs on your central database. With it, that work fails instead. Central work says so: requests to your central domains are central already, and in commands and scheduled tasks you wrap central queries in `tenancy::central(..)`. Run your central migrations on your central connection by name:

```shell
laravel migrate --database postgres
```

Use your central connection's name, `DB_CONNECTION`. `laravel tenants:check` warns while strict mode is off.

## Create a tenant

Run your central migrations (`laravel migrate --database postgres`, with your central connection's name), then create a tenant row and provision its database:

```rust
use laravel::model::create;
use tenancy::prelude::*;

let acme = create!(Tenant { slug: "acme", name: "Acme" }).await?;

acme.create_database().await?;
```

`create_database()` creates the `tenant_acme` database and runs your tenant migrations on it.

## Add a tenant route

Wrap tenant-only routes in the `RequireTenant` middleware:

```rust
// src/routes/web.rs
use tenancy::http::RequireTenant;

route.middleware(RequireTenant).group(|route| {
    route.get("/projects", projects::index);
});
```

```rust
// src/http/handlers/projects.rs
pub async fn index() -> laravel::Result<Json<Vec<Project>>> {
    Ok(Json(Project::query().get().await?))
}
```

If a handler needs the tenant model itself, add [`Current<Tenant>`](/guide/tenants#the-current-tenant) as a parameter.

`Project::query()` needs no tenant-specific code. It queries the default connection, which automatically points to the active tenant's database during a tenant request.

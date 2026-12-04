# Installation

This guide adds tenancy to a new application created with `laravel new example-app --rust`. Each tenant gets its own database, and requests to `acme.example.com` automatically run against the `acme` tenant's database. If you want shared tables or a PostgreSQL schema per tenant instead, read [Shared tables, schemas, or databases](/guide/isolation-modes) first.

::: warning Before you start
This package supports every Laravel Rust `0.2` release. Running tenant migrations relies on internal framework APIs, so CI tests the newest Laravel Rust release every day, and a release that breaks the package gets a fix here quickly. Laravel Rust `0.3` will need a new release of this package. Apps still on Laravel Rust `0.1` can use version `0.10` of this package.
:::

## Add the package

The crate is published on crates.io as [`tenancy-laravel-rust`](https://crates.io/crates/tenancy-laravel-rust). Add it under the alias `tenancy`, which this guide uses throughout:

```toml
# Cargo.toml
[dependencies]
tenancy = { package = "tenancy-laravel-rust", version = "0.11" }
```

## Create your tenant model

Tenants are stored as rows of a model you own, just like users. Start with a migration in `database/migrations`:

```rust
// database/migrations/2026_12_01_000000_create_tenants_table.rs
use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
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

## Create a tenant

Run your central migrations, then create a tenant row and provision its database:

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

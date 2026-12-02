# Installation

This guide adds tenancy to a new application made with `laravel new example-app --rust`. Each tenant gets a database of its own, and a request to `acme.example.com` runs on the `acme` tenant's database. To keep tenants in shared tables, or in a schema each, read [Shared tables, schemas, or databases](/guide/isolation-modes) first.

::: warning Before you start
The package works with Laravel Rust `0.1.3` and `0.1.4`, and no other version yet. Running tenant migrations uses a part of the framework that isn't public, so each new version of Laravel Rust is tested before the package accepts it. An application on either version installs it as it is.
:::

## Add the package

The package is on crates.io as [`tenancy-laravel-rust`](https://crates.io/crates/tenancy-laravel-rust). Add it under the name `tenancy`, which is what this guide calls it:

```toml
# Cargo.toml
[dependencies]
tenancy = { package = "tenancy-laravel-rust", version = "0.6" }
```

## Create your tenant model

Your tenants are rows of a model you own, like your users. Add a migration for its table in `database/migrations`:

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

Then define the model and implement `Tenantable` for it:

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

Two things matter here:

- `connection` is the name of your default connection, the value of `DB_CONNECTION`. It keeps the `tenants` table in your central database, whichever tenant a request runs as. If it's missing or wrong, your application won't start, and the error names the value to use.
- `route_key` is the column that holds each tenant's [key](/guide/tenants#the-tenant-key). The `acme` in `acme.example.com` is matched against it.

## Register the provider

Add the provider in `src/app.rs`, and tell it where your tenant migrations are:

```rust
use tenancy::TenancyServiceProvider;

use crate::models::Tenant;

Application::configure()
    .with_providers(|providers| {
        providers.add(
            TenancyServiceProvider::<Tenant>::new()
                .migrations(laravel::db::migrations!("database/migrations/tenant")),
        );
    })
```

Create the `database/migrations/tenant` directory. The [migrations guide](/guide/migrations) covers what goes in it.

That's the whole installation. The provider puts tenant identification at the front of your `web` and `api` middleware groups itself, so there's no middleware to add.

## Create a tenant

Run your central migrations, then create a tenant and its database:

```rust
use laravel::model::create;
use tenancy::Tenantable;

let acme = create!(Tenant { slug: "acme", name: "Acme" }).await?;

acme.create_database().await?;
```

`create_database` creates the database `tenant_acme` and runs your tenant migrations on it.

## Add a tenant route

Routes that only make sense for a tenant go behind `RequireTenant`:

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

A handler that needs the tenant itself takes it as an argument, with [`Current<Tenant>`](/guide/tenants#the-current-tenant).

`Project::query()` has no idea about tenants. It runs on the default connection, and inside a tenant's request, the default connection is that tenant's database.

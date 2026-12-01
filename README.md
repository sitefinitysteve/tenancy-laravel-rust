<p align="center">
  <img src="docs/ltr-logo.png" width="240" alt="LTR logo">
  <a href="https://laravel.com/rust" target="_blank"><img src="https://raw.githubusercontent.com/laravel/art/master/logo-lockup/5%20SVG/2%20CMYK/1%20Full%20Color/laravel-logolockup-cmyk-red.svg" width="280" alt="Laravel Logo"></a>
</p>

# Tenancy for Laravel Rust

Multi-tenancy for [Laravel Rust](https://laravel.com/rust/docs) applications, as a package you add to an existing app.

> [!IMPORTANT]
> This is a community package. It is **not an official Laravel package**, it is not made by the Laravel team, and it is not affiliated with Laravel or with Tenancy for Laravel. The Laravel name and logo belong to Laravel Holdings Inc. and are used here only to say which framework this package is for.

> [!WARNING]
> Early and unreleased. Laravel Rust is in beta, and this package pins one exact version of it (`0.1.3`). A database per tenant is tested with SQLite, PostgreSQL 18, and MySQL 8.4. Shared tables and a schema per tenant are tested with PostgreSQL 18.

**[Read the documentation](https://sitefinitysteve.github.io/tenancy-laravel-rust/)**

## Installation

The package isn't on crates.io yet, so add it from GitHub. It needs Laravel Rust `0.1.3` exactly.

```toml
# Cargo.toml
[dependencies]
tenancy = { package = "tenancy-laravel-rust", git = "https://github.com/sitefinitysteve/tenancy-laravel-rust" }
```

1. **Make a model for your tenants**, with a migration for its table, and implement `Tenantable` for it. Pin it to your default connection, and name the column that holds each tenant's key:

   ```rust
   // src/models/tenant.rs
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

2. **Register the provider** in `src/app.rs`:

   ```rust
   providers.add(
       TenancyServiceProvider::<Tenant>::new()
           .migrations(laravel::db::migrations!("database/migrations/tenant")),
   );
   ```

3. **Choose how tenants are kept apart**, in `.env`. A database for each tenant is the default:

   ```ini
   TENANCY_ISOLATION=database   # or `schema`, or `rows` for shared tables (both PostgreSQL)
   ```

4. **Create a tenant**:

   ```rust
   let acme = create!(Tenant { slug: "acme", name: "Acme" }).await?;
   acme.create_database().await?;
   ```

A request to `acme.example.com` now runs as `acme`. There's no middleware to add. The [installation guide](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/installation) walks through each step, and [Shared tables, schemas, or databases](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes) explains the third.

## What it looks like

```rust
// src/app.rs
providers.add(
    TenancyServiceProvider::<Tenant>::new()
        .migrations(laravel::db::migrations!("database/migrations/tenant")),
);
```

```rust
// Your tenants are rows of your own model.
#[model(connection = "postgres", route_key = "slug")]
pub struct Tenant {
    pub id: i64,
    pub slug: String,
    pub name: String,
}

impl Tenantable for Tenant {}
```

```rust
let acme = create!(Tenant { slug: "acme", name: "Acme" }).await?;
acme.create_database().await?;

// A request to acme.example.com already runs as acme. Anywhere else:
let projects = acme.run(async { Project::query().count().await }).await?;
```

What works today:

- Three ways to keep tenants apart, chosen with one setting: shared tables guarded by PostgreSQL row-level security, a PostgreSQL schema per tenant, or a database per tenant (PostgreSQL, MySQL, SQLite)
- Tenant databases and schemas created, migrated, and seeded from `database/migrations/tenant`
- Requests identified by subdomain, by a tenant's own domain, by a header, or by path, ahead of the session, with `RequireTenant` and `RequireCentral` route middleware and a `Current<Tenant>` handler argument
- `tenant.run(..)` and `tenancy::central(..)` to run any code as a tenant or as central, safely alongside other tenants
- Sessions that stay in the tenant they began in, with every session driver
- A tenant on a database server of its own, maintenance mode for one tenant, tenants created ahead of time, and signing in to a tenant as one of its users
- Queued jobs that run as the tenant that dispatched them, with the `TenantAware` job middleware
- `tenants:list`, `tenants:migrate`, `tenants:migrate-fresh`, `tenants:seed`, and `make:tenant-migration` console commands
- A cache of its own for each tenant with the database store, and `tenancy::cache::key` for shared stores
- `tenant.url(..)` for links from jobs and commands, and `tenancy::storage::path` to keep tenants' files apart
- Tests that get tenant databases of their own, cleaned up automatically, and a `for_tenant` helper for test requests

Tenants must never see each other's data, so [how tenants are kept apart](docs/guide/isolation.md) says what is guaranteed, what is left to you, and how each guarantee is tested.

The [documentation](https://sitefinitysteve.github.io/tenancy-laravel-rust/) covers each of these, and lists [what isn't here yet](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/coming-from-stancl#not-here-yet).

## Where the ideas come from

This package is inspired by [Tenancy for Laravel](https://tenancyforlaravel.com) ([stancl/tenancy](https://github.com/archtechx/tenancy)) by Samuel Štancl and its contributors, and in particular by the ideas in its version 4. That project has solved multi-tenancy for Laravel PHP for years, and the concepts here will be familiar if you have used it: tenants, tenant identification, central and tenant routes, tenant migrations.

It is not a port. A PHP process handles one request at a time, so Tenancy for Laravel can switch the application over to a tenant and switch it back afterwards. A Laravel Rust server handles many requests at once on the same threads, so there is nothing safe to switch. Here, tenancy is a scope around a piece of work: the work runs as a tenant, and when it finishes, however it finishes, the scope is gone.

## What is in this repository

| Path | What it is |
| --- | --- |
| `src/` | The package. |
| `tests/` | The package's tests, which run a small application with two or more tenants and check they never see each other's data. Run them with `cargo test`. |
| `docs/` | The documentation site (VitePress). Run `npm install` then `npm run dev` inside it. |
| `example-app/` | An application made with `laravel new example-app --rust`, with the React starter kit's sidebar, login, and settings pages ported onto it. Signed-in users switch between their tenants with a picker in the sidebar, and each tenant's dashboard reads only its own database. Run `laravel migrate --seed`, then log in as `test@example.com` with `password`. |

## License

MIT. See [LICENSE](LICENSE).

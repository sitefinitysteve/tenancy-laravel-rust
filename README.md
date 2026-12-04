<p align="center">
  <img src="docs/tlr-logo.png" width="96" alt="Tenancy for Laravel Rust logo">
  &nbsp;&nbsp;&nbsp;
  <a href="https://laravel.com/rust" target="_blank"><img src="https://raw.githubusercontent.com/laravel/art/master/logo-lockup/5%20SVG/2%20CMYK/1%20Full%20Color/laravel-logolockup-cmyk-red.svg" width="280" alt="Laravel Logo"></a>
</p>

<p align="center">
  <a href="https://sitefinitysteve.github.io/tenancy-laravel-rust/"><strong>📖 Read the documentation</strong></a>
  &nbsp;·&nbsp;
  <a href="https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/installation">Installation</a>
  &nbsp;·&nbsp;
  <a href="https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/coming-from-stancl">Coming from stancl/tenancy</a>
  &nbsp;·&nbsp;
  <a href="https://crates.io/crates/tenancy-laravel-rust">crates.io</a>
</p>

<p align="center">
  <a href="https://x.com/stevemcniven">@stevemcniven</a>
  &nbsp;·&nbsp;
  <a href="https://www.sitefinitysteve.com">sitefinitysteve.com</a>
</p>

# Tenancy for Laravel Rust

Multi-tenancy for [Laravel Rust](https://laravel.com/rust/docs) applications, as a package you add to an existing app.

> [!IMPORTANT]
> This is a community package. It is **not an official Laravel package**, it is not made by the Laravel team, and it is not affiliated with Laravel or with Tenancy for Laravel. The Laravel name and logo belong to Laravel Holdings Inc. and are used here only to say which framework this package is for.

> [!WARNING]
> Early software. Laravel Rust is in beta, and this package works with any `0.2` release. CI tests the oldest and the newest every day. A database per tenant is tested with SQLite, PostgreSQL 18, and MySQL 8.4. Shared tables and a schema per tenant are tested with PostgreSQL 18.

## Installation

The package is on crates.io as [`tenancy-laravel-rust`](https://crates.io/crates/tenancy-laravel-rust). Add it under the name `tenancy`, which is what the examples call it.

| `tenancy-laravel-rust` | `laravel-rust` |
| --- | --- |
| `0.11` | `0.2` |
| `0.10` | `0.1` |

```toml
# Cargo.toml
[dependencies]
tenancy = { package = "tenancy-laravel-rust", version = "0.11" }
```

Upgrading from `0.10`? See the [upgrade guide](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade).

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
   laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant");

   // ...
   providers.add(
       TenancyServiceProvider::<Tenant>::new()
           .migrations(tenant_migrations()),
   );
   ```

3. **Choose how tenants are kept apart**, in `.env`. A database for each tenant is the default:

   ```ini
   TENANCY_ISOLATION=database   # or `schema`, or `rows` for shared tables (both PostgreSQL)
   ```

4. **Create a tenant**:

   ```rust
   use tenancy::prelude::*;

   let acme = create!(Tenant { slug: "acme", name: "Acme" }).await?;
   acme.create_database().await?;
   ```

A request to `acme.example.com` now runs as `acme`. There's no middleware to add. The [installation guide](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/installation) walks through each step, and [Shared tables, schemas, or databases](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes) explains the third.

## What it looks like

```rust
// src/app.rs
laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant");

providers.add(
    TenancyServiceProvider::<Tenant>::new()
        .migrations(tenant_migrations()),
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
use tenancy::prelude::*;

let acme = create!(Tenant { slug: "acme", name: "Acme" }).await?;
acme.create_database().await?;

// A request to acme.example.com already runs as acme. Anywhere else:
let projects = acme.run(async { Project::query().count().await }).await?;
```

What works today:

- Three ways to keep tenants apart, chosen with one setting: shared tables guarded by PostgreSQL row-level security, a PostgreSQL schema per tenant, or a database per tenant (PostgreSQL, MySQL, SQLite)
- Tenant databases and schemas created, migrated, and seeded from `database/migrations/tenant`
- Requests identified by subdomain, by a tenant's own domain, by a header, by the `Origin` of an API call, or by path, ahead of the session, with `RequireTenant` and `RequireCentral` route middleware, typed `TenantNotFound` / `TenantDownForMaintenance` errors, and a `Current<Tenant>` (or `Option<Current<Tenant>>`) handler argument
- Reserved tenant keys (`www`, `api`, `admin`, and other platform names, plus nested central domains) blocked from identification and provisioning by default, with `TENANCY_RESERVED_KEYS`, `tenancy::is_reserved`, and the `TenantKey` validation rule
- `tenant.run(..)` and `tenancy::central(..)` to run any code as a tenant or as central, safely alongside other tenants
- A tenant identified on every request, so no route on a tenant's domain runs as the central application, and a strict mode where work that's lost its tenant reaches no data
- Sessions that stay in the tenant they began in, with every session driver
- Central records, such as users, copied into the tenants they're attached to and kept up to date one way, central to tenants, with `impl Synced` and `tenants:sync`
- A tenant on a database server of its own, opt-in maintenance mode (`MaintenanceMode`) and pending tenants (`HasPending`), and signing in to a tenant as one of its users
- Queued jobs that run as their tenant with the `TenantAware` middleware, and durable workflows scoped to their tenant with `tenancy::workflow` and `tenancy::queue::as_tenant`
- `tenants:list`, `tenants:migrate`, `tenants:migrate-fresh`, `tenants:seed`, `tenants:down`, `tenants:up`, `tenants:pending-create`, `tenants:pending-clear`, `tenants:dump`, `tenants:drop`, `tenants:sync`, and `make:tenant-migration` console commands, plus `tenancy::console::Tenants` to add `--tenant` and `--skip-tenant` to your own commands
- New tenants' databases built from a schema dump, and a MySQL user for each tenant's database with `TENANCY_DATABASE_USERS`
- A cache of its own for each tenant with the database store, `tenancy::cache::key` for shared stores, `tenancy::redis::key` for Redis, and `tenancy::broadcast::channel` for broadcast channels
- Search that finds only the tenant's rows, with Laravel's default `database` engine
- `tenant.url(..)` for links from jobs and commands, `tenancy::storage::path` to keep tenants' files apart, and `tenancy::storage::asset` to serve them
- Tests that get tenant databases of their own, cleaned up automatically, and `for_tenant` and `with_tenant_session` helpers for test requests

Tenants must never see each other's data, so [how tenants are kept apart](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation) says what is guaranteed, what is left to you, and how each guarantee is tested.

## Documentation

The [full documentation](https://sitefinitysteve.github.io/tenancy-laravel-rust/) goes through everything above, page by page:

- **Introduction:** [Introduction](https://sitefinitysteve.github.io/tenancy-laravel-rust/), [Installation](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/installation), [Upgrading to 0.11](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade)
- **Concepts:** [Tenants](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants), [Shared tables, schemas, or databases](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes), [Running code as a tenant](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/running-as-a-tenant), [How tenants are kept apart](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation), [User impersonation](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/impersonation)
- **Identifying tenants:** [Tenant identification](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification)
- **Tenant data:** [Migrations](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/migrations), [Queues](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/queues), [Cache](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/cache), [Broadcasting](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/broadcasting), [Search](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/search), [Syncing resources](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/syncing), [Files and URLs](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls)
- **Digging deeper:** [Testing](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/testing), [Console commands](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/commands)
- **stancl/tenancy:** [Coming from stancl/tenancy](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/coming-from-stancl) (including [what isn't here yet](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/coming-from-stancl#not-here-yet)), [Versus stancl/tenancy](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/feature-parity)

## Where the ideas come from

This package is inspired by [Tenancy for Laravel](https://tenancyforlaravel.com) ([stancl/tenancy](https://github.com/archtechx/tenancy)) by Samuel Štancl and its contributors, and in particular by the ideas in its version 4. That project has solved multi-tenancy for Laravel PHP for years, and the concepts here will be familiar if you have used it: tenants, tenant identification, central and tenant routes, tenant migrations.

It is not a port. A PHP process handles one request at a time, so Tenancy for Laravel can switch the application over to a tenant and switch it back afterwards. A Laravel Rust server handles many requests at once on the same threads, so there is nothing safe to switch. Here, tenancy is a scope around a piece of work: the work runs as a tenant, and when it finishes, however it finishes, the scope is gone.

## What is in this repository

| Path | What it is |
| --- | --- |
| `src/` | The package. |
| `tests/` | The package's tests, which run a small application with two or more tenants and check they never see each other's data. Run them with `cargo test`. |
| `docs/` | The documentation site (VitePress). Run `npm install` then `npm run dev` inside it. |
| `example-app/` | An application made with `laravel new example-app --rust`, with the React starter kit's sidebar, login, and settings pages ported onto it. Signed-in users switch between their tenants with a picker in the sidebar, and each tenant's dashboard reads only its own database. See [Running the example app](#running-the-example-app). |

## Contributing

### What you need

- **Rust 1.99 or newer.** Both the package and the example app set it as `rust-version`.
- **Node.js** 22.18+, 24.11+, or 26+, for the example app's frontend and the docs site.
- **PostgreSQL**, for the example app. Its database user must be allowed to create databases, because every tenant gets its own database and the tests make copies of the central one. The default `postgres` superuser is fine.
- **The [Laravel CLI](https://laravel.com/rust/docs/installation)**, optional. Without it, use `cargo run -- <command>` from `example-app/` wherever this section says `laravel <command>`.

### Testing the package

From the repository root:

```shell
cargo test
```

These tests use SQLite files in temporary directories, so you don't need a database server. To run them against PostgreSQL or MySQL, set `TENANCY_TEST_SERVER` to a server URL with no database name. Each test creates and cleans up its own databases there:

```shell
TENANCY_TEST_SERVER=postgres://postgres@127.0.0.1:5432 cargo test

# The same tests with a schema for each tenant instead of a database (PostgreSQL only)
TENANCY_TEST_SERVER=postgres://postgres@127.0.0.1:5432 TENANCY_TEST_ISOLATION=schema cargo test
```

The shared-table tests in `tests/rows.rs` only run when `TENANCY_TEST_ROWS_SERVER` is set to a PostgreSQL URL. Use an ordinary role, not a superuser, because superusers skip row-level security:

```shell
TENANCY_TEST_ROWS_SERVER=postgres://app:password@127.0.0.1:5432 cargo test --test rows
```

Run `cargo clippy --all-targets` and `cargo fmt` before you open a pull request.

### Running the example app

The example app uses the package straight from this checkout (`path = ".."` in its `Cargo.toml`), so your changes to `src/` show up the next time it builds.

1. Install the frontend dependencies and create your `.env`:

   ```shell
   cd example-app
   npm install
   cp .env.example .env
   laravel key:generate
   ```

2. Check `DATABASE_URL` in `.env`. It defaults to `postgres://postgres@127.0.0.1/laravel`.

3. Create the central tables and seed the demo data:

   ```shell
   laravel migrate --seed
   ```

   If the `laravel` database doesn't exist yet, `migrate` offers to create it. The seeder creates three tenants (`acme`, `globex` and `initech`), creates each one's database with its projects, and adds two users.

4. Start the app, a queue worker and Vite together:

   ```shell
   laravel dev
   ```

   Without the Laravel CLI, `npm run dev` starts the same three processes. The app rebuilds and restarts when you change its Rust code or `.env`.

5. Open `http://127.0.0.1:8000` and log in:

   | Email | Password | Tenants |
   | --- | --- | --- |
   | `test@example.com` | `password` | Acme and Globex. Switch between them with the picker in the sidebar. |
   | `peter@example.com` | `password` | Initech only. |

To start over, run `laravel migrate:fresh --seed`. That rebuilds the central database. Tenant databases from earlier seeds stay and keep their projects. To empty those as well, run `laravel tenants:migrate-fresh` first, while the tenants are still listed in the central database; the seed then puts their projects back. `laravel tenants:list` shows each tenant and its database.

### Testing the example app

```shell
cd example-app
cargo test
```

The tests read `DATABASE_URL` from `.env`, so do step 2 above first. Each test gets a numbered copy of that database, such as `laravel_1`, and its own tenant databases. Nothing needs cleaning up afterwards. `npm run types:check` and `npm run check` check the frontend.

## License

MIT. See [LICENSE](LICENSE).

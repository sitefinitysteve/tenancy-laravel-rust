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
  <a href="#versus-stancltenancy">Feature parity</a>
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
> Early software. Laravel Rust is in beta, and this package works with any `0.3` release. CI tests the oldest and the newest every day. A database per tenant is tested with SQLite, PostgreSQL 18, and MySQL 8.4. Shared tables and a schema per tenant are tested with PostgreSQL 18.

## Installation

The package is on crates.io as [`tenancy-laravel-rust`](https://crates.io/crates/tenancy-laravel-rust). Add it under the name `tenancy`, which is what the examples call it. It works with every Laravel Rust `0.3` release.

```toml
# Cargo.toml
[dependencies]
tenancy = { package = "tenancy-laravel-rust", version = "0.16" }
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

Everything it does, next to `stancl/tenancy`, is in the [comparison below](#versus-stancltenancy). Tenants must never see each other's data, so [how tenants are kept apart](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation) says what is guaranteed, what is left to you, and how each guarantee is tested.

## Documentation

The [full documentation](https://sitefinitysteve.github.io/tenancy-laravel-rust/) goes through everything above, page by page:

- **Introduction:** [Introduction](https://sitefinitysteve.github.io/tenancy-laravel-rust/), [Installation](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/installation), [Upgrading to 0.15](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade), [Upgrading with a coding agent](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade-with-an-agent)
- **Concepts:** [Tenants](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants), [Shared tables, schemas, or databases](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes), [Running code as a tenant](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/running-as-a-tenant), [How tenants are kept apart](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation), [User impersonation](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/impersonation)
- **Identifying tenants:** [Tenant identification](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification)
- **Tenant data:** [Migrations](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/migrations), [Queues](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/queues), [Cache](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/cache), [Broadcasting](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/broadcasting), [Search](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/search), [Syncing resources](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/syncing), [Files and URLs](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls)
- **Digging deeper:** [Testing](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/testing), [Console commands](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/commands)
- **stancl/tenancy:** [Coming from stancl/tenancy](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/coming-from-stancl) (including [what isn't here yet](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/coming-from-stancl#not-here-yet)), [Versus stancl/tenancy](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/feature-parity)

## Where the ideas come from

This package is inspired by [Tenancy for Laravel](https://tenancyforlaravel.com) ([stancl/tenancy](https://github.com/archtechx/tenancy)) by Samuel Štancl and its contributors, and in particular by the ideas in its version 4. That project has solved multi-tenancy for Laravel PHP for years, and the concepts here will be familiar if you have used it: tenants, tenant identification, central and tenant routes, tenant migrations.

It is not a port. A PHP process handles one request at a time, so Tenancy for Laravel can switch the application over to a tenant and switch it back afterwards. A Laravel Rust server handles many requests at once on the same threads, so there is nothing safe to switch. Here, tenancy is a scope around a piece of work: the work runs as a tenant, and when it finishes, however it finishes, the scope is gone.

## Versus `stancl/tenancy`

A feature-by-feature comparison between [Tenancy for Laravel v4](https://v4.tenancyforlaravel.com) (`stancl/tenancy`) and this package. For API equivalents and design differences, see [Coming from stancl/tenancy](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/coming-from-stancl).

✅ supported · 🟡 partial · ❌ not yet · ➖ not needed here

| Feature | v4 (PHP) | Rust | Notes |
| --- | :---: | :---: | --- |
| **Only here** | | | |
| Strict unscoped-query mode | ❌ | ✅ | [`TENANCY_STRICT`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/central#strict-mode) rejects queries outside a tenant scope or `tenancy::central(..)` instead of falling back to central |
| Cap on open tenant pools | ❌ | ✅ | [`TENANCY_MAX_OPEN_TENANTS`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes#connections) closes the least recently used idle pool once the cap is reached; with [`TENANCY_OPEN_TENANT_WAIT`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes#a-limit-that-holds-under-load), work waits for room instead of going over, except a tenant's work that runs as another tenant |
| Reserved tenant keys | ❌ | ✅ | Built-in list (`www`, `api`, `admin`, …), nested central domains, [`TENANCY_RESERVED_KEYS`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#reserved-keys), `tenancy::is_reserved`, and [`TenantKey`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#validating-keys-at-sign-up) |
| Durable workflows | ➖ | 🟡 | Laravel Rust only. Runs wait in the central database; scoped with [`tenancy::workflow`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/queues#workflows) and `tenancy::queue::as_tenant` |
| `make:tenant-migration` | ❌ | ✅ | Scaffolds a migration under `database/migrations/tenant` |
| `tenants:sync` | ❌ | ✅ | Reconciles [synced resources](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/syncing#bulk-writes-and-repairing-drift) across tenants |
| `tenants:drop` | ❌ | ✅ | Drops tenant databases or schemas from the CLI |
| Reusable CLI tenant filter | ❌ | ✅ | [`tenancy::console::Tenants`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/commands#writing-a-command-of-your-own) adds `--tenant` and `--skip-tenant` to your own commands |
| **Tenants** | | | |
| Tenant model | ✅ | ✅ | Your own model with [`impl Tenantable`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants) |
| `data` column, virtual attributes | ✅ | ➖ | Your model uses ordinary typed columns |
| Current tenant | ✅ | ✅ | `Tenant::current()`, or [`Current<Tenant>`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#the-current-tenant) (`Option<Current<Tenant>>` on shared routes) |
| Tenant key generators | ✅ | ➖ | The key comes from your model's `route_key`, so you generate UUIDs/ULIDs however you like |
| Run code as a tenant | ✅ | ✅ | [`tenant.run(..)`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/running-as-a-tenant) and `try_run(..)` |
| Run code as central | ✅ | ✅ | `tenancy::central(..)` |
| Separate central connection | ✅ | ✅ | Uses your default connection; [`TENANCY_STRICT`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/central#strict-mode) rejects unscoped work |
| `initialize()`, `end()`, `reinitialize()` | ✅ | ✅ | [`tenant.run(..)`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/running-as-a-tenant) does the same job as one scope. A global switch can't work here: requests run at the same time, so one tenant's switch would leak into another's request ([why](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/design)) |
| Event system and job pipelines | ✅ | ➖ | Call `create_database()` wherever you want provisioning to happen |
| `Tenancy::$findWith` | ✅ | ✅ | [`.find_with((Tenant::plan, Tenant::domains))`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#loading-relations-with-the-tenant) on `TenancyServiceProvider` |
| Pending tenants | ✅ | ✅ | Opt-in [`HasPending`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#pending-tenants) + `.pending_tenants()`, `pull_pending`, `tenants:pending-create`, `tenants:pending-clear` (no `--older-than-days`) |
| Maintenance mode for one tenant | ✅ | ✅ | Opt-in [`MaintenanceMode`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#maintenance-mode) + `.maintenance_mode()`, typed `TenantDownForMaintenance` (`503`) |
| `tenants:down`, `tenants:up` | ✅ | ✅ | Backed by [`MaintenanceMode`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#maintenance-mode) |
| **Keeping tenants apart** | | | |
| Database per tenant | ✅ | ✅ | Default mode; supports PostgreSQL, MySQL, and SQLite |
| PostgreSQL schema per tenant | ✅ | ✅ | [`TENANCY_ISOLATION=schema`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes#a-schema-for-each-tenant) |
| PostgreSQL role per tenant schema | ✅ | ✅ | `TENANCY_SCHEMA_ROLES=true`; with [`TENANCY_SCHEMA_USERS`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes#a-user-for-each-tenant), each tenant's connection signs in as its role, so it can't reset its way out |
| PostgreSQL row-level security | ✅ | ✅ | [`TENANCY_ISOLATION=rows`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes#shared-tables) |
| Single-DB tenancy (MySQL, SQLite) | ✅ | ❌ | Laravel Rust does not have global model scopes |
| MySQL user per tenant database | ✅ | ✅ | [`TENANCY_DATABASE_USERS`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes#what-a-database-doesnt-stop-on-mysql), with passwords derived from `APP_KEY` |
| Microsoft SQL Server | ✅ | ➖ | Laravel Rust has no SQL Server driver |
| Dedicated database server | ✅ | ✅ | [`database_server`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#a-database-server-of-the-tenants-own) |
| Custom database names | ✅ | ✅ | [`Database::column(Tenant::database)`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#the-tenants-database) |
| Create and drop tenant databases | ✅ | ✅ | `create_database()`, `drop_database()` |
| Hardened tenant connections | ✅ | ✅ | Always on. A tenant database that holds your tenants table (your central database, or a copy of it), or that another tenant already uses, is refused before its first use. [Checked again](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation) once a minute, or on every use with `TENANCY_CHECK_INTERVAL=0` |
| Block SQLite `ATTACH` | ✅ | ❌ | |
| Drop tenant DBs on `migrate:fresh` | ✅ | 🟡 | Not supported: Laravel Rust 0.3 has no event before `migrate:fresh` drops tables; run [`tenants:drop`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/commands#tenants-drop) first |
| **Identification and routes** | | | |
| By subdomain | ✅ | ✅ | Enabled automatically |
| By custom domain | ✅ | ✅ | [`find_by_domain`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#a-domain-of-the-tenants-own) |
| Single-domain tenants | ✅ | ✅ | |
| By URL path | ✅ | ✅ | [`IdentifyTenantByPath`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#a-path-that-names-the-tenant) |
| By request header | ✅ | ✅ | [`TENANCY_HEADER`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#a-header-that-names-the-tenant) (`api` routes only) |
| By cookie or query string | ✅ | ➖ | Browsers send cookies automatically, which risks cross-tenant session hijacking; use a [header](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#a-header-that-names-the-tenant) instead |
| By `Origin` header | ✅ | ✅ | [`TENANCY_ORIGIN`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#the-page-that-made-the-request) (`api` routes only) |
| Cached tenant lookups | ✅ | ✅ | [`TENANCY_LOOKUP_CACHE`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#remembering-the-tenant) |
| Early identification | ✅ | ➖ | No controller constructors run before middleware |
| Central, tenant, universal routes | ✅ | ✅ | [`RequireCentral` and `RequireTenant`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#tenant-routes-and-central-routes) |
| Session scoping | ✅ | ✅ | Automatic for domains; [`ScopeSessions`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#sessions-with-path-identification) for path identification |
| Route cloning | ✅ | ➖ | Handlers are plain functions, so register them in each group or leave them [universal](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#tenant-routes-and-central-routes) |
| Cross-domain redirect | ✅ | ✅ | Redirect to [`tenant.url(..)`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls#urls) |
| **Bootstrappers** | | | |
| Database | ✅ | ✅ | Connections follow the async scope automatically |
| Sessions in tenant database | ✅ | ✅ | Works automatically with `SESSION_DRIVER=database` |
| Cache | ✅ | 🟡 | Automatic with the [database store](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/cache#the-database-store); shared stores require [`tenancy::cache::key`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/cache#stores-every-tenant-shares) |
| Filesystem | ✅ | 🟡 | Prefix paths with [`tenancy::storage::path`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls#files) |
| Asset controller & `Storage::url()` | ✅ | 🟡 | [`tenancy::storage::asset`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls#serving-a-tenants-files) serves public tenant files; no symlinks or `Storage::url()` |
| Queue | ✅ | 🟡 | Jobs opt in with [`TenantAware`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/queues) |
| Root URL | ✅ | ✅ | [`tenant.url(..)`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls#urls) |
| URL generator (`{tenant}` defaults) | ✅ | 🟡 | [`tenancy::url::to`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls#urls) links to the current tenant in any job or `run` block; Laravel's own URL helpers use `APP_URL` outside a request |
| Log channel | ✅ | 🟡 | Log lines include the tenant key; no separate log files per tenant |
| Tenant config | ✅ | ➖ | App config is process-wide; read per-tenant settings from [`Current<Tenant>`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#the-current-tenant) |
| Mail | ✅ | ❌ | No mail settings per tenant. Queued mail sends what the tenant rendered; see [Notifications and mail](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/queues#notifications-and-mail) |
| Broadcasting | ✅ | 🟡 | [`tenancy::broadcast::channel`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/broadcasting) prefixes channel names and [`TenantChannel`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/broadcasting#authorizing-a-tenants-channel) authorizes them; no per-tenant Reverb credentials |
| Redis | ✅ | 🟡 | Prefix keys with [`tenancy::redis::key`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/cache#redis); no automatic command prefix |
| Scout | ✅ | 🟡 | Default `database` engine [searches only tenant rows](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/search); semantic search needs [`SEARCH_QUEUE` off](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/search#semantic-search); external engines share one index |
| **Migrations and commands** | | | |
| Tenant migrations | ✅ | ✅ | `database/migrations/tenant` |
| `tenants:list` | ✅ | ✅ | |
| `tenants:migrate` | ✅ | ✅ | |
| Parallel migrations | ✅ | ✅ | `--concurrency N` |
| `--skip-failing` | ✅ | ➖ | One tenant's failure never stops the remaining tenants |
| `--skip-tenants` | ✅ | ✅ | `--skip-tenant` (repeatable) |
| `tenants:migrate-fresh` | ✅ | ✅ | |
| `tenants:seed` | ✅ | ✅ | |
| `tenants:rollback` | ✅ | ➖ | Laravel Rust migrations are forward-only |
| `tenants:run` | ✅ | ❌ | [Write a command](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/commands#writing-a-command-of-your-own) using `tenancy::console::Tenants` and `tenant.run(..)` |
| `tenant:tinker` | ✅ | ➖ | Laravel Rust has no `tinker` |
| Tenant schema dumps | ✅ | ✅ | [`tenants:dump`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/migrations#schema-dumps) |
| **Features and integrations** | | | |
| User impersonation | ✅ | ✅ | [`tenancy::impersonation`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/impersonation), which can also [record who's impersonating](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/impersonation#who-s-impersonating) |
| Testing helpers | ✅ | ✅ | [`for_tenant` and `with_tenant_session`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/testing) |
| Resource syncing | ✅ | 🟡 | [One-way syncing](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/syncing) from central to attached tenants; `database` and `schema` isolation only (`rows` refused in v1); no soft-delete syncing yet |
| Vite, `tenant_asset()` | ✅ | 🟡 | Route [`tenancy::storage::asset`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls#serving-a-tenants-files) for tenant files; Vite builds shared app assets |
| Inertia | ✅ | ✅ | Used in the [example app](https://github.com/sitefinitysteve/tenancy-laravel-rust/tree/main/example-app) |
| Telescope tags | ✅ | ➖ | No Telescope in Laravel Rust |

## What is in this repository

| Path | What it is |
| --- | --- |
| `src/` | The package. |
| `tests/` | The package's tests, which run a small application with two or more tenants and check they never see each other's data. Run them with `cargo test`. |
| `docs/` | The documentation site (VitePress). Run `npm install` then `npm run dev` inside it. |
| `example-app/` | An application made with `laravel new example-app --rust`, with the React starter kit's sidebar, login, and settings pages ported onto it. Signed-in users switch between their tenants with a picker in the sidebar and create new ones. Each tenant has its own database, a team synced from the central users, and CSV exports that a queued job writes to the tenant's own folder. See [Running the example app](CONTRIBUTING.md#running-the-example-app). |

## Contributing

How to set up, test, and work on the package is in [CONTRIBUTING.md](CONTRIBUTING.md).

## License

MIT. See [LICENSE](LICENSE).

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

## Installation

The package is on crates.io as [`tenancy-laravel-rust`](https://crates.io/crates/tenancy-laravel-rust). Add it under the name `tenancy`, which is what the examples call it. It works with every Laravel Rust `0.4` release.

[Install the agent skills](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/agent-skills) to have your coding agent add tenancy, upgrade the package or audit your application's isolation.

```toml
# Cargo.toml
[dependencies]
tenancy = { package = "tenancy-laravel-rust", version = "0.19" }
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

- **Introduction:** [Introduction](https://sitefinitysteve.github.io/tenancy-laravel-rust/), [Installation](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/installation), [Upgrading](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade), [Upgrading with a coding agent](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade-with-an-agent)
- **Concepts:** [Tenants](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants), [Shared tables, schemas, or databases](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes), [Running code as a tenant](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/running-as-a-tenant), [How tenants are kept apart](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation), [User impersonation](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/impersonation)
- **Identifying tenants:** [Tenant identification](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification)
- **Tenant data:** [Migrations](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/migrations), [Queues](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/queues), [Cache](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/cache), [Broadcasting](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/broadcasting), [Search](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/search), [Syncing resources](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/syncing), [Files and URLs](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls)
- **Digging deeper:** [Testing](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/testing), [Console commands](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/commands)
- **stancl/tenancy:** [Coming from stancl/tenancy](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/coming-from-stancl) (including [what isn't here yet](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/coming-from-stancl#not-here-yet)), [Versus stancl/tenancy](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/feature-parity)

## Where the ideas come from

This package is inspired by [Tenancy for Laravel](https://tenancyforlaravel.com) ([stancl/tenancy](https://github.com/archtechx/tenancy)) by Samuel Štancl and its contributors, and in particular by the ideas in its version 4. That project has solved multi-tenancy for Laravel PHP for years, and the concepts here will be familiar if you have used it: tenants, tenant identification, central and tenant routes, tenant migrations.

It is not a port. A PHP process handles one request at a time, so Tenancy for Laravel can switch the application over to a tenant and switch it back afterwards. A Laravel Rust server handles many requests at once on the same threads, so there is nothing safe to switch. Here, tenancy is a scope around a piece of work: the work runs as a tenant, and when it finishes, however it finishes, the scope is gone.

## Versus `stancl/tenancy`

A feature-by-feature comparison between [Tenancy for Laravel v4](https://v4.tenancyforlaravel.com) (`stancl/tenancy`) and this package, with a column for [jonobuilds/laravel-rust-tenancy](https://github.com/jonobuilds/laravel-rust-tenancy), another Laravel Rust tenancy package. The notes explain each row and where the packages differ. For API equivalents and design differences, see [Coming from stancl/tenancy](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/coming-from-stancl).

✅ supported · 🟡 partial · ❌ not yet · ➖ not needed here

| Feature | This package | [Stancl PHP v4](https://github.com/archtechx/tenancy) | [jonobuilds](https://github.com/jonobuilds/laravel-rust-tenancy) | Notes |
| --- | :---: | :---: | :---: | --- |
| **Only here** | | | | |
| Per-query tenant check | ✅ | ❌ | ✅ | Always on. A query on a tenant's connection from any work but that tenant's own is [refused](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation#whats-guaranteed), even when the connection was kept from a `run` block or handed to another task |
| Record of whose each database is | ✅ | ❌ | 🟡 | Every tenant DB/schema [records its tenant's id](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#whose-database-it-is) by default ([`tenants:adopt`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/commands#tenants-adopt) for pre-0.17 DBs); jonobuilds makes it opt-in |
| Strict unscoped-query mode | ✅ | ❌ | 🟡 | [`TENANCY_STRICT`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/central#strict-mode) rejects any query outside a tenant scope or `tenancy::central(..)`; jonobuilds only blocks tenant tables on central |
| Cap on open tenant pools | ✅ | ❌ | 🟡 | [`TENANCY_MAX_OPEN_TENANTS`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes#connections) evicts LRU idle pools and [`TENANCY_OPEN_TENANT_WAIT`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes#a-limit-that-holds-under-load) waits for room; jonobuilds only caps idle cached connections |
| Reserved tenant keys | ✅ | ❌ | ✅ | Built-in list (`www`, `api`, `admin`, …), nested central domains, [`TENANCY_RESERVED_KEYS`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#reserved-keys), `tenancy::is_reserved`, and [`TenantKey`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#validating-keys-at-sign-up) |
| Durable workflows | 🟡 | ➖ | 🟡 | Laravel Rust only. Both store runs in central and require wrapping steps ([`tenancy::workflow`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/queues#workflows) / `workflows::as_tenant`) |
| `make:tenant-migration` | ✅ | ❌ | ❌ | Scaffolds a migration under `database/migrations/tenant` |
| `tenants:sync` | ✅ | ❌ | ✅ | Reconciles [synced resources](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/syncing#bulk-writes-and-repairing-drift) across tenants |
| `tenants:drop` | ✅ | ❌ | ✅ | Drops tenant databases or schemas from the CLI |
| Reusable CLI tenant filter | ✅ | ❌ | 🟡 | [`tenancy::console::Tenants`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/commands#writing-a-command-of-your-own) adds `--tenant` and `--skip-tenant`; jonobuilds only takes a single `--tenant` |
| `tenants:check` | ✅ | ❌ | ✅ | [Checks](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/commands#tenants-check) your tenants for shared keys or databases, leftover databases, PostgreSQL tenant roles that may connect to central, pending migrations and shared cache stores, and exits `1` on a problem that could leak, or with `--require-migrated` until every tenant is migrated |
| Tenant settings | ✅ | ❌ | ✅ | [`tenant.settings()`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#settings) and `tenancy::settings()`, kept by the tenant's primary key, so a later tenant given the key reads none |
| Closing tenants | ✅ | ❌ | 🟡 | [`close_in`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#closing-tenants) / `reopen` with hourly `tenants:prune`; experimental in jonobuilds (tracked by key) |
| Staged migration rollouts | ✅ | ❌ | ✅ | [`tenants:migrate --first acme --chunk 50`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/commands#rolling-a-migration-out-in-stages) stops after the first stage with a failure, and `--plan` shows the stages first |
| Signed URLs for one tenant | ✅ | ❌ | ✅ | [`tenancy::url::signed_route`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls#signed-urls-for-one-tenant) signs the tenant's primary key into the URL |
| Backups and restore | ❌ | ❌ | 🟡 | Not here yet (Laravel Rust 0.4 has no data dump); jonobuilds has `tenants:backup` and experimental `tenants:restore` |
| [**Tenants**](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants) | | | | |
| Tenant model | ✅ | ✅ | ✅ | Any model with [`impl Tenantable`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants) |
| `data` column, virtual attributes | ➖ | ✅ | ➖ | The tenant model uses ordinary typed columns |
| Current tenant | ✅ | ✅ | ✅ | `Tenant::current()`, or [`Current<Tenant>`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#the-current-tenant) (`Option<Current<Tenant>>` on shared routes) |
| Tenant key generators | ➖ | ✅ | ➖ | The key comes from the tenant model's `route_key`, so you can generate UUIDs/ULIDs however you like |
| Run code as a tenant | ✅ | ✅ | ✅ | [`tenant.run(..)`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/running-as-a-tenant) and `try_run(..)` |
| Run code as central | ✅ | ✅ | ✅ | `tenancy::central(..)` |
| Separate central connection | ✅ | ✅ | ✅ | Uses the default connection; [`TENANCY_STRICT`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/central#strict-mode) rejects unscoped work |
| `initialize()`, `end()`, `reinitialize()` | ✅ | ✅ | ✅ | [`tenant.run(..)`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/running-as-a-tenant) does the same job as one scope. A global switch can't work here: requests run at the same time, so one tenant's switch would leak into another's request ([why](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/design)) |
| Event system and job pipelines | 🟡 | ✅ | ✅ | Five DB and maintenance [events](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#events) carrying the tenant model. A new tenant's setup can run as a resumable [provisioning](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/provisioning) workflow that keeps it closed until done, but there are no general job pipelines; v4 and jonobuilds have pipelines |
| `Tenancy::$findWith` | ✅ | ✅ | ✅ | [`.find_with((Tenant::plan, Tenant::domains))`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#loading-relations-with-the-tenant) on `TenancyServiceProvider` |
| Pending tenants | ✅ | ✅ | 🟡 | Opt-in [`HasPending`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#pending-tenants) with `pull_pending` and `tenants:pending-*` (no `--older-than-days`); jonobuilds doesn't support MySQL |
| Maintenance mode for one tenant | ✅ | ✅ | ✅ | Opt-in [`MaintenanceMode`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#maintenance-mode) + `.maintenance_mode()`, typed `TenantDownForMaintenance` (`503`) |
| `tenants:down`, `tenants:up` | ✅ | ✅ | ✅ | Backed by [`MaintenanceMode`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#maintenance-mode) |
| [**Keeping tenants apart**](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation) | | | | |
| Database per tenant | ✅ | ✅ | ✅ | Default mode; supports PostgreSQL, MySQL, and SQLite |
| PostgreSQL schema per tenant | ✅ | ✅ | ❌ | [`TENANCY_ISOLATION=schema`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes#a-schema-for-each-tenant) |
| PostgreSQL role per tenant schema | ✅ | ✅ | ❌ | `TENANCY_SCHEMA_ROLES=true`; with [`TENANCY_SCHEMA_USERS`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes#a-user-for-each-tenant), each tenant's connection signs in as its role, so it can't reset its way out |
| PostgreSQL row-level security | ✅ | ✅ | ❌ | [`TENANCY_ISOLATION=rows`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes#shared-tables) |
| Single-DB tenancy (MySQL, SQLite) | ❌ | ✅ | 🟡 | Laravel Rust has no global model scopes; jonobuilds has an experimental `for_tenant()` mode with best-effort write guards |
| MySQL user per tenant database | ✅ | ✅ | ✅ | [`TENANCY_DATABASE_USERS`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes#what-a-database-doesnt-stop-on-mysql), with passwords derived from `APP_KEY` |
| PostgreSQL role per tenant database | ✅ | ✅ | ✅ | [`TENANCY_DATABASE_USERS`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes#a-role-for-each-tenant-on-postgresql) on PostgreSQL 15+: each tenant's connection signs in as a role of its own that can reach only its database |
| Microsoft SQL Server | ➖ | ✅ | ➖ | Laravel Rust has no SQL Server driver |
| Dedicated database server | ✅ | ✅ | ✅ | [`database_server`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#a-database-server-of-the-tenants-own) |
| Custom database names | ✅ | ✅ | 🟡 | Per-tenant column via [`Database::column`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#the-tenants-database); jonobuilds only allows a prefix + key |
| Create and drop tenant databases | ✅ | ✅ | ✅ | `create_database()`, `drop_database()` |
| Hardened tenant connections | ✅ | ✅ | ✅ | Always on. A tenant database that holds your tenants table (your central database, or a copy of it), that another tenant already uses, or that records another tenant as its owner, is refused before its first use. [Checked again](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation) once a minute, or on every use with `TENANCY_CHECK_INTERVAL=0` |
| Block SQLite `ATTACH` | ✅ | ✅ | ✅ | Always on: a tenant's SQLite connection [refuses](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation#whats-guaranteed) `ATTACH`, `DETACH` and `VACUUM INTO`, and only those statements, so a column named `attach` still works |
| Drop tenant DBs on `migrate:fresh` | 🟡 | ✅ | ❌ | Not supported: Laravel Rust 0.4 has no event before `migrate:fresh` drops tables; run [`tenants:drop`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/commands#tenants-drop) first |
| [**Identification and routes**](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification) | | | | |
| By subdomain | ✅ | ✅ | ✅ | Enabled automatically |
| By custom domain | ✅ | ✅ | ✅ | [`find_by_domain`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#a-domain-of-the-tenants-own) |
| Single-domain tenants | ✅ | ✅ | ✅ | |
| By URL path | ✅ | ✅ | ✅ | [`IdentifyTenantByPath`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#a-path-that-names-the-tenant) |
| By request header | ✅ | ✅ | ✅ | [`TENANCY_HEADER`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#a-header-that-names-the-tenant) (`api` routes only) |
| By cookie or query string | ➖ | ✅ | 🟡 | Skipped here (cookies risk cross-tenant hijacking; use a [header](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#a-header-that-names-the-tenant)); jonobuilds supports query string only |
| By `Origin` header | ✅ | ✅ | ✅ | [`TENANCY_ORIGIN`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#the-page-that-made-the-request) (`api` routes only) |
| Cached tenant lookups | ✅ | ✅ | ❌ | [`TENANCY_LOOKUP_CACHE`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#remembering-the-tenant) |
| Early identification | ➖ | ✅ | ➖ | No controller constructors run before middleware |
| Central, tenant, universal routes | ✅ | ✅ | ✅ | [`RequireCentral` and `RequireTenant`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#tenant-routes-and-central-routes) |
| Session scoping | ✅ | ✅ | ✅ | Automatic for domains; [`ScopeSessions`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#sessions-with-path-identification) for path identification |
| Route cloning | ➖ | ✅ | ➖ | Handlers are plain functions, so register them in each group or leave them [universal](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/identification#tenant-routes-and-central-routes) |
| Cross-domain redirect | ✅ | ✅ | ✅ | Redirect to [`tenant.url(..)`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls#urls) |
| **Bootstrappers** | | | | |
| Database | ✅ | ✅ | ✅ | Connections follow the async scope automatically |
| Sessions in tenant database | ✅ | ✅ | ❌ | Works automatically with `SESSION_DRIVER=database` |
| Cache | 🟡 | ✅ | ✅ | Automatic on the [database store](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/cache#the-database-store), manual [`tenancy::cache::key`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/cache#stores-every-tenant-shares) on shared stores; v4 and jonobuilds scope shared stores automatically |
| Filesystem | 🟡 | ✅ | 🟡 | Prefix paths with [`tenancy::storage::path`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls#files); jonobuilds uses a `TenantDisk` wrapper |
| Asset controller & `Storage::url()` | 🟡 | ✅ | 🟡 | [`tenancy::storage::asset`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls#serving-a-tenants-files) serves public files (no `Storage::url()`); jonobuilds has `TenantDisk` URLs but no asset route |
| Queue | 🟡 | ✅ | 🟡 | Opt-in per job via [`TenantAware`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/queues) (both Rust packages); automatic in v4 |
| Root URL | ✅ | ✅ | ✅ | [`tenant.url(..)`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls#urls) |
| URL generator (`{tenant}` defaults) | 🟡 | ✅ | 🟡 | Explicit [`tenancy::url::to`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls#urls) (jonobuilds has `urls::to`); Laravel's own helpers aren't rewritten |
| Log channel | 🟡 | ✅ | 🟡 | Tenant key on log lines/spans, no per-tenant log files (both Rust packages) |
| Tenant config | ➖ | ✅ | 🟡 | App config is process-wide; use [`Current<Tenant>`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#the-current-tenant) or [tenant settings](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/tenants#settings) (jonobuilds also uses a settings store) |
| Mail | ❌ | ✅ | 🟡 | No per-tenant mail config here; jonobuilds adds a per-tenant sender address (not tenant-aware when queued) |
| Broadcasting | 🟡 | ✅ | 🟡 | Prefixed channels with [`TenantChannel`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/broadcasting#authorizing-a-tenants-channel) auth, no per-tenant Reverb credentials (same in jonobuilds) |
| Redis | 🟡 | ✅ | 🟡 | Manual [`tenancy::redis::key`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/cache#redis) prefix; jonobuilds prefixes its Redis cache store but not direct commands |
| Scout | 🟡 | ✅ | ❌ | Default `database` engine [searches only tenant rows](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/search); semantic search needs [`SEARCH_QUEUE` off](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/search#semantic-search); external engines share one index |
| [**Migrations**](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/migrations) **and** [**commands**](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/commands) | | | | |
| Tenant migrations | ✅ | ✅ | ✅ | `database/migrations/tenant` |
| `tenants:list` | ✅ | ✅ | ✅ | |
| `tenants:migrate` | ✅ | ✅ | ✅ | |
| Parallel migrations | ✅ | ✅ | 🟡 | `--concurrency N`; jonobuilds only parallelizes batches via `--rolling` |
| `--skip-failing` | ➖ | ✅ | ➖ | One tenant's failure never stops the remaining tenants |
| `--skip-tenants` | ✅ | ✅ | ❌ | `--skip-tenant` (repeatable) |
| `tenants:migrate-fresh` | ✅ | ✅ | ✅ | |
| `tenants:seed` | ✅ | ✅ | ✅ | |
| `tenants:rollback` | ➖ | ✅ | ➖ | Laravel Rust migrations are forward-only |
| `tenants:run` | 🟡 | ✅ | 🟡 | Runs registered commands one tenant at a time via [`.tenant_command`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/commands#tenants-run) (both Rust packages) |
| `tenant:tinker` | ➖ | ✅ | ➖ | Laravel Rust has no `tinker` |
| Tenant schema dumps | ✅ | ✅ | ❌ | [`tenants:dump`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/migrations#schema-dumps) |
| **Features and integrations** | | | | |
| User impersonation | ✅ | ✅ | ✅ | [`tenancy::impersonation`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/impersonation): [sign in from central](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/impersonation#signing-in) with one route, and [record who's impersonating](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/impersonation#who-s-impersonating) |
| Testing helpers | ✅ | ✅ | ✅ | [`for_tenant` and `with_tenant_session`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/testing) |
| Resource syncing | 🟡 | ✅ | 🟡 | [One-way](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/syncing) from central (`database`/`schema` only, no soft deletes); jonobuilds is experimental one-way via `tenants:sync` |
| Vite, `tenant_asset()` | 🟡 | ✅ | 🟡 | [`tenancy::storage::asset`](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/files-and-urls#serving-a-tenants-files) for tenant files (jonobuilds uses `TenantDisk` URLs); no `tenant_asset()` helper |
| Inertia | ✅ | ✅ | ✅ | Works as it is: pages render inside the tenant's request |
| Telescope tags | ➖ | ✅ | ➖ | No Telescope in Laravel Rust |

## How it's built

The package is written with AI coding agents, directed by its maintainer: Claude Opus 5.5 and Claude Fable 5.2 (Anthropic), GPT-6.3 Astra in Codex (OpenAI), and Gemini 4 Neon (Google). No other models are used. What protects your tenants is the test suite, not the models: every guarantee has a test, every fix ships with a test that fails without it, and the whole suite runs on SQLite, PostgreSQL, and MySQL. [How it's built and checked](https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/how-its-built) has the details.

## What is in this repository

| Path | What it is |
| --- | --- |
| `src/` | The package. |
| `tests/` | The package's tests, which run a small application with two or more tenants and check they never see each other's data. Run them with `cargo test`. |
| `docs/` | The documentation site (VitePress). Run `npm install` then `npm run dev` inside it. |

## Contributing

How to set up, test, and work on the package is in [CONTRIBUTING.md](CONTRIBUTING.md).

## Status

> [!IMPORTANT]
> This is a community package. It is **not an official Laravel package**, it is not made by the Laravel team, and it is not affiliated with Laravel or with Tenancy for Laravel. The Laravel name and logo belong to Laravel Holdings Inc. and are used here only to say which framework this package is for.

> [!WARNING]
> Early software. Laravel Rust is in beta, and this package works with any `0.4` release. CI tests the oldest and the newest every day. A database per tenant is tested with SQLite, PostgreSQL 18, and MySQL 8.4. Shared tables and a schema per tenant are tested with PostgreSQL 18.

## License

MIT. See [LICENSE](LICENSE).

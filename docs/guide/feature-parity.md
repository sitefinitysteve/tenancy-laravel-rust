# Versus stancl/tenancy

A feature-by-feature comparison between [Tenancy for Laravel v4](https://v4.tenancyforlaravel.com) (`stancl/tenancy`) and this package. For API equivalents and design differences, see [Coming from stancl/tenancy](/guide/coming-from-stancl).

✅ supported · 🟡 partial · ❌ not yet · ➖ not needed here

## Tenants

| Feature | v4 (PHP) | Rust | Notes |
| --- | :---: | :---: | --- |
| Tenant model | ✅ | ✅ | Your own model with [`impl Tenantable`](/guide/tenants) |
| `data` column, virtual attributes | ✅ | ➖ | Your model uses ordinary typed columns |
| Current tenant | ✅ | ✅ | `Tenant::current()`, or the [`Current<Tenant>`](/guide/tenants#the-current-tenant) (`Option<Current<Tenant>>` on shared routes) handler parameter |
| Tenant key generators (UUID, ULID, …) | ✅ | ➖ | The key comes from your model's `route_key`, so you generate it however you like |
| Run code as a tenant | ✅ | ✅ | [`tenant.run(..)`](/guide/running-as-a-tenant) and `try_run(..)` |
| Run code as central | ✅ | ✅ | `tenancy::central(..)` |
| Separate central connection | ✅ | ✅ | Uses your default connection; [`TENANCY_STRICT`](/guide/central#strict-mode) rejects unscoped work |
| `initialize()`, `end()`, `reinitialize()` | ✅ | ➖ | Tenancy is a scope around a piece of work |
| Event system and job pipelines | ✅ | ➖ | Call `create_database()` wherever you want provisioning to happen |
| `Tenancy::$findWith` | ✅ | ➖ | Write your own lookup in `find_by_domain` |
| Pending tenants | ✅ | ✅ | Opt-in [`HasPending`](/guide/tenants#pending-tenants) + `.pending_tenants()`, `pull_pending`, `tenants:pending-create`, `tenants:pending-clear` (no `--older-than-days`) |
| Maintenance mode for one tenant | ✅ | ✅ | Opt-in [`MaintenanceMode`](/guide/tenants#maintenance-mode) + `.maintenance_mode()`, typed `TenantDownForMaintenance` (`503`) |
| `tenants:down`, `tenants:up` | ✅ | ✅ | Backed by [`MaintenanceMode`](/guide/tenants#maintenance-mode) |

## Keeping tenants apart

| Feature | v4 (PHP) | Rust | Notes |
| --- | :---: | :---: | --- |
| Database per tenant | ✅ | ✅ | Default mode; supports PostgreSQL, MySQL, and SQLite |
| PostgreSQL schema per tenant | ✅ | ✅ | [`TENANCY_ISOLATION=schema`](/guide/isolation-modes#a-schema-for-each-tenant) |
| PostgreSQL role per tenant schema | ✅ | ✅ | `TENANCY_SCHEMA_ROLES=true` |
| PostgreSQL row-level security | ✅ | ✅ | [`TENANCY_ISOLATION=rows`](/guide/isolation-modes#shared-tables) |
| Single-database tenancy on MySQL, SQLite | ✅ | ❌ | Laravel Rust does not have global model scopes |
| MySQL user per tenant database | ✅ | ✅ | [`TENANCY_DATABASE_USERS`](/guide/isolation-modes#what-a-database-doesnt-stop-on-mysql), with passwords derived from `APP_KEY` |
| Microsoft SQL Server | ✅ | ➖ | Laravel Rust has no SQL Server driver |
| Dedicated database server per tenant | ✅ | ✅ | [`database_server`](/guide/tenants#a-database-server-of-the-tenants-own) |
| Custom database names | ✅ | ✅ | [`database`](/guide/tenants#the-tenants-database) |
| Create and drop tenant databases | ✅ | ✅ | `create_database()`, `drop_database()` |
| Hardened tenant connections | ✅ | 🟡 | Names are validated on creation/open, not re-checked on every query |
| Block SQLite `ATTACH` | ✅ | ❌ | |
| Drop tenant databases on `migrate:fresh` | ✅ | 🟡 | Run [`tenants:drop`](/guide/commands#tenants-drop) first; opt-in override waits on Laravel Rust letting packages wrap `migrate:fresh` |
| Cap on open tenant pools | ❌ | ✅ | [`TENANCY_MAX_OPEN_TENANTS`](/guide/isolation-modes#connections) |

## Identification and routes

| Feature | v4 (PHP) | Rust | Notes |
| --- | :---: | :---: | --- |
| By subdomain | ✅ | ✅ | Enabled automatically |
| By custom domain | ✅ | ✅ | [`find_by_domain`](/guide/identification#a-domain-of-the-tenants-own) |
| Single-domain tenants | ✅ | ✅ | |
| By URL path | ✅ | ✅ | [`IdentifyTenantByPath`](/guide/identification#a-path-that-names-the-tenant) |
| By request header | ✅ | ✅ | [`TENANCY_HEADER`](/guide/identification#a-header-that-names-the-tenant) (`api` routes only) |
| By cookie or query string | ✅ | ➖ | Browsers send cookies automatically, which risks cross-tenant session hijacking; use a [header](/guide/identification#a-header-that-names-the-tenant) instead |
| By `Origin` header | ✅ | ✅ | [`TENANCY_ORIGIN`](/guide/identification#the-page-that-made-the-request) (`api` routes only) |
| Cached tenant lookups | ✅ | ✅ | [`TENANCY_LOOKUP_CACHE`](/guide/identification#remembering-the-tenant) |
| Reserved tenant keys | ❌ | ✅ | Built-in list, [`TENANCY_RESERVED_KEYS`](/guide/identification#reserved-keys), `tenancy::is_reserved`, and [`TenantKey`](/guide/tenants#validating-keys-at-sign-up) |
| Early identification | ✅ | ➖ | No controller constructors run before middleware |
| Central, tenant, and universal routes | ✅ | ✅ | [`RequireCentral` and `RequireTenant`](/guide/identification#tenant-routes-and-central-routes) |
| Session scoping | ✅ | ✅ | Automatic for domains; [`ScopeSessions`](/guide/identification#sessions-with-path-identification) for path identification |
| Route cloning | ✅ | ➖ | Handlers are plain functions, so register them in each group or leave them [universal](/guide/identification#tenant-routes-and-central-routes) |
| Cross-domain redirect | ✅ | ✅ | Redirect to [`tenant.url(..)`](/guide/files-and-urls#urls) |

## Bootstrappers

| Feature | v4 (PHP) | Rust | Notes |
| --- | :---: | :---: | --- |
| Database | ✅ | ✅ | Connections follow the async scope automatically |
| Sessions in the tenant's database | ✅ | ✅ | Works automatically with `SESSION_DRIVER=database` |
| Cache | ✅ | 🟡 | Automatic with the [database store](/guide/cache#the-database-store); shared stores require [`tenancy::cache::key`](/guide/cache#stores-every-tenant-shares) |
| Filesystem | ✅ | 🟡 | Prefix paths with [`tenancy::storage::path`](/guide/files-and-urls#files) |
| `Storage::url()`, symlinks, asset controller | ✅ | 🟡 | [`tenancy::storage::asset`](/guide/files-and-urls#serving-a-tenants-files) serves public tenant files; no symlinks or `Storage::url()` |
| Queue | ✅ | 🟡 | Jobs opt in with [`TenantAware`](/guide/queues) |
| Workflows | ➖ | 🟡 | Laravel Rust only. Runs wait in the central database; scoped with [`tenancy::workflow`](/guide/queues#workflows) and `tenancy::queue::as_tenant` |
| Root URL | ✅ | ✅ | [`tenant.url(..)`](/guide/files-and-urls#urls) |
| URL generator (`{tenant}` defaults) | ✅ | ❌ | |
| Log channel | ✅ | 🟡 | Log lines include the tenant key; no separate log files per tenant |
| Tenant config | ✅ | ➖ | App config is process-wide; read per-tenant settings from [`Current<Tenant>`](/guide/tenants#the-current-tenant) |
| Mail | ✅ | ❌ | |
| Broadcasting | ✅ | 🟡 | [`tenancy::broadcast::channel`](/guide/broadcasting) prefixes channel names and [`TenantChannel`](/guide/broadcasting#authorizing-a-tenants-channel) authorizes them; no per-tenant Reverb credentials |
| Redis | ✅ | 🟡 | Prefix keys with [`tenancy::redis::key`](/guide/cache#redis); no automatic command prefix |
| Scout | ✅ | 🟡 | Default `database` engine [searches only tenant rows](/guide/search); external engines share one index |

## Migrations and commands

| Feature | v4 (PHP) | Rust | Notes |
| --- | :---: | :---: | --- |
| Tenant migrations | ✅ | ✅ | `database/migrations/tenant` |
| `make:tenant-migration` | ❌ | ✅ | |
| `tenants:list` | ✅ | ✅ | |
| `tenants:migrate` | ✅ | ✅ | |
| Parallel migrations | ✅ | ✅ | `--concurrency N` |
| `--skip-failing` | ✅ | ➖ | One tenant's failure never stops the remaining tenants |
| `--skip-tenants` | ✅ | ✅ | `--skip-tenant` (repeatable) |
| `tenants:migrate-fresh` | ✅ | ✅ | |
| `tenants:seed` | ✅ | ✅ | |
| `tenants:sync` | ❌ | ✅ | Reconciles [synced resources](/guide/syncing#bulk-writes-and-repairing-drift) across tenants |
| `tenants:rollback` | ✅ | ➖ | Laravel Rust migrations are forward-only |
| `tenants:run` | ✅ | ❌ | [Write a command](/guide/commands#writing-a-command-of-your-own) using `tenancy::console::Tenants` and `tenant.run(..)` |
| `tenant:tinker` | ✅ | ➖ | Laravel Rust has no `tinker` |
| Tenant schema dumps | ✅ | ✅ | [`tenants:dump`](/guide/migrations#schema-dumps) |

## Features and integrations

| Feature | v4 (PHP) | Rust | Notes |
| --- | :---: | :---: | --- |
| User impersonation | ✅ | ✅ | [`tenancy::impersonation`](/guide/impersonation) |
| Testing helpers | ✅ | ✅ | [`for_tenant` and `with_tenant_session`](/guide/testing) |
| Resource syncing | ✅ | 🟡 | [One-way syncing](/guide/syncing) from central to attached tenants; `database` and `schema` isolation only (`rows` refused in v1); no soft-delete syncing yet |
| Vite, `tenant_asset()` | ✅ | 🟡 | Route [`tenancy::storage::asset`](/guide/files-and-urls#serving-a-tenants-files) for tenant files; Vite builds shared app assets |
| Inertia | ✅ | ✅ | Used in the [example app](https://github.com/sitefinitysteve/tenancy-laravel-rust/tree/main/example-app) |
| Telescope tags | ✅ | ➖ | No Telescope in Laravel Rust |
| Livewire, Nova, Horizon, Passport, Sanctum, Fortify, Sail, Spatie | ✅ | ➖ | PHP-only packages |

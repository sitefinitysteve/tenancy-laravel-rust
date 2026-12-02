# Feature parity with Tenancy for Laravel v4

Each feature of [Tenancy for Laravel v4](https://v4.tenancyforlaravel.com), and whether this package has it. For how the ideas map across, see [Coming from Tenancy for Laravel](/guide/coming-from-stancl).

✅ has it · 🟡 partly · ❌ not yet · ➖ not needed here

## Tenants

| Feature | v4 (PHP) | Rust | Notes |
| --- | :---: | :---: | --- |
| Tenant model | ✅ | ✅ | Your own model, with [`impl Tenantable`](/guide/tenants) |
| `data` column, virtual attributes | ✅ | ➖ | Your model has ordinary typed columns |
| Current tenant | ✅ | ✅ | `Tenant::current()`, or the [`Current<Tenant>`](/guide/tenants#the-current-tenant) handler argument |
| Tenant key generators (UUID, ULID, …) | ✅ | ➖ | The key is your model's route key, so you choose how it's made |
| Run code as a tenant | ✅ | ✅ | [`tenant.run(..)`](/guide/running-as-a-tenant) and `try_run(..)` |
| Run code as central | ✅ | ✅ | `tenancy::central(..)` |
| A central connection apart from tenants' | ✅ | ✅ | Your default connection. [`TENANCY_STRICT`](/guide/central#strict-mode) makes unscoped work fail |
| `initialize()`, `end()`, `reinitialize()` | ✅ | ➖ | A tenant is a scope around a piece of work |
| Event system and job pipelines | ✅ | ➖ | Call `create_database` where you want it |
| `Tenancy::$findWith` | ✅ | ➖ | You write the lookup in `find_by_domain` |
| Pending tenants | ✅ | 🟡 | [`is_pending`](/guide/tenants#pending-tenants), but no commands to create or clear them |
| Maintenance mode for one tenant | ✅ | ✅ | [`is_down_for_maintenance`](/guide/tenants#maintenance-mode) |
| `tenants:down`, `tenants:up` | ✅ | ❌ | Set or clear the column yourself |

## Keeping tenants apart

| Feature | v4 (PHP) | Rust | Notes |
| --- | :---: | :---: | --- |
| A database per tenant | ✅ | ✅ | The default. PostgreSQL, MySQL, SQLite |
| A PostgreSQL schema per tenant | ✅ | ✅ | [`TENANCY_ISOLATION=schema`](/guide/isolation-modes#a-schema-for-each-tenant) |
| A PostgreSQL role per tenant schema | ✅ | ✅ | `TENANCY_SCHEMA_ROLES=true` |
| PostgreSQL row-level security | ✅ | ✅ | [`TENANCY_ISOLATION=rows`](/guide/isolation-modes#shared-tables) |
| Single-database tenancy on MySQL, SQLite | ✅ | ❌ | Laravel Rust has no global model scopes |
| A MySQL user per tenant database | ✅ | ❌ | A tenant [can have its own credentials](/guide/tenants#a-database-server-of-the-tenants-own), but they aren't created for you |
| Microsoft SQL Server | ✅ | ❌ | |
| A tenant on its own database server | ✅ | ✅ | [`database_server`](/guide/tenants#a-database-server-of-the-tenants-own) |
| Custom database names | ✅ | ✅ | [`database`](/guide/tenants#the-tenants-database) |
| Create and delete tenant databases | ✅ | ✅ | `create_database()`, `drop_database()` |
| Hardened tenant connections | ✅ | 🟡 | Names are checked, but there's no check on each use |
| Block SQLite `ATTACH` | ✅ | ❌ | |
| Drop tenant databases on `migrate:fresh` | ✅ | ❌ | |
| Limit on open tenant connections | ❌ | ✅ | [`TENANCY_MAX_OPEN_TENANTS`](/guide/isolation-modes#connections) |

## Identification and routes

| Feature | v4 (PHP) | Rust | Notes |
| --- | :---: | :---: | --- |
| By subdomain | ✅ | ✅ | Installed for you |
| By domain | ✅ | ✅ | [`find_by_domain`](/guide/identification#a-domain-of-the-tenants-own) |
| Single-domain tenants | ✅ | ✅ | |
| By path | ✅ | ✅ | [`IdentifyTenantByPath`](/guide/identification#a-path-that-names-the-tenant) |
| By header | ✅ | ✅ | [`TENANCY_HEADER`](/guide/identification#a-header-that-names-the-tenant), `api` routes only |
| By cookie or query string | ✅ | ❌ | |
| By `Origin` header | ✅ | ❌ | |
| Cached tenant lookups | ✅ | ✅ | [`TENANCY_CACHE_SECONDS`](/guide/identification#remembering-the-tenant) |
| Early identification | ✅ | ➖ | Nothing runs before the middleware |
| Central, tenant, and universal routes | ✅ | ✅ | [`RequireCentral`, `RequireTenant`](/guide/identification#tenant-routes-and-central-routes) |
| Session scoping | ✅ | ✅ | Automatic for domains, [`ScopeSessions`](/guide/identification#sessions-with-path-identification) for paths |
| Route cloning | ✅ | ❌ | |
| Cross-domain redirect | ✅ | ❌ | |

## Bootstrappers

| Feature | v4 (PHP) | Rust | Notes |
| --- | :---: | :---: | --- |
| Database | ✅ | ✅ | The connection follows the scope |
| Sessions in the tenant's database | ✅ | ✅ | With `SESSION_DRIVER=database` |
| Cache | ✅ | 🟡 | Automatic with the [database store](/guide/cache#the-database-store). Shared stores need [`tenancy::cache::key`](/guide/cache#stores-every-tenant-shares) |
| Filesystem | ✅ | 🟡 | [`tenancy::storage::path`](/guide/files-and-urls#files) on each path |
| `Storage::url()`, symlinks, asset controller | ✅ | ❌ | |
| Queue | ✅ | 🟡 | Each job opts in with [`TenantAware`](/guide/queues) |
| Root URL | ✅ | ✅ | [`tenant.url(..)`](/guide/files-and-urls#urls) |
| URL generator (`{tenant}` defaults) | ✅ | ❌ | |
| Log channel | ✅ | 🟡 | Log lines carry the tenant. No per-tenant channels |
| Tenant config | ✅ | ❌ | |
| Mail | ✅ | ❌ | |
| Broadcasting | ✅ | ❌ | |
| Redis | ✅ | ❌ | |
| Scout | ✅ | ❌ | |

## Migrations and commands

| Feature | v4 (PHP) | Rust | Notes |
| --- | :---: | :---: | --- |
| Tenant migrations | ✅ | ✅ | `database/migrations/tenant` |
| `make:tenant-migration` | ❌ | ✅ | |
| `tenants:list` | ✅ | ✅ | |
| `tenants:migrate` | ✅ | ✅ | |
| Parallel migrations | ✅ | ✅ | `--concurrency N` |
| `--skip-failing` | ✅ | ➖ | A failed tenant never stops the others |
| `--skip-tenants` | ✅ | ❌ | |
| `tenants:migrate-fresh` | ✅ | ✅ | |
| `tenants:seed` | ✅ | ✅ | |
| `tenants:rollback` | ✅ | ➖ | Laravel Rust's migrations only go forward |
| `tenants:run` | ✅ | ❌ | [Write a command](/guide/commands#writing-a-command-of-your-own) with `tenant.run(..)` |
| `tenant:tinker` | ✅ | ❌ | |
| Tenant schema dumps | ✅ | ❌ | |

## Features and integrations

| Feature | v4 (PHP) | Rust | Notes |
| --- | :---: | :---: | --- |
| User impersonation | ✅ | ✅ | [`tenancy::impersonation`](/guide/impersonation) |
| Testing helpers | ✅ | ✅ | [`for_tenant`](/guide/testing) |
| Resource syncing | ✅ | ❌ | |
| Vite, `tenant_asset()` | ✅ | ❌ | |
| Inertia | ✅ | ✅ | The [example app](https://github.com/sitefinitysteve/tenancy-laravel-rust/tree/main/example-app) uses it |
| Telescope tags | ✅ | ➖ | No Telescope in Laravel Rust |
| Livewire, Nova, Horizon, Passport, Sanctum, Fortify, Sail, Spatie | ✅ | ➖ | PHP packages |

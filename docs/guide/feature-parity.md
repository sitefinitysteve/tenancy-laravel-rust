# Versus stancl/tenancy

A feature-by-feature comparison between [Tenancy for Laravel v4](https://v4.tenancyforlaravel.com) (`stancl/tenancy`) and this package. For API equivalents and design differences, see [Coming from stancl/tenancy](/guide/coming-from-stancl).

✅ supported · 🟡 partial · ❌ not yet · ➖ not needed here

| Feature | v4 (PHP) | Rust | Notes |
| --- | :---: | :---: | --- |
| **Only here** | | | |
| Strict unscoped-query mode | ❌ | ✅ | [`TENANCY_STRICT`](/guide/central#strict-mode) rejects queries outside a tenant scope or `tenancy::central(..)` instead of falling back to central |
| Cap on open tenant pools | ❌ | ✅ | [`TENANCY_MAX_OPEN_TENANTS`](/guide/isolation-modes#connections) closes the least recently used idle pool once the cap is reached; with [`TENANCY_OPEN_TENANT_WAIT`](/guide/isolation-modes#a-limit-that-holds-under-load), work waits for room instead of going over, except a tenant's work that runs as another tenant |
| Reserved tenant keys | ❌ | ✅ | Built-in list (`www`, `api`, `admin`, …), nested central domains, [`TENANCY_RESERVED_KEYS`](/guide/identification#reserved-keys), `tenancy::is_reserved`, and [`TenantKey`](/guide/tenants#validating-keys-at-sign-up) |
| Durable workflows | ➖ | 🟡 | Laravel Rust only. Runs wait in the central database; scoped with [`tenancy::workflow`](/guide/queues#workflows) and `tenancy::queue::as_tenant` |
| `make:tenant-migration` | ❌ | ✅ | Scaffolds a migration under `database/migrations/tenant` |
| `tenants:sync` | ❌ | ✅ | Reconciles [synced resources](/guide/syncing#bulk-writes-and-repairing-drift) across tenants |
| `tenants:drop` | ❌ | ✅ | Drops tenant databases or schemas from the CLI |
| Reusable CLI tenant filter | ❌ | ✅ | [`tenancy::console::Tenants`](/guide/commands#writing-a-command-of-your-own) adds `--tenant` and `--skip-tenant` to your own commands |
| **Tenants** | | | |
| Tenant model | ✅ | ✅ | Your own model with [`impl Tenantable`](/guide/tenants) |
| `data` column, virtual attributes | ✅ | ➖ | Your model uses ordinary typed columns |
| Current tenant | ✅ | ✅ | `Tenant::current()`, or [`Current<Tenant>`](/guide/tenants#the-current-tenant) (`Option<Current<Tenant>>` on shared routes) |
| Tenant key generators | ✅ | ➖ | The key comes from your model's `route_key`, so you generate UUIDs/ULIDs however you like |
| Run code as a tenant | ✅ | ✅ | [`tenant.run(..)`](/guide/running-as-a-tenant) and `try_run(..)` |
| Run code as central | ✅ | ✅ | `tenancy::central(..)` |
| Separate central connection | ✅ | ✅ | Uses your default connection; [`TENANCY_STRICT`](/guide/central#strict-mode) rejects unscoped work |
| `initialize()`, `end()`, `reinitialize()` | ✅ | ✅ | [`tenant.run(..)`](/guide/running-as-a-tenant) does the same job as one scope. A global switch can't work here: requests run at the same time, so one tenant's switch would leak into another's request ([why](/guide/design)) |
| Event system and job pipelines | ✅ | ➖ | Call `create_database()` wherever you want provisioning to happen |
| `Tenancy::$findWith` | ✅ | ✅ | [`.find_with((Tenant::plan, Tenant::domains))`](/guide/tenants#loading-relations-with-the-tenant) on `TenancyServiceProvider` |
| Pending tenants | ✅ | ✅ | Opt-in [`HasPending`](/guide/tenants#pending-tenants) + `.pending_tenants()`, `pull_pending`, `tenants:pending-create`, `tenants:pending-clear` (no `--older-than-days`) |
| Maintenance mode for one tenant | ✅ | ✅ | Opt-in [`MaintenanceMode`](/guide/tenants#maintenance-mode) + `.maintenance_mode()`, typed `TenantDownForMaintenance` (`503`) |
| `tenants:down`, `tenants:up` | ✅ | ✅ | Backed by [`MaintenanceMode`](/guide/tenants#maintenance-mode) |
| **Keeping tenants apart** | | | |
| Database per tenant | ✅ | ✅ | Default mode; supports PostgreSQL, MySQL, and SQLite |
| PostgreSQL schema per tenant | ✅ | ✅ | [`TENANCY_ISOLATION=schema`](/guide/isolation-modes#a-schema-for-each-tenant) |
| PostgreSQL role per tenant schema | ✅ | ✅ | `TENANCY_SCHEMA_ROLES=true`; with [`TENANCY_SCHEMA_USERS`](/guide/isolation-modes#a-user-for-each-tenant), each tenant's connection signs in as its role, so it can't reset its way out |
| PostgreSQL row-level security | ✅ | ✅ | [`TENANCY_ISOLATION=rows`](/guide/isolation-modes#shared-tables) |
| Single-DB tenancy (MySQL, SQLite) | ✅ | ❌ | Laravel Rust does not have global model scopes |
| MySQL user per tenant database | ✅ | ✅ | [`TENANCY_DATABASE_USERS`](/guide/isolation-modes#what-a-database-doesnt-stop-on-mysql), with passwords derived from `APP_KEY` |
| Microsoft SQL Server | ✅ | ➖ | Laravel Rust has no SQL Server driver |
| Dedicated database server | ✅ | ✅ | [`database_server`](/guide/tenants#a-database-server-of-the-tenants-own) |
| Custom database names | ✅ | ✅ | [`Database::column(Tenant::database)`](/guide/tenants#the-tenants-database) |
| Create and drop tenant databases | ✅ | ✅ | `create_database()`, `drop_database()` |
| Hardened tenant connections | ✅ | ✅ | Always on. A tenant database that holds your tenants table (your central database, or a copy of it), or that another tenant already uses, is refused before its first use. [Checked again](/guide/isolation) once a minute, or on every use with `TENANCY_CHECK_INTERVAL=0` |
| Block SQLite `ATTACH` | ✅ | ❌ | |
| Drop tenant DBs on `migrate:fresh` | ✅ | 🟡 | Not supported: Laravel Rust 0.3 has no event before `migrate:fresh` drops tables; run [`tenants:drop`](/guide/commands#tenants-drop) first |
| **Identification and routes** | | | |
| By subdomain | ✅ | ✅ | Enabled automatically |
| By custom domain | ✅ | ✅ | [`find_by_domain`](/guide/identification#a-domain-of-the-tenants-own) |
| Single-domain tenants | ✅ | ✅ | |
| By URL path | ✅ | ✅ | [`IdentifyTenantByPath`](/guide/identification#a-path-that-names-the-tenant) |
| By request header | ✅ | ✅ | [`TENANCY_HEADER`](/guide/identification#a-header-that-names-the-tenant) (`api` routes only) |
| By cookie or query string | ✅ | ➖ | Browsers send cookies automatically, which risks cross-tenant session hijacking; use a [header](/guide/identification#a-header-that-names-the-tenant) instead |
| By `Origin` header | ✅ | ✅ | [`TENANCY_ORIGIN`](/guide/identification#the-page-that-made-the-request) (`api` routes only) |
| Cached tenant lookups | ✅ | ✅ | [`TENANCY_LOOKUP_CACHE`](/guide/identification#remembering-the-tenant) |
| Early identification | ✅ | ➖ | No controller constructors run before middleware |
| Central, tenant, universal routes | ✅ | ✅ | [`RequireCentral` and `RequireTenant`](/guide/identification#tenant-routes-and-central-routes) |
| Session scoping | ✅ | ✅ | Automatic for domains; [`ScopeSessions`](/guide/identification#sessions-with-path-identification) for path identification |
| Route cloning | ✅ | ➖ | Handlers are plain functions, so register them in each group or leave them [universal](/guide/identification#tenant-routes-and-central-routes) |
| Cross-domain redirect | ✅ | ✅ | Redirect to [`tenant.url(..)`](/guide/files-and-urls#urls) |
| **Bootstrappers** | | | |
| Database | ✅ | ✅ | Connections follow the async scope automatically |
| Sessions in tenant database | ✅ | ✅ | Works automatically with `SESSION_DRIVER=database` |
| Cache | ✅ | 🟡 | Automatic with the [database store](/guide/cache#the-database-store); shared stores require [`tenancy::cache::key`](/guide/cache#stores-every-tenant-shares) |
| Filesystem | ✅ | 🟡 | Prefix paths with [`tenancy::storage::path`](/guide/files-and-urls#files) |
| Asset controller & `Storage::url()` | ✅ | 🟡 | [`tenancy::storage::asset`](/guide/files-and-urls#serving-a-tenants-files) serves public tenant files; no symlinks or `Storage::url()` |
| Queue | ✅ | 🟡 | Jobs opt in with [`TenantAware`](/guide/queues) |
| Root URL | ✅ | ✅ | [`tenant.url(..)`](/guide/files-and-urls#urls) |
| URL generator (`{tenant}` defaults) | ✅ | 🟡 | [`tenancy::url::to`](/guide/files-and-urls#urls) links to the current tenant in any job or `run` block; Laravel's own URL helpers use `APP_URL` outside a request |
| Log channel | ✅ | 🟡 | Log lines include the tenant key; no separate log files per tenant |
| Tenant config | ✅ | ➖ | App config is process-wide; read per-tenant settings from [`Current<Tenant>`](/guide/tenants#the-current-tenant) |
| Mail | ✅ | ❌ | No mail settings per tenant. Queued mail sends what the tenant rendered; see [Notifications and mail](/guide/queues#notifications-and-mail) |
| Broadcasting | ✅ | 🟡 | [`tenancy::broadcast::channel`](/guide/broadcasting) prefixes channel names and [`TenantChannel`](/guide/broadcasting#authorizing-a-tenants-channel) authorizes them; no per-tenant Reverb credentials |
| Redis | ✅ | 🟡 | Prefix keys with [`tenancy::redis::key`](/guide/cache#redis); no automatic command prefix |
| Scout | ✅ | 🟡 | Default `database` engine [searches only tenant rows](/guide/search); semantic search needs [`SEARCH_QUEUE` off](/guide/search#semantic-search); external engines share one index |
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
| `tenants:run` | ✅ | ❌ | [Write a command](/guide/commands#writing-a-command-of-your-own) using `tenancy::console::Tenants` and `tenant.run(..)` |
| `tenant:tinker` | ✅ | ➖ | Laravel Rust has no `tinker` |
| Tenant schema dumps | ✅ | ✅ | [`tenants:dump`](/guide/migrations#schema-dumps) |
| **Features and integrations** | | | |
| User impersonation | ✅ | ✅ | [`tenancy::impersonation`](/guide/impersonation), which can also [record who's impersonating](/guide/impersonation#who-s-impersonating) |
| Testing helpers | ✅ | ✅ | [`for_tenant` and `with_tenant_session`](/guide/testing) |
| Resource syncing | ✅ | 🟡 | [One-way syncing](/guide/syncing) from central to attached tenants; `database` and `schema` isolation only (`rows` refused in v1); no soft-delete syncing yet |
| Vite, `tenant_asset()` | ✅ | 🟡 | Route [`tenancy::storage::asset`](/guide/files-and-urls#serving-a-tenants-files) for tenant files; Vite builds shared app assets |
| Inertia | ✅ | ✅ | Used in the [example app](https://github.com/sitefinitysteve/tenancy-laravel-rust/tree/main/example-app) |
| Telescope tags | ✅ | ➖ | No Telescope in Laravel Rust |

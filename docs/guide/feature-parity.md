# Versus stancl/tenancy

A feature-by-feature comparison between [Tenancy for Laravel v4](https://v4.tenancyforlaravel.com) (`stancl/tenancy`) and this package, with a column for [jonobuilds/laravel-rust-tenancy](https://github.com/jonobuilds/laravel-rust-tenancy), another Laravel Rust tenancy package. The notes explain each row and where the packages differ. For API equivalents and design differences, see [Coming from stancl/tenancy](/guide/coming-from-stancl).

✅ supported · 🟡 partial · ❌ not yet · ➖ not needed here

| Feature | This package | [Stancl PHP v4](https://github.com/archtechx/tenancy) | [jonobuilds](https://github.com/jonobuilds/laravel-rust-tenancy) | Notes |
| --- | :---: | :---: | :---: | --- |
| **Only here** | | | | |
| Per-query tenant check | ✅ | ❌ | ✅ | Always on. A query on a tenant's connection from any work but that tenant's own is [refused](/guide/isolation#whats-guaranteed), even when the connection was kept from a `run` block or handed to another task |
| Record of whose each database is | ✅ | ❌ | 🟡 | Every tenant DB/schema [records its tenant's id](/guide/tenants#whose-database-it-is) by default ([`tenants:adopt`](/guide/commands#tenants-adopt) for pre-0.17 DBs); jonobuilds makes it opt-in |
| Strict unscoped-query mode | ✅ | ❌ | 🟡 | [`TENANCY_STRICT`](/guide/central#strict-mode) rejects any query outside a tenant scope or `tenancy::central(..)`; jonobuilds only blocks tenant tables on central |
| Cap on open tenant pools | ✅ | ❌ | 🟡 | [`TENANCY_MAX_OPEN_TENANTS`](/guide/isolation-modes#connections) evicts LRU idle pools and [`TENANCY_OPEN_TENANT_WAIT`](/guide/isolation-modes#a-limit-that-holds-under-load) waits for room; jonobuilds only caps idle cached connections |
| Reserved tenant keys | ✅ | ❌ | ✅ | Built-in list (`www`, `api`, `admin`, …), nested central domains, [`TENANCY_RESERVED_KEYS`](/guide/identification#reserved-keys), `tenancy::is_reserved`, and [`TenantKey`](/guide/tenants#validating-keys-at-sign-up) |
| Durable workflows | 🟡 | ➖ | 🟡 | Laravel Rust only. Both store runs in central and require wrapping steps ([`tenancy::workflow`](/guide/queues#workflows) / `workflows::as_tenant`) |
| `make:tenant-migration` | ✅ | ❌ | ❌ | Scaffolds a migration under `database/migrations/tenant` |
| `tenants:sync` | ✅ | ❌ | ✅ | Reconciles [synced resources](/guide/syncing#bulk-writes-and-repairing-drift) across tenants |
| `tenants:drop` | ✅ | ❌ | ✅ | Drops tenant databases or schemas from the CLI |
| Reusable CLI tenant filter | ✅ | ❌ | 🟡 | [`tenancy::console::Tenants`](/guide/commands#writing-a-command-of-your-own) adds `--tenant` and `--skip-tenant`; jonobuilds only takes a single `--tenant` |
| `tenants:check` | ✅ | ❌ | ✅ | [Checks](/guide/commands#tenants-check) your tenants for shared keys or databases, leftover databases, PostgreSQL tenant roles that may connect to central, pending migrations and shared cache stores, and exits `1` on a problem that could leak, or with `--require-migrated` until every tenant is migrated |
| Tenant settings | ✅ | ❌ | ✅ | [`tenant.settings()`](/guide/tenants#settings) and `tenancy::settings()`, kept by the tenant's primary key, so a later tenant given the key reads none |
| Closing tenants | ✅ | ❌ | 🟡 | [`close_in`](/guide/tenants#closing-tenants) / `reopen` with hourly `tenants:prune`; experimental in jonobuilds (tracked by key) |
| Staged migration rollouts | ✅ | ❌ | ✅ | [`tenants:migrate --first acme --chunk 50`](/guide/commands#rolling-a-migration-out-in-stages) stops after the first stage with a failure, and `--plan` shows the stages first |
| Signed URLs for one tenant | ✅ | ❌ | ✅ | [`tenancy::url::signed_route`](/guide/files-and-urls#signed-urls-for-one-tenant) signs the tenant's primary key into the URL |
| Backups and restore | ❌ | ❌ | 🟡 | Not here yet (Laravel Rust 0.4 has no data dump); jonobuilds has `tenants:backup` and experimental `tenants:restore` |
| [**Tenants**](/guide/tenants) | | | | |
| Tenant model | ✅ | ✅ | ✅ | Any model with [`impl Tenantable`](/guide/tenants) |
| `data` column, virtual attributes | ➖ | ✅ | ➖ | The tenant model uses ordinary typed columns |
| Current tenant | ✅ | ✅ | ✅ | `Tenant::current()`, or [`Current<Tenant>`](/guide/tenants#the-current-tenant) (`Option<Current<Tenant>>` on shared routes) |
| Tenant key generators | ➖ | ✅ | ➖ | The key comes from the tenant model's `route_key`, so you can generate UUIDs/ULIDs however you like |
| Run code as a tenant | ✅ | ✅ | ✅ | [`tenant.run(..)`](/guide/running-as-a-tenant) and `try_run(..)` |
| Run code as central | ✅ | ✅ | ✅ | `tenancy::central(..)` |
| Separate central connection | ✅ | ✅ | ✅ | Uses the default connection; [`TENANCY_STRICT`](/guide/central#strict-mode) rejects unscoped work |
| `initialize()`, `end()`, `reinitialize()` | ✅ | ✅ | ✅ | [`tenant.run(..)`](/guide/running-as-a-tenant) does the same job as one scope. A global switch can't work here: requests run at the same time, so one tenant's switch would leak into another's request ([why](/guide/design)) |
| Event system and job pipelines | 🟡 | ✅ | ✅ | Five DB and maintenance [events](/guide/tenants#events) carrying the tenant model. A new tenant's setup can run as a resumable [provisioning](/guide/provisioning) workflow that keeps it closed until done, but there are no general job pipelines; v4 and jonobuilds have pipelines |
| `Tenancy::$findWith` | ✅ | ✅ | ✅ | [`.find_with((Tenant::plan, Tenant::domains))`](/guide/tenants#loading-relations-with-the-tenant) on `TenancyServiceProvider` |
| Pending tenants | ✅ | ✅ | 🟡 | Opt-in [`HasPending`](/guide/tenants#pending-tenants) with `pull_pending` and `tenants:pending-*` (no `--older-than-days`); jonobuilds doesn't support MySQL |
| Maintenance mode for one tenant | ✅ | ✅ | ✅ | Opt-in [`MaintenanceMode`](/guide/tenants#maintenance-mode) + `.maintenance_mode()`, typed `TenantDownForMaintenance` (`503`) |
| `tenants:down`, `tenants:up` | ✅ | ✅ | ✅ | Backed by [`MaintenanceMode`](/guide/tenants#maintenance-mode) |
| [**Keeping tenants apart**](/guide/isolation) | | | | |
| Database per tenant | ✅ | ✅ | ✅ | Default mode; supports PostgreSQL, MySQL, and SQLite |
| PostgreSQL schema per tenant | ✅ | ✅ | ❌ | [`TENANCY_ISOLATION=schema`](/guide/isolation-modes#a-schema-for-each-tenant) |
| PostgreSQL role per tenant schema | ✅ | ✅ | ❌ | `TENANCY_SCHEMA_ROLES=true`; with [`TENANCY_SCHEMA_USERS`](/guide/isolation-modes#a-user-for-each-tenant), each tenant's connection signs in as its role, so it can't reset its way out |
| PostgreSQL row-level security | ✅ | ✅ | ❌ | [`TENANCY_ISOLATION=rows`](/guide/isolation-modes#shared-tables) |
| Single-DB tenancy (MySQL, SQLite) | ❌ | ✅ | 🟡 | Laravel Rust has no global model scopes; jonobuilds has an experimental `for_tenant()` mode with best-effort write guards |
| MySQL user per tenant database | ✅ | ✅ | ✅ | [`TENANCY_DATABASE_USERS`](/guide/isolation-modes#what-a-database-doesnt-stop-on-mysql), with passwords derived from `APP_KEY` |
| PostgreSQL role per tenant database | ✅ | ✅ | ✅ | [`TENANCY_DATABASE_USERS`](/guide/isolation-modes#a-role-for-each-tenant-on-postgresql) on PostgreSQL 15+: each tenant's connection signs in as a role of its own that can reach only its database |
| Microsoft SQL Server | ➖ | ✅ | ➖ | Laravel Rust has no SQL Server driver |
| Dedicated database server | ✅ | ✅ | ✅ | [`database_server`](/guide/tenants#a-database-server-of-the-tenants-own) |
| Custom database names | ✅ | ✅ | 🟡 | Per-tenant column via [`Database::column`](/guide/tenants#the-tenants-database); jonobuilds only allows a prefix + key |
| Create and drop tenant databases | ✅ | ✅ | ✅ | `create_database()`, `drop_database()` |
| Hardened tenant connections | ✅ | ✅ | ✅ | Always on. A tenant database that holds your tenants table (your central database, or a copy of it), that another tenant already uses, or that records another tenant as its owner, is refused before its first use. [Checked again](/guide/isolation) once a minute, or on every use with `TENANCY_CHECK_INTERVAL=0` |
| Block SQLite `ATTACH` | ✅ | ✅ | ✅ | Always on: a tenant's SQLite connection [refuses](/guide/isolation#whats-guaranteed) `ATTACH`, `DETACH` and `VACUUM INTO`, and only those statements, so a column named `attach` still works |
| Drop tenant DBs on `migrate:fresh` | 🟡 | ✅ | ❌ | Not supported: Laravel Rust 0.4 has no event before `migrate:fresh` drops tables; run [`tenants:drop`](/guide/commands#tenants-drop) first |
| [**Identification and routes**](/guide/identification) | | | | |
| By subdomain | ✅ | ✅ | ✅ | Enabled automatically |
| By custom domain | ✅ | ✅ | ✅ | [`find_by_domain`](/guide/identification#a-domain-of-the-tenants-own) |
| Single-domain tenants | ✅ | ✅ | ✅ | |
| By URL path | ✅ | ✅ | ✅ | [`IdentifyTenantByPath`](/guide/identification#a-path-that-names-the-tenant) |
| By request header | ✅ | ✅ | ✅ | [`TENANCY_HEADER`](/guide/identification#a-header-that-names-the-tenant) (`api` routes only) |
| By cookie or query string | ➖ | ✅ | 🟡 | Skipped here (cookies risk cross-tenant hijacking; use a [header](/guide/identification#a-header-that-names-the-tenant)); jonobuilds supports query string only |
| By `Origin` header | ✅ | ✅ | ✅ | [`TENANCY_ORIGIN`](/guide/identification#the-page-that-made-the-request) (`api` routes only) |
| Cached tenant lookups | ✅ | ✅ | ❌ | [`TENANCY_LOOKUP_CACHE`](/guide/identification#remembering-the-tenant) |
| Early identification | ➖ | ✅ | ➖ | No controller constructors run before middleware |
| Central, tenant, universal routes | ✅ | ✅ | ✅ | [`RequireCentral` and `RequireTenant`](/guide/identification#tenant-routes-and-central-routes) |
| Session scoping | ✅ | ✅ | ✅ | Automatic for domains; [`ScopeSessions`](/guide/identification#sessions-with-path-identification) for path identification |
| Route cloning | ➖ | ✅ | ➖ | Handlers are plain functions, so register them in each group or leave them [universal](/guide/identification#tenant-routes-and-central-routes) |
| Cross-domain redirect | ✅ | ✅ | ✅ | Redirect to [`tenant.url(..)`](/guide/files-and-urls#urls) |
| **Bootstrappers** | | | | |
| Database | ✅ | ✅ | ✅ | Connections follow the async scope automatically |
| Sessions in tenant database | ✅ | ✅ | ❌ | Works automatically with `SESSION_DRIVER=database` |
| Cache | 🟡 | ✅ | ✅ | Automatic on the [database store](/guide/cache#the-database-store), manual [`tenancy::cache::key`](/guide/cache#stores-every-tenant-shares) on shared stores; v4 and jonobuilds scope shared stores automatically |
| Filesystem | 🟡 | ✅ | 🟡 | Prefix paths with [`tenancy::storage::path`](/guide/files-and-urls#files); jonobuilds uses a `TenantDisk` wrapper |
| Asset controller & `Storage::url()` | 🟡 | ✅ | 🟡 | [`tenancy::storage::asset`](/guide/files-and-urls#serving-a-tenants-files) serves public files (no `Storage::url()`); jonobuilds has `TenantDisk` URLs but no asset route |
| Queue | 🟡 | ✅ | 🟡 | Opt-in per job via [`TenantAware`](/guide/queues) (both Rust packages); automatic in v4 |
| Root URL | ✅ | ✅ | ✅ | [`tenant.url(..)`](/guide/files-and-urls#urls) |
| URL generator (`{tenant}` defaults) | 🟡 | ✅ | 🟡 | Explicit [`tenancy::url::to`](/guide/files-and-urls#urls) (jonobuilds has `urls::to`); Laravel's own helpers aren't rewritten |
| Log channel | 🟡 | ✅ | 🟡 | Tenant key on log lines/spans, no per-tenant log files (both Rust packages) |
| Tenant config | ➖ | ✅ | 🟡 | App config is process-wide; use [`Current<Tenant>`](/guide/tenants#the-current-tenant) or [tenant settings](/guide/tenants#settings) (jonobuilds also uses a settings store) |
| Mail | ❌ | ✅ | 🟡 | No per-tenant mail config here; jonobuilds adds a per-tenant sender address (not tenant-aware when queued) |
| Broadcasting | 🟡 | ✅ | 🟡 | Prefixed channels with [`TenantChannel`](/guide/broadcasting#authorizing-a-tenants-channel) auth, no per-tenant Reverb credentials (same in jonobuilds) |
| Redis | 🟡 | ✅ | 🟡 | Manual [`tenancy::redis::key`](/guide/cache#redis) prefix; jonobuilds prefixes its Redis cache store but not direct commands |
| Scout | 🟡 | ✅ | ❌ | Default `database` engine [searches only tenant rows](/guide/search); semantic search needs [`SEARCH_QUEUE` off](/guide/search#semantic-search); external engines share one index |
| [**Migrations**](/guide/migrations) **and** [**commands**](/guide/commands) | | | | |
| Tenant migrations | ✅ | ✅ | ✅ | `database/migrations/tenant` |
| `tenants:list` | ✅ | ✅ | ✅ | |
| `tenants:migrate` | ✅ | ✅ | ✅ | |
| Parallel migrations | ✅ | ✅ | 🟡 | `--concurrency N`; jonobuilds only parallelizes batches via `--rolling` |
| `--skip-failing` | ➖ | ✅ | ➖ | One tenant's failure never stops the remaining tenants |
| `--skip-tenants` | ✅ | ✅ | ❌ | `--skip-tenant` (repeatable) |
| `tenants:migrate-fresh` | ✅ | ✅ | ✅ | |
| `tenants:seed` | ✅ | ✅ | ✅ | |
| `tenants:rollback` | ➖ | ✅ | ➖ | Laravel Rust migrations are forward-only |
| `tenants:run` | 🟡 | ✅ | 🟡 | Runs registered commands one tenant at a time via [`.tenant_command`](/guide/commands#tenants-run) (both Rust packages) |
| `tenant:tinker` | ➖ | ✅ | ➖ | Laravel Rust has no `tinker` |
| Tenant schema dumps | ✅ | ✅ | ❌ | [`tenants:dump`](/guide/migrations#schema-dumps) |
| **Features and integrations** | | | | |
| User impersonation | ✅ | ✅ | ✅ | [`tenancy::impersonation`](/guide/impersonation): [sign in from central](/guide/impersonation#signing-in) with one route, and [record who's impersonating](/guide/impersonation#who-s-impersonating) |
| Testing helpers | ✅ | ✅ | ✅ | [`for_tenant` and `with_tenant_session`](/guide/testing) |
| Resource syncing | 🟡 | ✅ | 🟡 | [One-way](/guide/syncing) from central (`database`/`schema` only, no soft deletes); jonobuilds is experimental one-way via `tenants:sync` |
| Vite, `tenant_asset()` | 🟡 | ✅ | 🟡 | [`tenancy::storage::asset`](/guide/files-and-urls#serving-a-tenants-files) for tenant files (jonobuilds uses `TenantDisk` URLs); no `tenant_asset()` helper |
| Inertia | ✅ | ✅ | ✅ | Works as it is: pages render inside the tenant's request |
| Telescope tags | ➖ | ✅ | ➖ | No Telescope in Laravel Rust |

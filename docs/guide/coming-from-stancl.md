# Coming from stancl/tenancy (PHP) {#coming-from-stancl-tenancy}

If you use [stancl/tenancy](https://tenancyforlaravel.com) in a PHP application, this guide maps its APIs to their Laravel Rust equivalents.

## What maps across

| stancl/tenancy (PHP) | This package (Rust) |
| --- | --- |
| `$tenant->run(fn () => ...)` | `tenant.run(async { ... }).await` |
| `tenancy()->central(fn () => ...)` | `tenancy::central(async { ... }).await` |
| `tenant()` / `Tenant::current()` | `Tenant::current().await?` |
| `tenant('id')` | `tenancy::key()` |
| `Tenant` base model | Your own model with `impl Tenantable` |
| `CentralConnection` trait | `#[model(connection = "..")]` |
| `InitializeTenancyBySubdomain` | `IdentifyTenant` (registered automatically) |
| `InitializeTenancyByDomain` | [`Tenantable::find_by_domain`](/guide/identification#a-domain-of-the-tenant-s-own) |
| `InitializeTenancyByRequestData` | [`TENANCY_HEADER`](/guide/identification#a-header-that-names-the-tenant) |
| `InitializeTenancyByPath` | [`IdentifyTenantByPath`](/guide/identification#a-path-that-names-the-tenant) |
| `InitializeTenancyByOriginHeader` | [`TENANCY_ORIGIN`](/guide/identification#the-page-that-made-the-request) |
| `BroadcastChannelPrefixBootstrapper` | [`tenancy::broadcast::channel`](/guide/broadcasting) |
| `tenant_channel()` | A `{tenant}.` pattern with a [`TenantChannel`](/guide/broadcasting#authorizing-a-tenant-s-channel) parameter |
| `FilesystemTenancyBootstrapper` | Open a [scoped disk](/guide/files-and-urls#scoped-disks) or prefix individual paths |
| `RootUrlBootstrapper` | [`tenancy::url::to(..)`](/guide/files-and-urls#urls) for the current tenant, or `tenant.url(..)` for any tenant |
| `CacheTenancyBootstrapper` | A [tenant store](/guide/cache#tenant-stores): `tenant-memory`, `tenant-database` or `tenant-redis` |
| `PreventAccessFromUnwantedDomains` | `RequireCentral` and `RequireTenant` |
| `database/migrations/tenant` | Same directory |
| Multi-database tenancy | `TENANCY_ISOLATION=database` (default) |
| Single-database tenancy with PostgreSQL RLS, `BelongsToTenant` | [`TENANCY_ISOLATION=rows`](/guide/isolation-modes#shared-tables) and `tenancy::rows::belongs_to_tenant` |
| `PermissionControlledPostgreSQLSchemaManager` | `TENANCY_SCHEMA_ROLES=true` with [`TENANCY_SCHEMA_USERS=true`](/guide/isolation-modes#a-user-for-each-tenant) |
| `PostgreSQLSchemaManager` | [`TENANCY_ISOLATION=schema`](/guide/isolation-modes#a-schema-for-each-tenant) for every tenant, or [`Tenantable::isolation_column()`](/guide/isolation-modes#mixing-schemas-and-databases) for schemas and databases in one app |
| `tenancy_db_host`, `tenancy_db_username`, `tenancy_db_password` | [`Tenantable::database_server`](/guide/tenants#a-database-server-of-the-tenant-s-own) |
| Maintenance mode | [`impl MaintenanceMode`](/guide/tenants#maintenance-mode) + `.maintenance_mode()` on `TenancyServiceProvider` |
| Pending tenants | [`impl HasPending`](/guide/tenants#pending-tenants) + `.pending_tenants()` on `TenancyServiceProvider` |
| `central_connection`, `CentralConnection` | Your default connection with `#[model(connection = "..")]`; [`TENANCY_STRICT`](/guide/central#strict-mode) rejects unscoped work |
| `PreventAccessFromUnwantedDomains` | Built in: every request runs through [global identification](/guide/central#where-central-code-runs), and unknown hosts return `404` |
| `central_domains` | `TENANCY_CENTRAL_DOMAINS` |
| Rate limiting with `CacheTenancyBootstrapper` | Laravel's own throttles on a [tenant store](/guide/cache#tenant-stores), or [`tenancy::http::Throttle`](/guide/central#rate-limits) on any store |
| User impersonation | [`tenancy::impersonation`](/guide/impersonation) |
| Universal routes | Any route without `RequireTenant` or `RequireCentral` |
| `tenants:migrate`, `tenants:list`, `tenants:seed`, `tenants:migrate-fresh` | Same commands |
| `ScopeSessions` | Automatic for domains; [`ScopeSessions`](/guide/identification#sessions-with-path-identification) for path identification |
| `tenants:migrate -p` | `tenants:migrate --concurrency N` |
| `--skip-tenants=` | `--skip-tenant` (repeatable) |
| `tenants:down`, `tenants:up` | Same commands, backed by [`put_down_for_maintenance`](/guide/tenants#maintenance-mode) |
| `tenants:pending-create`, `tenants:pending-clear` | Same commands, backed by [`create_pending`](/guide/tenants#pending-tenants) |
| `Tenant::pullPending()` | `Tenant::pull_pending()`, backed by [`claim_pending`](/guide/tenants#pending-tenants) |
| `Tenant::onlyPending()` | `Tenant::only_pending()`, returning `Vec<Self>` instead of a query builder; override it with your own [query](/guide/tenants#pending-tenants) |
| `tenants:dump` | Same command; new tenant databases [load it automatically](/guide/migrations#schema-dumps) |
| `drop_tenant_databases_on_migrate_fresh` | Run [`tenants:drop`](/guide/commands#tenants-drop) before `migrate:fresh` |
| `RedisTenancyBootstrapper` | [`tenancy::redis::key`](/guide/cache#redis) |
| Scout integration | Default `database` search engine, which [queries tenant tables directly](/guide/search) |
| `TenantAssetController`, `tenant_asset()` | [`tenancy::storage::asset`](/guide/files-and-urls#serving-a-tenant-s-files) route handler |
| `PermissionControlledMySQLDatabaseManager` | [`TENANCY_DATABASE_USERS`](/guide/isolation-modes#what-a-database-doesn-t-stop-on-mysql) |
| `PermissionControlledPostgreSQLDatabaseManager` | [`TENANCY_DATABASE_USERS`](/guide/isolation-modes#a-role-for-each-tenant-on-postgresql) on PostgreSQL 15+ |
| `Jobs\CreateDatabase` + `Jobs\MigrateDatabase` | `tenant.create_database()`, or [`tenant.provision()`](/guide/provisioning) to run it in the background |
| `Jobs\DeleteDatabase` | `tenant.drop_database()`, or [`tenant.deprovision()`](/guide/tenants#tearing-a-tenant-down-now) for a teardown that resumes after a failure |
| `JobPipeline` on `TenantCreated` | A [provisioning](/guide/provisioning) recipe, or a `#[listener(queued)]` on [`TenantReady`](/guide/tenants#tenantready) that starts a [`laravel::queue::chain`](/guide/queues#chains-and-batches) inside `event.run(..)` |
| `JobPipeline` on `TenantDeleted` | [`tenant.deprovision()`](/guide/tenants#tearing-a-tenant-down-now), or [`close_in`](/guide/tenants#closing-tenants) and `tenants:prune`, with a [`TenantDeprovisioned`](/guide/tenants#tenantdeprovisioned) listener for your own cleanup |
| `SyncMaster`, `Syncable` | [`impl tenancy::Synced`](/guide/syncing) on the central model and optional [`Hooks` guards](/guide/syncing#guarding-the-copy-model) on `TenantModel` |
| `getSyncedAttributeNames()` | [`Synced::columns()`](/guide/syncing#declaring-synced-columns) returning typed `Columns` pairs |
| `$centralUser->tenants()->attach($tenant)` | [`user.attach(&tenant).await?`](/guide/syncing#attaching-and-detaching) (and `user.detach(&tenant).await?`) |
| `$centralUser->tenants` | [`user.attached_tenants().await?`](/guide/syncing#attaching-and-detaching) |

## Names that changed

Where a name differs from Tenancy for Laravel, Laravel Rust's naming conventions take priority, and Tenancy for Laravel's names fill in the rest:

| stancl/tenancy (PHP) | This package (Rust) | Why |
| --- | --- | --- |
| `tenancy()->initialize($tenant)`, `tenancy()->end()` | `tenant.run(..)` | A tenant is a scope around a piece of work, with nothing to end |
| `tenant()`, `tenancy()->tenant` | `Tenant::current()`, `Current<Tenant>` | Matches Laravel Rust's `Authenticated<User>` |
| `Tenancy::$findWith = ['plan']` | [`.find_with(Tenant::plan)`](/guide/tenants#loading-relations-with-the-tenant) on `TenancyServiceProvider` | Matches Laravel Rust's `with` for eager loading |
| `tenant('id')`, `getTenantKey()` | `tenancy::key()`, `tenant_key()` | Uses "key" consistently, matching `getTenantKey` |
| `Tenant` model, `TenantWithDatabase` | `Tenantable` | A trait on your own model, like `Authenticatable` |
| `InitializeTenancyByDomain`, `...BySubdomain`, `...ByRequestData` | `IdentifyTenant` | One middleware registered automatically; it identifies a tenant rather than mutating global state |
| `InitializeTenancyByPath` | `IdentifyTenantByPath` | Same naming for opt-in path identification |
| `InitializeTenancyByOriginHeader` | `TENANCY_ORIGIN` | An env var like `TENANCY_HEADER`, handled by the existing `api` middleware |
| `BroadcastChannelPrefixBootstrapper` | `tenancy::broadcast::channel` | Explicit helper like `tenancy::cache::key`, since Laravel Rust has no channel-prefix hook |
| `PreventAccessFromUnwantedDomains` | `RequireTenant`, `RequireCentral` | Matches Laravel Rust's `RequireVerifiedEmail`; unknown hosts already return `404` globally |
| `central_connection`, `CentralConnection` | Default connection | Keeps one connection name and one pool for central |
| `tenancy.database.prefix` | `TENANCY_DATABASE_PREFIX` | Configuration uses environment variables, matching Laravel Rust |
| `tenancy_db_name` | [`Database::column(Tenant::database)`](/guide/tenants#the-tenant-s-database) in `Tenantable::database()` | A typed column on your model instead of a magic attribute |
| `DatabaseTenancyBootstrapper::$harden` | Always on | Checked before a tenant's pool is first used, then once every `TENANCY_CHECK_INTERVAL` seconds (default `60`) rather than on every request. Set it to `0` to check every time, as `$harden` does. See [How tenants are kept apart](/guide/isolation) |
| `tenancy_db_host`, `tenancy_db_username`, `tenancy_db_password` | `Tenantable::database_server()` | Single connection URL, matching `DATABASE_URL` |
| `Jobs\CreateDatabase`, `Jobs\MigrateDatabase` | `tenant.create_database()`, or `tenant.provision()` | A direct call, or a [provisioning](/guide/provisioning) recipe whose steps survive a crash and keep the tenant closed until they finish. For jobs that run once a tenant is ready, start a chain from [`TenantReady`](/guide/tenants#tenantready) |
| `Jobs\DeleteDatabase` | `tenant.drop_database()`, or `tenant.deprovision()` | Uses "drop", matching SQL and `tenants:migrate-fresh`. `deprovision` is the [teardown](/guide/tenants#tearing-a-tenant-down-now) that closes the tenant for good, keeps its row, and takes up where it stopped after a failure |
| `JobPipeline::make([...])->shouldBeQueued(true)` | `#[listener(queued)]` with `laravel::queue::chain((..))` | Laravel Rust's own queued listeners and job chains. Give each job in the chain `TenantAware`, so it checks its tenant before it runs |
| `QueueTenancyBootstrapper` | `TenantAware` | Job middleware named alongside `Queueable` |
| `BelongsToTenant` | `tenancy::rows::belongs_to_tenant(tx, "table")` | Configured once in the migration; models need no changes |
| Managed PostgreSQL login routing | [`TENANCY_POSTGRES_USERNAME_SUFFIX`](/guide/isolation-modes#postgresql-connection-usernames) | For [PlanetScale](/guide/planetscale) and similar providers, append a routing identifier at login while keeping the SQL role unchanged |
| `PermissionControlledPostgreSQLSchemaManager` | `TENANCY_SCHEMA_ROLES` and `TENANCY_SCHEMA_USERS` | Environment variables instead of a manager class. With roles alone, connections switch to the tenant's role with `SET ROLE`; add users to sign in as it, as stancl does |
| `PermissionControlledMySQLDatabaseManager` | `TENANCY_DATABASE_USERS` | Same pattern for MySQL |
| `PermissionControlledPostgreSQLDatabaseManager` | `TENANCY_DATABASE_USERS` | The same setting on PostgreSQL 15+: each tenant's database gets a login role of its own, with a password derived from `APP_KEY` |
| `putDownForMaintenance()`, `createPending()` | `MaintenanceMode`, `HasPending` | Opt-in traits on your model, enabled on `TenancyServiceProvider`, matching Laravel Rust's opt-in model traits |
| `UserImpersonation::makeResponse` | `tenancy::impersonation::sign_in::<User>`, or `redeem` | `sign_in` is a ready-made route handler; `redeem` returns an `Impersonation` with `user_id::<K>()?`, `impersonator_id::<K>()?` and `redirect()` so you perform the login yourself. `sign_in` dispatches `tenancy::events::ImpersonationSignedIn` |
| `Events\DatabaseCreated`, `DatabaseMigrated`, `DatabaseDeleted` | `tenancy::events::DatabaseCreated`, `DatabaseMigrated`, `DatabaseDropped` | Name the tenant by key and primary key instead of carrying the model, can be queued, and `event.run(..)` runs as the tenant only while it's still the one the event is about. Dispatched after the work in the central context. Queue a listener with `#[listener(queued)]`, and start a chain inside `event.run(..)` for jobs that run in order |
| `TenantMaintenanceModeEnabled`, `...Disabled` | `MaintenanceModeEnabled`, `MaintenanceModeDisabled` | Dispatched by `tenants:down` and `tenants:up` |
| `tenants:run` | `tenants:run` with `.tenant_command::<..>()` | Runs only commands you register on the provider, since Laravel Rust has no way to run a command by name |
| `tenants:migrate-fresh`, `tenants:seed`, `tenants:list` | Same | |
| `HasTenantOptions` | [`tenancy::console::Tenants`](/guide/commands#writing-a-command-of-your-own) | Adds tenant selection to your commands |
| `--tenants=` | `--tenant` (repeatable) | One tenant per flag, matching Laravel Rust CLI conventions |
| `$centralUser->tenants()` | `user.attached_tenants()` | An app-declared `#[belongs_to_many] tenants` would shadow a trait method named `tenants` |

## What's different

**There is no `tenancy()->initialize()` or `end()`.** PHP processes one request at a time, so it can switch global state and switch it back. Laravel Rust serves many requests concurrently on the same threads, so global switches are unsafe. Instead, tenancy is a scope around a piece of work that ends automatically when the work finishes.

**Tenant cache names include the primary key.** A later tenant with the same slug and a different primary key gets its own entries and locks. See [what the Lean proofs cover](/guide/isolation#isolation-proofs).

**There are no bootstrappers.** Bootstrappers exist to mutate shared singletons on tenant entry and restore them on exit. Without global switches, there is nothing to bootstrap: database connections follow the async scope, and log lines carry the tenant through Laravel's request context.

**Tenants have no `data` JSON column.** Your tenant model is an ordinary Rust struct with typed columns.

**Creating a tenant row does not create its database.** There is no implicit event pipeline behind model creation; call `create_database()`, or [`provision()`](/guide/provisioning) to set the tenant up in the background, explicitly.

**Early identification is not a setting.** PHP needed it because controller constructors can run before route middleware. Laravel Rust handlers are plain functions, and the provider already installs identification ahead of session startup.

**Check worker controls before deploying.** Strict mode rejects a [mixed failover default](/guide/cache#failing-over) that can share tenant data after an idle poll. Stock Laravel Rust 0.7.0 reads restart and pause signals from the default cache even for Redis queues. Run `tenants:check` and check for [`cache-queue-signals`](/guide/cache#strict-mode). Our optional [queue component](/guide/queue-cache) lets you keep application values isolated and use Redis for worker controls. Qualify unique and debounce IDs with `tenancy::cache::key`.

**Queued jobs opt in explicitly.** `QueueTenancyBootstrapper` wraps every job automatically in PHP. Laravel Rust has no global job middleware hook for packages, so tenant jobs declare the [`TenantAware`](/guide/queues) middleware. Laravel Rust's workflows have no PHP counterpart; start them with [`tenancy::workflow::start`](/guide/queues#workflows) and wrap tenant steps with `tenancy::queue::as_tenant`.

**Common platform keys are reserved by default.** Tenancy for Laravel has no built-in reserved subdomain list. Here, keys such as `www`, `api`, and `admin` (plus the first label of any nested central domain) are [reserved out of the box](/guide/identification#reserved-keys): requests naming them return `404`, `create_database()` refuses them, and [`TenantKey`](/guide/tenants#validating-keys-at-sign-up) checks them at sign-up. Add your own with `TENANCY_RESERVED_KEYS` or free built-in keys in `with_config`.

**Resource syncing is one-way.** In Tenancy for Laravel, editing a synced model inside one tenant bubbles back up to the central database and fans out to every other tenant. That lets a tenant admin or a bug in one tenant rewrite a shared user across other tenants they have no access to. Here, [resource syncing](/guide/syncing#why-changes-flow-only-one-way) flows only from central to attached tenants, and optional `Hooks` guards on the copy model protect copy integrity by refusing local creates, deletes, and edits to synced columns.

## Not here yet

These features from Tenancy for Laravel do not have a counterpart yet. See [Versus the competition](/guide/feature-parity) for the complete v4 comparison.

- Single-database tenancy on MySQL and SQLite: requires global model scopes, which Laravel Rust does not have. On PostgreSQL, [shared tables](/guide/isolation-modes#shared-tables) handle this at the database layer.
- `tenants:rollback`: Laravel Rust migrations are forward-only.
- `tenants:run` for any command: only commands you [register](/guide/commands#tenants-run) can be run for each tenant, since Laravel Rust can't run a command by its name.
- [Provisioning](/guide/provisioning) with shared tables or pending tenants: `.provision_with` is refused with `TENANCY_ISOLATION=rows` or `.pending_tenants()`.
- Mail settings for each tenant: keep a sender address in [tenant settings](/guide/tenants#settings) and set it on each message yourself.
- Backups and restore: Laravel Rust 0.7 gives a package no database dump that includes data.
- Stopping an impersonation without logging out: an admin who [impersonates](/guide/impersonation) a user stays signed in as them until they log out. Signing in dispatches `ImpersonationSignedIn`, but nothing announces the end.
- Closing and tearing down tenants with [shared tables](/guide/isolation-modes#shared-tables): a closed tenant's key would be free before its rows were deleted, so `.closing_tenants` and `.deprovisioning()` are refused with `TENANCY_ISOLATION=rows`.
- Prefixing memoized keys for you: Laravel Rust's `cache::memo()` finds a memo by the key you pass before any store sees it, so even a [tenant store](/guide/cache#tenant-stores) can't keep a memo read on both sides of identification apart. Use `tenancy::cache::key` for memoized keys.
- `tenants:pending-clear --older-than-days` and `--older-than-hours`: the package does not inspect your timestamp column for when a tenant became pending.
- Automatic tenant database cleanup inside `migrate:fresh`: Laravel Rust 0.7 dispatches no event before it drops tables, so run `tenants:drop` first.
- Automatic Redis command prefixing and per-tenant external search indexes: Laravel Rust has no hooks for these yet. Use `tenancy::redis::key` and the `database` search engine.

## Running tenant work

Use `tenancy::id()` for the current primary key and `TenantAware.required()` for tenant-only jobs. [Pool counts](/guide/isolation-modes#connections) belong to one process. [Migration coordination](/guide/migrations#coordinating-processes-on-one-machine) is opt-in.


## Operator tools and events

Use [filtered JSON inventory](/guide/commands#tenants-list) to inspect the catalog. Registered commands accept [`--stop-on-failure`](/guide/commands#tenants-run). You can pause and resume a [named migration](/guide/commands#rolling-a-migration-out-in-stages) on one Unix host. Use [scoped uploads](/guide/files-and-urls#attachments) and opt in to [disk counts](/guide/commands#resource-usage).

Maintenance can send [`Retry-After`](/guide/tenants#saying-when-to-retry). Ending an impersonated visit explicitly dispatches [`ImpersonationEnded`](/guide/impersonation#ending-a-visit). See [events and logging](/guide/observability) for the distinction between durable lifecycle events and in-process notifications.

## Opt-in features in 0.29

You can change a [public address](/guide/identification#editable-public-slugs) while keeping the tenant key stable. [Mail identity](/guide/tenants#mail-identity) and [scoped disks](/guide/files-and-urls#scoped-disks) are explicit calls inside tenant work. For scheduled commands use [`only_open()`](/guide/commands#scheduled-work-for-open-tenants). Operators can request [resource measurements](/guide/commands#resource-usage) from `tenants:check`.

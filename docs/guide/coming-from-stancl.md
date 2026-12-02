# Coming from stancl/tenancy

If you know [Tenancy for Laravel](https://tenancyforlaravel.com) (stancl/tenancy), this page maps what you know onto this package, and says where the two differ on purpose.

## What maps across

| Tenancy for Laravel | Here |
| --- | --- |
| `$tenant->run(fn () => ...)` | `tenant.run(async { ... }).await` |
| `tenancy()->central(fn () => ...)` | `tenancy::central(async { ... }).await` |
| `tenant()` / `Tenant::current()` | `Tenant::current().await?` |
| `tenant('id')` | `tenancy::key()` |
| The `Tenant` base model | Your own model, with `impl Tenantable` |
| `CentralConnection` trait | `#[model(connection = "..")]` |
| `InitializeTenancyBySubdomain` | `IdentifyTenant`, installed for you |
| `InitializeTenancyByDomain` | [`Tenantable::find_by_domain`](/guide/identification#a-domain-of-the-tenants-own) |
| `InitializeTenancyByRequestData` | [`TENANCY_HEADER`](/guide/identification#a-header-that-names-the-tenant) |
| `InitializeTenancyByPath` | [`IdentifyTenantByPath`](/guide/identification#a-path-that-names-the-tenant) |
| `InitializeTenancyByOriginHeader` | [`TENANCY_ORIGIN`](/guide/identification#the-page-that-made-the-request) |
| `BroadcastChannelPrefixBootstrapper` | [`tenancy::broadcast::channel`](/guide/broadcasting) |
| `tenant_channel()` | A `{tenant}.` pattern with a [`TenantChannel`](/guide/broadcasting#authorizing-a-tenants-channel) argument |
| `FilesystemTenancyBootstrapper` | [`tenancy::storage::path`](/guide/files-and-urls) |
| `RootUrlBootstrapper` | [`tenant.url(..)`](/guide/files-and-urls#urls) |
| `CacheTenancyBootstrapper` | The [database cache store](/guide/cache), or `tenancy::cache::key` |
| `PreventAccessFromUnwantedDomains` | `RequireCentral` and `RequireTenant` |
| `database/migrations/tenant` | The same directory |
| Multi-database tenancy | `TENANCY_ISOLATION=database`, the default |
| Single-database tenancy with PostgreSQL RLS, `BelongsToTenant` | [`TENANCY_ISOLATION=rows`](/guide/isolation-modes#shared-tables) and `tenancy::belongs_to_tenant` |
| `PermissionControlledPostgreSQLSchemaManager` | `TENANCY_SCHEMA_ROLES=true` |
| `PostgreSQLSchemaManager` | [`TENANCY_ISOLATION=schema`](/guide/isolation-modes#a-schema-for-each-tenant) |
| `tenancy_db_host`, `tenancy_db_username`, `tenancy_db_password` | [`Tenantable::database_server`](/guide/tenants#a-database-server-of-the-tenants-own) |
| Maintenance mode | [`Tenantable::is_down_for_maintenance`](/guide/tenants#maintenance-mode) |
| Pending tenants | [`Tenantable::is_pending`](/guide/tenants#pending-tenants) |
| `central_connection`, `CentralConnection` | Your default connection, and `#[model(connection = "..")]`. [`TENANCY_STRICT`](/guide/central#strict-mode) makes work with no tenant fail unless it's inside `tenancy::central` |
| `PreventAccessFromUnwantedDomains` | Built in: the tenant is identified on [every request](/guide/central#where-central-code-runs), and a host that's nobody's gets a `404` |
| `central_domains` | `TENANCY_CENTRAL_DOMAINS` |
| Rate limiting with `CacheTenancyBootstrapper` | [`tenancy::http::Throttle`](/guide/central#rate-limits) |
| User impersonation | [`tenancy::impersonation`](/guide/impersonation) |
| Universal routes | A route with neither `RequireTenant` nor `RequireCentral` |
| `tenants:migrate`, `tenants:list`, `tenants:seed`, `tenants:migrate-fresh` | The same commands |
| `ScopeSessions` | Installed for you for domains. [`ScopeSessions`](/guide/identification#sessions-with-path-identification) for paths |
| `tenants:migrate -p` | `tenants:migrate --concurrency N` |
| `--skip-tenants=` | `--skip-tenant`, repeated |
| `tenants:down`, `tenants:up` | The same, with [`put_down_for_maintenance`](/guide/tenants#maintenance-mode) |
| `tenants:pending-create`, `tenants:pending-clear` | The same, with [`create_pending`](/guide/tenants#pending-tenants) |
| `Tenant::pullPending()` | `Tenant::pull_pending()`, with [`claim_pending`](/guide/tenants#pending-tenants) |
| `tenants:dump` | The same. New tenants' databases are [built from it](/guide/migrations#schema-dumps) |
| `drop_tenant_databases_on_migrate_fresh` | Run [`tenants:drop`](/guide/commands#tenants-drop) before `migrate:fresh` |
| `RedisTenancyBootstrapper` | [`tenancy::redis::key`](/guide/cache#redis) |
| Scout integration | The `database` search engine, which [searches the tenant's own tables](/guide/search) |
| `TenantAssetController`, `tenant_asset()` | [`tenancy::storage::asset`](/guide/files-and-urls#serving-a-tenants-files), a route handler |
| `PermissionControlledMySQLDatabaseManager` | [`TENANCY_DATABASE_USERS`](/guide/isolation-modes#what-a-database-doesnt-stop-on-mysql) |
| `Jobs\CreateDatabase` + `Jobs\MigrateDatabase` | `tenant.create_database()` |
| `Jobs\DeleteDatabase` | `tenant.drop_database()` |

## Names that changed

Where a name here differs from Tenancy for Laravel's, this is why. Laravel Rust's own word comes first, and Tenancy for Laravel's where Laravel has none.

| Tenancy for Laravel | Here | Why |
| --- | --- | --- |
| `tenancy()->initialize($tenant)`, `tenancy()->end()` | `tenant.run(..)` | A tenant is a scope around a piece of work, with nothing to end |
| `tenant()`, `tenancy()->tenant` | `Tenant::current()`, `Current<Tenant>` | Named like Laravel's `Authenticated<User>` |
| `tenant('id')`, `getTenantKey()` | `tenancy::key()`, `tenant_key()` | "Key" throughout, as in `getTenantKey` |
| The `Tenant` model, `TenantWithDatabase` | `Tenantable` | A trait for your own model, like `Authenticatable` |
| `InitializeTenancyByDomain`, `...BySubdomain`, `...ByRequestData` | `IdentifyTenant` | One middleware, installed for you. "Identify" is what it does: nothing is initialized |
| `InitializeTenancyByPath` | `IdentifyTenantByPath` | The same, for the one you add yourself |
| `InitializeTenancyByOriginHeader` | `TENANCY_ORIGIN` | A setting, as `TENANCY_HEADER` is. Both are read by the middleware already on your `api` group |
| `BroadcastChannelPrefixBootstrapper` | `tenancy::broadcast::channel` | A helper you call where you name a channel, like `tenancy::cache::key`. Laravel Rust has no hook to rename channels for you |
| `PreventAccessFromUnwantedDomains` | `RequireTenant`, `RequireCentral` | Named like Laravel's `RequireVerifiedEmail`. Hosts that are nobody's are refused without a middleware |
| `central_connection`, `CentralConnection` | Your default connection | One name and one pool for central |
| `tenancy.database.prefix` | `TENANCY_DATABASE_PREFIX` | Settings are environment variables, as Laravel Rust's are |
| `tenancy_db_name` | `Tenantable::database()` | A method on your model in place of an internal key |
| `tenancy_db_host`, `tenancy_db_username`, `tenancy_db_password` | `Tenantable::database_server()` | One URL, as `DATABASE_URL` is |
| `Jobs\CreateDatabase`, `Jobs\MigrateDatabase` | `tenant.create_database()` | A call you make, in place of a job pipeline |
| `Jobs\DeleteDatabase` | `tenant.drop_database()` | "Drop", as SQL and `tenants:migrate-fresh` say |
| `QueueTenancyBootstrapper` | `TenantAware` | A job middleware, named beside `Queueable` |
| `BelongsToTenant` | `tenancy::belongs_to_tenant(tx, "table")` | A line in the migration. Your models need nothing |
| `PermissionControlledPostgreSQLSchemaManager` | `TENANCY_SCHEMA_ROLES` | A setting in place of a class to choose |
| `PermissionControlledMySQLDatabaseManager` | `TENANCY_DATABASE_USERS` | The same, for MySQL |
| `putDownForMaintenance()`, `createPending()` | `put_down_for_maintenance()`, `create_pending()`, `claim_pending()` | Methods you write on your model, since only it knows its columns |
| `UserImpersonation::makeResponse` | `tenancy::impersonation::redeem` | It returns who to sign in as, and you sign them in |
| `tenants:migrate-fresh`, `tenants:seed`, `tenants:list` | The same | |
| `--tenants=` | `--tenant`, repeated | One tenant for each flag, as Laravel Rust's options read |

## What's different

**There's no `tenancy()->initialize()` and no `end()`.** A PHP process handles one request at a time, so it can switch the whole application to a tenant and switch it back. A Laravel Rust server handles many requests at once on the same threads, so a switch would be visible to all of them. Here a tenant is a scope around a piece of work, and the scope ends when the work does.

**There are no bootstrappers.** Bootstrappers exist to change shared state when tenancy starts and change it back when it ends. Without the switch, there's nothing to bootstrap. The database connection follows the scope, and log lines carry the tenant because Laravel's context does.

**Tenants have no `data` column.** Your tenant model is an ordinary model, with ordinary typed columns.

**Creating a tenant doesn't create its database.** There's no event pipeline behind your model. You call `create_database` when you want it to happen.

**Early identification isn't a setting.** It exists in PHP because a controller's constructor can run before route middleware. Handlers here are functions, so that problem doesn't arise. The one ordering that matters, identifying the tenant before the session starts, is handled by where the provider installs the middleware.

**Queued jobs opt in.** `QueueTenancyBootstrapper` makes every job tenant-aware. Laravel Rust has no hook for a package to do that, so each job that needs it declares the [`TenantAware`](/guide/queues) middleware.

## Not here yet

These parts of Tenancy for Laravel have no counterpart. [Versus stancl/tenancy](/guide/feature-parity) lists every v4 feature, done or not.

- **Single-database tenancy on MySQL and SQLite.** It needs model scopes that apply to every query, which Laravel Rust doesn't have. On PostgreSQL, [shared tables](/guide/isolation-modes#shared-tables) do the same job in the database.
- **`tenants:rollback`.** Laravel Rust's migrations only go forward, so there's nothing to roll back to.
- **`tenants:run`.** Laravel Rust starts every command in a context of its own, on the central database, so a command run from another command can't be made to run as a tenant. [Write a command](/guide/commands#writing-a-command-of-your-own) that uses `tenant.run(..)` instead.
- **`tenants:pending-clear --older-than-days`**, and `--older-than-hours`. The package can't read when a tenant became pending.
- **Dropping tenant databases as part of `migrate:fresh`.** Laravel Rust has no way for a package to replace a framework command only when a setting asks for it, so run `tenants:drop` first.
- **A Redis prefix and a search index for each tenant.** Laravel Rust has no hook to prefix every Redis command or name an index per tenant. Use `tenancy::redis::key`, and the `database` search engine.
- **Resource syncing**, which copies a model such as a user between your central database and tenants' databases.

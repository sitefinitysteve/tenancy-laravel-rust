# Coming from Tenancy for Laravel

If you know [Tenancy for Laravel](https://tenancyforlaravel.com), this page maps what you know onto this package, and says where the two differ on purpose.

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
| `central_connection`, `CentralConnection` | [`TENANCY_CENTRAL_CONNECTION`](/guide/central#a-central-connection-of-its-own) and `#[model(connection = "..")]` |
| `PreventAccessFromUnwantedDomains` | Built in: the tenant is identified on [every request](/guide/central#where-central-code-runs) |
| User impersonation | [`tenancy::impersonation`](/guide/impersonation) |
| Universal routes | A route with neither `RequireTenant` nor `RequireCentral` |
| `tenants:migrate`, `tenants:list`, `tenants:seed`, `tenants:migrate-fresh` | The same commands |
| `ScopeSessions` | Installed for you for domains. [`ScopeSessions`](/guide/identification#sessions-with-path-identification) for paths |
| `tenants:migrate -p` | `tenants:migrate --concurrency N` |
| `Jobs\CreateDatabase` + `Jobs\MigrateDatabase` | `tenant.create_database()` |
| `Jobs\DeleteDatabase` | `tenant.drop_database()` |

## What's different

**There's no `tenancy()->initialize()` and no `end()`.** A PHP process handles one request at a time, so it can switch the whole application to a tenant and switch it back. A Laravel Rust server handles many requests at once on the same threads, so a switch would be visible to all of them. Here a tenant is a scope around a piece of work, and the scope ends when the work does.

**There are no bootstrappers.** Bootstrappers exist to change shared state when tenancy starts and change it back when it ends. Without the switch, there's nothing to bootstrap. The database connection follows the scope, and log lines carry the tenant because Laravel's context does.

**Tenants have no `data` column.** Your tenant model is an ordinary model, with ordinary typed columns.

**Creating a tenant doesn't create its database.** There's no event pipeline behind your model. You call `create_database` when you want it to happen.

**Early identification isn't a setting.** It exists in PHP because a controller's constructor can run before route middleware. Handlers here are functions, so that problem doesn't arise. The one ordering that matters, identifying the tenant before the session starts, is handled by where the provider installs the middleware.

**Queued jobs opt in.** `QueueTenancyBootstrapper` makes every job tenant-aware. Laravel Rust has no hook for a package to do that, so each job that needs it declares the [`TenantAware`](/guide/queues) middleware.

## Not here yet

These parts of Tenancy for Laravel have no counterpart. [Feature parity with v4](/guide/feature-parity) lists every v4 feature, done or not.

- **Single-database tenancy on MySQL and SQLite.** It needs model scopes that apply to every query, which Laravel Rust doesn't have. On PostgreSQL, [shared tables](/guide/isolation-modes#shared-tables) do the same job in the database.
- **`tenants:rollback`.** Laravel Rust's migrations only go forward, so there's nothing to roll back to.
- **`tenants:run`.** Laravel Rust starts every command in a context of its own, on the central database, so a command run from another command can't be made to run as a tenant. [Write a command](/guide/commands#writing-a-command-of-your-own) that uses `tenant.run(..)` instead.
- **Resource syncing**, which copies a model such as a user between your central database and tenants' databases.
- **Commands that create and clear pending tenants.** Only your application knows your tenant model's columns, so [creating them](/guide/tenants#pending-tenants) is yours to write.

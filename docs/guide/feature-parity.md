---
pageClass: package-comparison
---

<div id="versus-stancl-tenancy"></div>

# Versus the competition

Compare three Laravel Rust packages. We checked the code, tests and guides for [jonobuilds 0.7.0-beta.2](https://github.com/jonobuilds/laravel-rust-tenancy/tree/v0.7.0-beta.2) and [Tenantry 0.17.0](https://github.com/redhaven-oss/tenantry/tree/v0.17.0) on 31 December 2026. See [platform support](/guide/platforms) for hosting requirements.

✅ Supported · 🟡 Partial · ❌ Missing · ➖ Not applicable

**Tenant isolation comes first.** ⚠️ marks a risk to watch for when using or adding a feature.

This comparison covers Tenancy `0.30` for Laravel Rust `0.7`.

## Framework and tenant management

| Feature | This package | [jonobuilds](https://github.com/jonobuilds/laravel-rust-tenancy) | [Tenantry](https://github.com/redhaven-oss/tenantry) |
| --- | :---: | :---: | :---: |
| Laravel Rust 0.7 | ✅<br>0.7.x | ✅<br>[Pinned to 0.7.0](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/Cargo.toml#L56-L60), including workflows. | ✅<br>[0.7.x](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/Cargo.toml#L69) |
| Per-query tenant check | ✅<br>[Requires the owner’s scope](/guide/isolation#what-s-guaranteed) on every query. | ✅ | 🟡<br>[Checks the connection](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/src/tenant.rs#L367-L375) when a tenant is set. |
| Database ownership record | ✅<br>[Owner ID](/guide/tenants#whose-database-it-is) on each database or schema. [Adopt older databases](/guide/commands#tenants-adopt). | 🟡<br>[Built-in model](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/docs/database/database-identity.md#turning-it-on). Custom models opt in. | ❌ |
| Strict unscoped-query mode | ✅<br>[Strict mode](/guide/central#strict-mode) requires tenant or explicit central scope. | 🟡<br>Blocks tenant tables on central. | 🟡<br>Guards registered tenant tables. |
| Pool budget across tenants | ✅<br>[Per-process target](/guide/isolation-modes#connections) with idle eviction. Nested work can exceed the [limit](/guide/isolation-modes#a-limit-that-holds-under-load). | 🟡<br>Caps idle cached connections. | ❌<br>Limits each pool separately. |
| Reserved tenant keys | ✅<br>Built-in list, [custom keys](/guide/identification#reserved-keys) and [validation](/guide/tenants#validating-keys-at-sign-up). | ✅ | ❌ |
| Durable workflows | 🟡<br>Central runs. [Wrap each step](/guide/queues#workflows). | 🟡<br>Central runs. Use `workflows::as_tenant`. | 🟡<br>[Central storage](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/src/lib.rs#L464-L487) with tenant databases. Scope each step. |
| AI streaming | 🟡<br>[Native streams](/guide/search#streaming-replies) and tools. ⚠️ Keep tenant work out of `on_abort`. | ✅<br>[`ai::stream`](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/docs/features/ai.md#L34-L59) wraps tools and callbacks. | ❌ |
| `make:tenant-migration` | ✅<br>Writes to the tenant migrations directory. | ❌ | ✅<br>[Generator](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/tests/commands.rs#L384-L418) uses the registered folder. |
| `tenants:sync` | ✅<br>Repairs [synced resources](/guide/syncing#bulk-writes-and-repairing-drift). | ✅ | ❌ |
| `tenants:drop` | ✅<br>Databases and schemas. | ✅<br>One database at a time. | ❌ |
| Selection in custom commands | ✅<br>[Selection options](/guide/commands#writing-a-command-of-your-own) and [open tenants only](/guide/commands#scheduled-work-for-open-tenants). | 🟡<br>[Repeatable selection](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/docs/reference/console-commands.md#L38) on run, backup and sync. | ❌<br>[Built-in commands only](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/src/commands.rs#L206-L221). |
| `tenants:check` | ✅<br>[Diagnostics](/guide/commands#tenants-check) with a migration gate. | ✅<br>[`tenants:doctor`](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/docs/reference/console-commands.md) | ❌ |
| Per-tenant usage report | ✅<br>[Resource checks](/guide/commands#resource-usage) with optional, bounded disk counts. | ✅<br>[Usage command](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/src/commands.rs#L270-L307) with optional disk counts. | ❌ |
| Tenant settings | ✅<br>[Settings](/guide/tenants#settings) belong to the primary key. | ✅ | ✅<br>Stored in JSON `data`. |
| Closing tenants | ✅<br>[Schedule](/guide/tenants#closing-tenants), [resume](/guide/tenants#when-a-teardown-stops-partway) or [tear down now](/guide/tenants#tearing-a-tenant-down-now). | 🟡<br>Experimental. Tracks by key. | ❌ |
| Shared row cleanup | 🟡<br>⚠️ Drain writes and verify ownership before [explicit cleanup](/guide/isolation-modes#shared-tables). | ❌<br>Supply a [deletion handler](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/docs/features/scheduled-deletion.md#L51). | ✅<br>[Registered tables](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/README.md#L183-L197). Use foreign keys for concurrent writes. |
| Staged migrations | ✅<br>[Stop by stage](/guide/commands#rolling-a-migration-out-in-stages). Save and resume on [one Unix host](/guide/platforms#saved-migration-rollouts). | ✅<br>[Rollout controls](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/docs/reference/console-commands.md#L74-L77) | ❌ |
| Signed URLs for one tenant | ✅<br>[Signs the primary key](/guide/files-and-urls#signed-urls-for-one-tenant) into each URL. | ✅ | ❌ |
| Backups and restore | ❌<br>⚠️ In-place restore risks assigning data to the wrong owner. | 🟡<br>Backups with experimental restore. | ❌ |

## Tenant model and lifecycle

| Feature | This package | [jonobuilds](https://github.com/jonobuilds/laravel-rust-tenancy) | [Tenantry](https://github.com/redhaven-oss/tenantry) |
| --- | :---: | :---: | :---: |
| Tenant model | ✅<br>Any model with [`impl Tenantable`](/guide/tenants). | ✅ | ✅ |
| Virtual attributes in JSON | ➖<br>Typed columns. | ➖ | 🟡<br>Direct JSON access. |
| Current tenant | ✅<br>`Tenant::current()` or a [request extractor](/guide/tenants#the-current-tenant). | ✅ | ✅ |
| Key generation | ➖<br>The model supplies its route key. | ➖ | ✅<br>UUID by default. |
| Run code as a tenant | ✅<br>[`tenant.run(..)`](/guide/running-as-a-tenant) or `try_run`. | ✅ | ✅ |
| Run code as central | ✅<br>`tenancy::central` | ✅ | ✅ |
| Separate central connection | ✅<br>Default connection with [strict mode](/guide/central#strict-mode). | ✅ | ✅ |
| Entering and leaving tenant scope | ✅<br>[One scope per task](/guide/running-as-a-tenant). ⚠️ [Global switches](/guide/design) can mix concurrent requests. | ✅ | ✅ |
| Events and job chains | ✅<br>[Lifecycle events](/guide/tenants#events), [job chains](/guide/queues#chains-and-batches) and [operator hooks](/guide/observability). | ✅ | 🟡<br>Lifecycle events. |
| Eager loading on lookup | ✅<br>[Provider relations](/guide/tenants#loading-relations-with-the-tenant) via `find_with`. | ✅ | ❌ |
| Pending tenants | ✅<br>[Pending pool](/guide/tenants#pending-tenants). No age filter. | 🟡<br>Excludes MySQL. | ❌ |
| Maintenance mode | ✅<br>[Returns 503](/guide/tenants#maintenance-mode) with optional [`Retry-After`](/guide/tenants#saying-when-to-retry). | ✅ | ✅ |
| Maintenance commands | ✅<br>[Down and up](/guide/tenants#maintenance-mode) from the CLI. | ✅ | ✅ |

## Database isolation

| Feature | This package | [jonobuilds](https://github.com/jonobuilds/laravel-rust-tenancy) | [Tenantry](https://github.com/redhaven-oss/tenantry) |
| --- | :---: | :---: | :---: |
| Database per tenant | ✅<br>Default on PostgreSQL, MySQL and SQLite. | ✅ | ✅ |
| PostgreSQL schema per tenant | ✅<br>[Schema mode](/guide/isolation-modes#a-schema-for-each-tenant) | ❌ | ❌ |
| Mixed PostgreSQL schemas and databases | ✅<br>[Choose per tenant](/guide/isolation-modes#mixing-schemas-and-databases) and migrate together. | ❌<br>[Databases or shared tables](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/docs/database/choosing-a-mode.md#L9-L25). | ❌<br>[Databases or shared tables](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/README.md#L5-L10). |
| PostgreSQL login suffix | ✅<br>[Route logins](/guide/isolation-modes#postgresql-connection-usernames) without renaming roles on [PlanetScale](/guide/planetscale). | ❌<br>[Role name](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/src/postgres_roles.rs#L1056-L1062) is the username. | ❌<br>[Changes the database](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/src/database.rs#L282-L305) in the URL. |
| PostgreSQL role per tenant schema | ✅<br>[Sign in as the schema role](/guide/isolation-modes#a-user-for-each-tenant). | ❌ | ❌ |
| PostgreSQL row-level security | ✅<br>[Shared rows mode](/guide/isolation-modes#shared-tables) | ❌ | ❌ |
| Shared tables on MySQL or SQLite | ❌<br>⚠️ A missed filter can expose other tenants. Use separate databases. | 🟡<br>Experimental opt-in filters and write guards. | ✅<br>Registered tables. See [limits for bound values](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/README.md#limits). |
| MySQL user per tenant database | ✅<br>[Generated users](/guide/isolation-modes#what-a-database-doesn-t-stop-on-mysql) use `APP_KEY`. | ✅ | 🟡<br>Supply credentials for a user you create. |
| PostgreSQL role per tenant database | ✅<br>[PostgreSQL 15+](/guide/isolation-modes#a-role-for-each-tenant-on-postgresql). Check `CONNECT` grants. | ✅<br>[PostgreSQL 16+](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/docs/database/choosing-a-mode.md#L29) for generated roles. | 🟡<br>Supply credentials for a role you create. |
| Microsoft SQL Server | ➖<br>No Laravel Rust driver. | ➖ | ➖ |
| Dedicated database server | ✅<br>[Per-tenant server](/guide/tenants#a-database-server-of-the-tenant-s-own) | ✅ | ✅<br>[Per-tenant connection](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/src/lib.rs#L311-L339) |
| Custom database names | ✅<br>[Model column](/guide/tenants#the-tenant-s-database) | 🟡<br>Prefix and key. | ✅<br>[Custom database URL](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/src/database.rs#L195-L206) |
| Create and drop tenant databases | ✅<br>Create or drop through the tenant model. | ✅ | ✅ |
| Connection ownership checks | ✅<br>[Check ownership](/guide/isolation) on connect and recheck warm pools. | ✅ | 🟡<br>Checks tenant existence. [Custom connections can use central](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/tests/database.rs#L342-L381). |
| Block SQLite `ATTACH` | ✅<br>[Also blocks](/guide/isolation#what-s-guaranteed) `DETACH` and `VACUUM INTO`. | ✅ | ✅<br>[Blocks on tenant connections](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/crates/guard/src/lib.rs#L827-L842). |
| Drop tenant databases on a fresh migration | ❌<br>Run [`tenants:drop`](/guide/commands#tenants-drop) first. No pre-drop event. | ❌ | ❌ |

## Identification and routes

| Feature | This package | [jonobuilds](https://github.com/jonobuilds/laravel-rust-tenancy) | [Tenantry](https://github.com/redhaven-oss/tenantry) |
| --- | :---: | :---: | :---: |
| By subdomain | ✅<br>Configurable roots and [editable slugs](/guide/identification#editable-public-slugs). | ✅ | ✅ |
| By custom domain | ✅<br>[Domain lookup](/guide/identification#a-domain-of-the-tenant-s-own) | ✅ | ✅ |
| Single-domain tenants | ✅ | ✅ | ✅ |
| By URL path | ✅<br>[Path middleware](/guide/identification#a-path-that-names-the-tenant) | ✅ | ✅ |
| By request header | ✅<br>[API routes only](/guide/identification#a-header-that-names-the-tenant). | ✅ | ✅ |
| By cookie or query string | ➖<br>⚠️ A shared cookie or link can select the wrong tenant. Use an [API header](/guide/identification#a-header-that-names-the-tenant) and authorize access. | 🟡<br>Query strings only. | ✅<br>Both identifiers. |
| By `Origin` header | ✅<br>[API routes only](/guide/identification#the-page-that-made-the-request). | ✅ | ✅ |
| Cached tenant lookups | ✅<br>[Opt-in lookup cache](/guide/identification#remembering-the-tenant) | ❌ | ❌ |
| Early identification | ➖<br>Middleware runs first. | ➖ | ➖ |
| Central, tenant, universal routes | ✅<br>[Route guards](/guide/identification#tenant-routes-and-central-routes) | ✅ | ✅ |
| Session scoping | ✅<br>Domains and [stateful APIs](/guide/identification#sessions). Add [path scoping](/guide/identification#sessions-with-path-identification). | ✅<br>[Checks session binding](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/docs/features/authentication.md#L43-L49) at boot for stateful APIs. | ✅ |
| Route cloning | ➖<br>Reuse handlers or [universal routes](/guide/identification#tenant-routes-and-central-routes). | ➖ | ➖ |
| Cross-domain redirect | ✅<br>⚠️ Verify domain ownership before an [explicit redirect](/guide/files-and-urls#urls). | ✅ | ✅ |

## Application services

| Feature | This package | [jonobuilds](https://github.com/jonobuilds/laravel-rust-tenancy) | [Tenantry](https://github.com/redhaven-oss/tenantry) |
| --- | :---: | :---: | :---: |
| Database | ✅<br>Follows the async scope. | ✅ | ✅ |
| Sessions in tenant database | ✅<br>Use the database session driver. | ❌ | ✅ |
| Cache | ✅<br>[Scoped stores](/guide/cache#tenant-stores) and [wrappers](/guide/cache#your-own-store). Check [queue lock limits](/guide/cache#queued-jobs). | ✅ | 🟡<br>Manual [keys](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/src/tenant.rs#L503-L523) include a generation. |
| Filesystem | 🟡<br>[Scoped disks](/guide/files-and-urls#scoped-disks) with [uploads and bounded reads](/guide/files-and-urls#attachments). ⚠️ Raw disks are shared. | 🟡<br>[`TenantDisk`](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/docs/features/storage.md) with bulk deletion. | 🟡<br>Path helper. |
| Assets and file URLs | 🟡<br>[Asset route](/guide/files-and-urls#serving-a-tenant-s-files) and [driver-dependent URLs](/guide/files-and-urls#scoped-disks). | 🟡<br>Disk URLs only. | ❌ |
| Queue | 🟡<br>Opt in via [`TenantAware`](/guide/queues). Optional [worker controls](/guide/queue-cache). | 🟡<br>Opt in via `TenantAware`. | 🟡<br>Opt in via `in_tenant`. |
| Root URL | ✅<br>[`tenant.url(..)`](/guide/files-and-urls#urls) | ✅ | ✅ |
| URL defaults | 🟡<br>[Explicit URLs](/guide/files-and-urls#urls). Framework defaults stay shared. | 🟡<br>`urls::to` | 🟡<br>`Tenant::url` |
| Tenant logging | 🟡<br>Tenant tags and [structured events](/guide/observability). No separate log files. | 🟡<br>Tenant tags. No separate log files. | ❌ |
| Tenant config | ➖<br>[Current tenant](/guide/tenants#the-current-tenant) or [settings](/guide/tenants#settings). App config is shared. | 🟡<br>Settings store. | 🟡 |
| Mail | 🟡<br>[Approved sender](/guide/tenants#mail-identity) and reply addresses. | 🟡<br>[Sender settings](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/docs/features/settings.md#L56-L76) for explicit mail. Queued delivery is outside scope. | ❌ |
| Broadcasting | 🟡<br>[Channel guards](/guide/broadcasting#authorizing-a-tenant-s-channel). Shared Reverb credentials. | 🟡<br>Prefixed channels. Shared credentials. | 🟡 |
| Redis | 🟡<br>[Scoped cache](/guide/cache#tenant-redis). [Prefix direct calls](/guide/cache#redis). | 🟡<br>Scopes cached values only. | 🟡<br>Manual `key()` prefix. |
| Search | 🟡<br>[Database search](/guide/search). Disable [queued semantic indexing](/guide/search#semantic-search). ⚠️ External indexes are shared. | ❌ | ❌ |

## Migrations and commands

| Feature | This package | [jonobuilds](https://github.com/jonobuilds/laravel-rust-tenancy) | [Tenantry](https://github.com/redhaven-oss/tenantry) |
| --- | :---: | :---: | :---: |
| Tenant migrations | ✅<br>Optional coordination on one host. | ✅ | ✅ |
| `tenants:list` | ✅<br>[Filters, status and JSON](/guide/commands#tenants-list). | ✅<br>[JSON output](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/src/commands.rs#L168-L235). | ✅<br>[Includes domains](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/src/commands.rs#L137-L160). |
| `tenants:migrate` | ✅ | ✅ | ✅ |
| Parallel migrations | ✅<br>`--concurrency` | 🟡<br>Batches via `--rolling`. | ❌ |
| `--skip-failing` | ➖<br>Continues within a [stage](/guide/commands#rolling-a-migration-out-in-stages) only. | ➖ | ➖<br>[Continues by default](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/tests/commands.rs#L141-L157). |
| Skip selected tenants | ✅<br>Repeat `--skip-tenant`. | ❌ | ❌ |
| `tenants:migrate-fresh` | ✅ | ✅ | ❌ |
| `tenants:seed` | ✅ | ✅ | ✅ |
| `tenants:rollback` | ➖<br>Forward-only migrations. | ➖ | ➖ |
| `tenants:run` | 🟡<br>[Registered commands](/guide/commands#tenants-run), stop on failure and [events](/guide/observability#following-a-batch). | 🟡<br>Includes [token pruning](https://github.com/jonobuilds/laravel-rust-tenancy/blob/v0.7.0-beta.2/docs/features/authentication.md#L88-L94) for dedicated databases. | ❌ |
| Interactive console | ➖<br>No Laravel Rust Tinker. | ➖ | ➖ |
| Tenant schema dumps | ✅<br>[Dump a dedicated database](/guide/migrations#schema-dumps). | ❌ | ❌ |

## Features and integrations

| Feature | This package | [jonobuilds](https://github.com/jonobuilds/laravel-rust-tenancy) | [Tenantry](https://github.com/redhaven-oss/tenantry) |
| --- | :---: | :---: | :---: |
| User impersonation | ✅<br>[Central sign-in](/guide/impersonation#signing-in), [actor tracking](/guide/impersonation#who-s-impersonating) and [explicit finish](/guide/impersonation#ending-a-visit). | ✅ | ✅ |
| Testing helpers | ✅<br>[Tenant requests and sessions](/guide/testing). Share test databases with a worker. | ✅ | 🟡<br>[Separate test databases](https://github.com/redhaven-oss/tenantry/blob/v0.17.0/src/database.rs#L207-L213). Use ordinary requests. |
| Resource syncing | 🟡<br>[One-way](/guide/syncing) from central. No shared rows or soft deletes. | 🟡<br>Experimental one-way sync. | ❌ |
| Vite asset links | 🟡<br>[Asset controller](/guide/files-and-urls#serving-a-tenant-s-files). No Vite helper. | 🟡<br>Disk URLs only. | ❌ |
| Inertia | ✅<br>Renders inside the request scope. | ✅ | ✅ |
| Telescope tags | ➖<br>No Laravel Rust Telescope. | ➖ | ➖ |

## Coming from stancl/tenancy (PHP)

[stancl/tenancy v4](https://github.com/archtechx/tenancy/tree/004886dfb32d388e2d56d30c9bcb52e74c568ed2) runs on Laravel PHP. See [the migration guide](/guide/coming-from-stancl) for API equivalents and differences.

- **Tenant context** — Use [scoped work](/guide/tenants#the-current-tenant) in Rust. PHP’s initialize and end calls assume a different request lifecycle.
- **Queues and commands** — PHP scopes jobs automatically. Rust jobs opt in with [`TenantAware`](/guide/queues). For PHP’s [`HasTenantOptions`](https://github.com/archtechx/tenancy/blob/004886dfb32d388e2d56d30c9bcb52e74c568ed2/src/Concerns/HasTenantOptions.php#L12-L32), use [command selection](/guide/commands#writing-a-command-of-your-own).
- **PostgreSQL** — The PHP package [selects one manager per driver](https://github.com/archtechx/tenancy/blob/004886dfb32d388e2d56d30c9bcb52e74c568ed2/src/Database/DatabaseConfig.php#L392-L423) and its [PostgreSQL manager](https://github.com/archtechx/tenancy/blob/004886dfb32d388e2d56d30c9bcb52e74c568ed2/src/Database/Concerns/ManagesPostgresUsers.php#L28-L37) uses the configured username for the role. This package also supports mixed schemas and databases, and separate login routing.

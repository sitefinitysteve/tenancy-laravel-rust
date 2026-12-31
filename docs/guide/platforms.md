# Platform support

Choose a database and an isolation mode before you choose a hosting plan. Some providers reserve database creation, role management or session termination for their control panel. Check the whole tenant lifecycle on a disposable deployment before taking signups.

## Database support

| Feature | PostgreSQL database | PostgreSQL schema | PostgreSQL shared tables | MySQL | SQLite |
| --- | --- | --- | --- | --- | --- |
| Where a tenant's data lives | One database | One schema | Rows protected by RLS | One database | One file |
| Tenant migrations | Yes | Yes | Use central migrations | Yes | Yes |
| Generated tenant logins | PostgreSQL 15+ | With schema roles | No | With account grants | No |
| [Schema dumps](/guide/migrations#schema-dumps) | Yes | No | No | Yes | Yes |
| [Resumable provisioning](/guide/provisioning) | Yes | Yes | No | Yes | Yes |
| [Closing and resumable teardown](/guide/tenants#closing-tenants) | Yes | Yes | No | Yes | Yes |
| [One-way resource syncing](/guide/syncing) | Yes | Yes | No | Yes | Yes |

The [CI suite](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/.github/workflows/ci.yml) covers PostgreSQL 18, MySQL 8.4 and SQLite. The MySQL driver also handles MariaDB, which has no separate CI job. Laravel Rust 0.7 has no SQL Server driver.

- **PostgreSQL** can [mix schemas and databases](/guide/isolation-modes#mixing-schemas-and-databases) in one app. Each tenant follows its own column above. Changing the isolation setting does not move existing data.
- **Shared tables** need an ordinary PostgreSQL role without `BYPASSRLS`. Apply [`belongs_to_tenant`](/guide/isolation-modes#shared-tables) to every tenant table. Tables without a policy remain accessible. Before deleting a tenant, stop new work and drain existing work across all processes. Call `tenant.drop_database()` to delete the tenant's rows before deleting its central record. [Never reuse its key](/guide/isolation-modes#never-give-a-tenant-s-key-to-another-tenant).
- **MySQL and SQLite** support only database isolation. A query filter alone cannot enforce isolation on every read and write. On MySQL, use [a user per database](/guide/isolation-modes#what-a-database-doesn-t-stop-on-mysql) to restrict qualified queries to a tenant's own database.
- **SQLite** needs persistent storage accessible to every process using those files. Separate local disks on different replicas cannot serve the same tenant database.

Schema dumps contain no application data and require the database CLI tools wherever you load them. Keep the migrations if the tools are unavailable. You can use [pending tenants](/guide/tenants#pending-tenants) or a provisioning recipe in one app. Enabling both stops the app at boot.

## Saved migration rollouts

Named [rollouts](/guide/commands#rolling-a-migration-out-in-stages) require a single Unix host with persistent, private storage, exclusive file locks and atomic replacement. Use database or PostgreSQL schema isolation. Shared rows use central migrations. Windows, ephemeral release directories and separate filesystems on multiple hosts cannot coordinate a saved rollout. Run ordinary migrations once from a deployment step in those environments.

## Laravel Cloud

Enable [strict mode](/guide/central#strict-mode) so an unscoped query fails instead of using the default connection. Follow the [Laravel Rust deploy guide](https://laravel.com/cloud/docs/deploy-guides/laravel-rust) for the build, driver features and injected `DATABASE_URL`. CI tests the database engines directly. Verify the permissions on your Cloud plan separately.

### Check the database account

**[Serverless Postgres](https://laravel.com/cloud/docs/resources/databases/postgres)** offers a direct endpoint and a separate `-pooler` endpoint. Use the direct endpoint for requests, workers and deploy commands. Transaction pooling cannot preserve the [session state](/guide/isolation-modes#loops-over-every-tenant) used by schemas, RLS and administrative locks. Cloud documents a limit of 500 databases per cluster. Count the central database and other databases on the cluster when planning dedicated databases.

For [schema logins](/guide/isolation-modes#a-user-for-each-tenant), enable both `TENANCY_SCHEMA_ROLES` and `TENANCY_SCHEMA_USERS`. Run the [two-tenant deployment check](/guide/isolation-modes#check-a-managed-postgresql-deployment), including teardown. For [database logins](/guide/isolation-modes#a-role-for-each-tenant-on-postgresql), the provisioning role needs `CREATEDB` and `CREATEROLE`. Check that tenant roles cannot connect to central.

**[Laravel MySQL](https://laravel.com/cloud/docs/resources/databases/laravel-mysql)** lets you create users in the dashboard. To use `TENANCY_DATABASE_USERS`, the application itself needs `CREATE USER`, `GRANT OPTION` and permission to read the `mysql` grant tables during teardown. Check database creation and removal too. If the provider withholds a required permission, that configuration is unsupported. Keep the isolation requirements and choose a deployment that meets them.

### Budget for every process

Every web process, worker and scheduler has its own pools. For example, with two web processes and three workers, a central pool of 10 and the package defaults, budget for `5 × (10 + 20 × 3) = 350` connections before deployment overlap and administrative work. Pools open on demand. This estimate can be exceeded during bursts or nested tenant work.

Set a positive [`TENANCY_OPEN_TENANT_WAIT`](/guide/isolation-modes#a-limit-that-holds-under-load) to make ordinary work wait for a pool. Compare database sessions, request latency, queue age and `503` responses under load. `tenancy::pool_counts()` counts pools in one process. Use the database's metrics for actual connections.

### Check cache, queues and files

1. Review the effective cache store after attaching resources. Cloud can select `redis` or `database`. Redis is shared in every mode. The stock database cache is shared in rows mode too. For automatic scoping, use [`tenant-redis`](/guide/cache#tenant-redis) with the crate's `redis` feature, or [`tenant-database`](/guide/cache#tenant-database) with central cache tables. Set a distinct `CACHE_PREFIX` per application and environment.
2. Check [worker controls](/guide/queue-cache) before changing the default cache on Laravel Rust 0.7.0. Keep [queue overflow](/guide/cache#sqs-and-laravel-cloud-overflow) on a separate shared store. A worker reads the payload before it knows its tenant. Use [`TenantAware.required()`](/guide/queues) on tenant-only jobs.
3. [Managed queue workers](https://laravel.com/cloud/docs/queues#filesystem) have temporary, separate filesystems. Put persistent files on shared object storage and use [tenant paths](/guide/files-and-urls#files) for reads and writes. [Local migration locks](/guide/migrations#coordinating-processes-on-one-machine) cannot coordinate separate hosts. Run migrations from one deployment at a time.

### Verify a deploy

After central migrations, run `tenants:migrate --force` and `tenants:check --require-migrated` with your application binary for database or schema tenants. For shared tables, use the central migrations and `tenants:check` without `--require-migrated`.

In a disposable environment, give two tenants and central different values under the same record ID, cache key and file name. Read them through requests and queued jobs in alternating order, then concurrently. Repeat after restarting a worker. Check the actual values, including the central one. A connection error alone proves nothing about which rows a successful query would return.

For other managed PostgreSQL deployments, see [Neon](/guide/neon), [PlanetScale](/guide/planetscale) and [Supabase](/guide/supabase).

## Resource measurements

[Resource reports](/guide/commands#resource-usage) are optional. Restricted database roles can make a measurement unavailable. Shared PostgreSQL rows have no per-tenant database size or session count. SQLite has no database server sessions. MySQL metadata describes the tables the current login can see. Use your provider's monitoring for server-wide figures.

[Disk usage](/guide/commands#resource-usage) on a local disk covers only paths visible to this machine. Verify listing and metadata permissions on the deployed bucket. A partial count is unsuitable for quotas.

[Scoped disks](/guide/files-and-urls#scoped-disks) use Laravel's configured driver. Local paths only work across workers that share a filesystem. A disk without a public base URL can't issue a public link. Signed links require driver support and signing configuration. Test the actual disk before deploying. This package doesn't provision buckets or make them private.

[Public slugs](/guide/identification#editable-public-slugs) need wildcard routing and TLS at the extra subdomain level. If your host doesn't support that, keep the existing identification methods. [Mail identities](/guide/tenants#mail-identity) require approved senders and a configured Laravel transport. No application credentials are provisioned by the package.

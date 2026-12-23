---
name: auditing-tenancy
description: Audit or check a Laravel Rust application's tenancy-laravel-rust setup against its isolation guarantees. Review configuration, code and tests read-only and report fixes by severity.
---

# Audit tenancy

Change nothing in the app or its services. Report in chat. No edits, formatting, dependency updates, migrations, adoption, repairs or live requests. Never print secrets. Run checks only in a disposable copy with isolated local fixtures and services. Tests can create and drop databases. If isolation is uncertain, continue the static review and mark those checks unverified.

## Establish what runs

Read the app's instructions, tenancy notes, manifests, lockfile, `.env.example`, config overrides, deployment templates and tests. Find the app's resolved crates.

```sh
cargo metadata --locked --offline --format-version 1 | jq -r '.packages[] | select(.name=="tenancy-laravel-rust" or .name=="laravel-rust") | [.name,.version,(.manifest_path | rtrimstr("Cargo.toml"))] | @tsv'
```

If offline metadata is unavailable, use the lockfile and cached source. Read the resolved tenancy crate's `docs/guide/isolation.md`, `proof.md` and each relevant guide below. For releases without bundled docs use `https://github.com/sitefinitysteve/tenancy-laravel-rust/tree/v<VERSION>/docs/guide` at the exact installed tag. Check APIs against installed sources and Laravel's `docs`. Distinguish older versions from missing configuration. Never assume the example environment is deployed.

Track **every guarantee** and **every “What's yours to do” item** from that version. Mark each supported by evidence, inapplicable with reason, a finding, or unverified. Separate package behavior from its prerequisites in this app. Record the backend, isolation mode, central connection, tenant model, table ownership, user model, stores and identification methods.

## Trace the app's use of tenancy

Use these searches as starting points. Follow imports, aliases, wrappers, macros and call sites. A match alone proves nothing. Check configuration and deployment files separately without exposing values. Search for `TENANCY_STRICT`, `TENANCY_HEADER`, `TENANCY_ORIGIN`, `DB_CONNECTION`, `migrate` and `db:seed`. For each path, identify who authorized the work, which tenant owns it, when the connection or name was chosen and where the result goes.

### Models and migrations

```sh
rg -n 'TenancyServiceProvider|Tenantable|route_key|connection\s*=|Database::column|isolation_column|database_server|migrations!|belongs_to_tenant|rows::|search_path' -g '*.rs' .
```

Read `installation.md`, `tenants.md`, `migrations.md` and `isolation-modes.md`.

- Verify provider registration, central model pins to `DB_CONNECTION` and unpinned tenant models. Check exact valid, nonreserved keys, unique key and a unique index on any stored database name, stable nonreused primary keys safe for names, ULID casing and case-sensitive storage assumptions.
- Check tenant database and schema names, prefixes, system and central exclusions, database URL overrides, remote credential separation, app-defined connections, `tenancy_identity` ownership, restore and adoption procedures. No tenants table in tenant migrations. Check schema dumps contain no app data. Review `TENANCY_CHECK_INTERVAL`, stale lookups and pool limits across processes.
- Check PostgreSQL or MySQL database users, grants and role ownership against the selected mode. For schema check search paths, `TENANCY_SCHEMA_ROLES` and `TENANCY_SCHEMA_USERS`. A search path alone doesn't restrict privileges. Require direct connections or session-mode pooling for `schema`, `rows` and PostgreSQL database/role administration (never transaction-mode pooling, which can drop advisory locks and `SET ROLE`).
- For mixed PostgreSQL apps, check that the central migration uses `add_isolation_column`, the model names that column and all workers use the same model. Check `tenants:check --require-migrated` on test data with both a schema and a database. Confirm names are unique across both kinds and that only dedicated databases select their own server.
- For rows verify ordinary roles without `BYPASSRLS`, central migrations only, `belongs_to_tenant` on every tenant table, scoped `rows::unique` and `rows::foreign`, safe views and no tenant truncation or arbitrary SQL. Check unprotected central tables separately. For SQLite verify the app uses package connections to tenant files.

### Requests, scopes and sessions

```sh
rg -n 'RequireCentral|RequireTenant|Current<|IdentifyTenant|ScopeSessions|find_by_domain|header\(|Origin|prepend\(|memo\(|once\(|signed_route|ValidateSignature|_tenant\b' -g '*.rs' .
rg -n 'tokio::spawn|task::spawn|\.scope\(|\.try_run\(|\.run\(|db::transaction|using_connection|\.connect\(|central\(|on_finish|stream|schedule\(|#\[command' -g '*.rs' .
```

Read `identification.md`, `central.md`, `running-as-a-tenant.md` and `files-and-urls.md`.

- Check trusted and central hosts, verified unique custom domains, reserved keys, unknown-host rejection, tenant and central route guards. Header and Origin selection belongs only on `api`, never `web`. Verify caller membership for every protected tenant route, including routes calling `auth.validate`. Confirm locale (`lang::set_locale`) is never used to identify a tenant. Check response caches respect tenant identity and `Vary`.
- For path identification check `IdentifyTenantByPath` before auth, immediately followed by `ScopeSessions` for tenant users. Check early user loads, central `RequireCentral`, session tables and cookie reuse. Check prepended middleware for shared memos and inherited dispatch context.
- Require `tenancy::url::signed_route` or `temporary_signed_route` for tenant links instead of `laravel::url::signed_route`, plus `ValidateSignature`. Reserve `_tenant` and exclude it from `APP_SIGNED_URL_IGNORE`. On a central domain the target route must run `IdentifyTenantByPath` outside the `api` group, or be in the `api` group with `TENANCY_HEADER` or `TENANCY_ORIGIN` set; a `{tenant}` parameter alone doesn't identify a tenant. Before 0.19 also check that no such link reaches a route in neither group, whose handler ran before the 403. A final 403 alone doesn't show the handler did nothing.
- Check `TENANCY_STRICT=true` in runtime and tests, `APP_DEBUG=false` in production, named `--database` for central migrations and seeds, and `tenancy::central` for central command and schedule work. Named connections can still reach central. Review `tenants:run` commands and isolated locks.
- Verify `laravel::task::spawn` for inherited work. Check that `db::transaction`, queries and names are built inside `run(async { ... })`. On Laravel Rust 0.5+, check non-idempotent writes outside transactions for duplicate-write safety under automatic lost-connection retries (and flag any leftover `retry_on_lost_connection` calls). Trace stored futures, escaped handles, fresh app scopes, nested and concurrent work, streaming, cancellation and finish callbacks. Check package event listeners start centrally and enter the event's tenant explicitly.

### Jobs and workflows

```sh
rg -n 'Queueable|#\[job|TenantAware|dispatch\(|failed\(|as_tenant|notification::channel|catch\(|finally\(|then\(|unique_id|debounce_id|add_hidden' -g '*.rs' .
rg -n 'workflow::|Workflow::start|\.start\(|PendingStart|\.step\(|wait_for|inbox_for|claim\(|resume\(|unique\(|attribute\(|waiting_for|cancel\(' -g '*.rs' .
```

Read `queues.md`. Verify jobs, failed jobs, batches and workflow tables stay central, including explicit store overrides.

- Inspect each job struct and middleware. All app jobs including central ones need `TenantAware`. Dispatch in the intended scope. Pass IDs to jobs and workflows and reload after entering the tenant. Check retries and both tenant key and primary key. Never handcraft hidden context. Check `tenancy::queue::as_tenant` in tenant failure hooks, batch and chain callbacks, custom notification channels and querying workflow steps.
- Trace `laravel::workflow::start`, `Workflow::start` and method calls. Check for `tenancy::workflow::start`, `find` and `waiting_for`, each built and awaited by the same tenant. Check reserved owner attributes, including `tenancy.owner` in 0.19. Require `tenancy::workflow::token` for waits, inboxes, resumes and token lookups. Check claims and unique keys for the same helper on older releases. In 0.19 the package start scopes these automatically. Require a successful scoped `find` before cancellation by ID.

### Shared state and lifecycle

```sh
rg -n 'cache::|redis::|storage::|disk\(|from_storage|broadcast|Channel|throttle\(|Throttle|rate_limit|ip_network|auth\.validate|Passwords|feature::|searchable|search::|ai::|for_user|prune_conversations|with_api_key|retry_on_lost_connection' -g '*.rs' .
rg -n 'claim_pending|drop_database|create_database|close_in|reopen|deprovision|impersonat|settings\(|Synced|attach\(|detach\(|resync|quietly|tenants:|provision|Provision|DatabaseCreated|DatabaseDropped|TenantReady|TenantDeprovisioned|ImpersonationSignedIn|listener\(|queue::chain|wait_for_maintenance|lifecycle::tables' -g '*.rs' .
rg -n 'CACHE_STORE|CACHE_PREFIX|AI_EMBEDDINGS_CACHE_STORE|tenant-memory|tenant-database|tenant-redis|TenantStore|memo\(|cache::flush|unique|debounce_for|SQS_OVERFLOW' .
```

Read `cache.md`, `broadcasting.md`, `search.md`, `impersonation.md`, `syncing.md`, `provisioning.md` and `commands.md`.

- From 0.23 read `docs/guide/queue-cache.md` before changing strict workers. The default-cache limits below describe stock Laravel. Only opt in when requested. Verify Laravel 0.5.0, the workspace-root Git patch and one queue crate, `app.queue().use_cache` on every process, separate payload and control databases, tenant-qualified unique and debounce IDs, and unchanged tenant cache, scheduler and overflow. Check `tenants:check` and exercise pause, continue, restart and failure on disposable services. Drain before switching or rolling back. Check for core support and the matching migration guide on every upgrade.
- Check strict workers for `cache-queue-signals` and mixed default failover stores. In 0.22 boot rejects a default mixing an unpinned database with a shared store. Earlier releases can send tenant cache values to the shared fallback after an idle poll.
- With a tenant store (0.20+) as the default or used by name, ordinary keys need no prefix, but check `tenancy::cache::key` on every `cache::memo()` key, a `CACHE_PREFIX` used by no other app on the same database or Redis, a Redis database of its own for `tenant-redis`, no flush from a tenant's work, and queued `unique`, `unique_for` and `debounce_for` jobs, which a tenant default breaks (`cache-tenant-queue-locks`). A `TenantStore` around a custom store needs a backend namespace of its own. On shared stores, verify `tenancy::cache::key` on shared keys, locks, unique job IDs and shared debounce IDs. Keep database cache locks central for unique jobs in database/schema. Use a shared store for debounce. Check `tenancy::http::Throttle` and tenant-keyed login attempt and clear operations on shared stores including rows (using `ip_network()` on Laravel Rust 0.5+). Verify database cache isolation for tenant users and password resets. In rows the database cache is shared, so check user IDs cannot collide or be reused across accounts sharing the reset cache. Never copy password hashes.
- Check `tenancy::redis::key` for keys and pub/sub, `tenancy::storage::path` for reads, writes, URLs, attachments and deletes, and public-only `storage::asset`. Check `tenancy::broadcast::channel` on send and client subscription, `TenantChannel` plus user authorization on private channels. Verify tenant `laravel::feature::table!()` migrations or tenant-specific shared flag scopes. Use database search and keep `SEARCH_QUEUE` off for semantic search. If Laravel's `ai` feature is enabled (0.21+ / Laravel Rust 0.5+), verify `AI_EMBEDDINGS_CACHE_STORE` points at a tenant store (`tenant-database` or `tenant-redis`), per-tenant provider keys are passed per call and never serialized into queued payloads, `laravel::ai::tables!()` lives in tenant migrations (with shorter index names on MySQL for Laravel Rust 0.5.0), `.for_user(...)` and `ai::prune_conversations` run inside the tenant's scope, and in `rows` mode both `agent_conversations` and `agent_conversation_messages` have `tenancy::rows::belongs_to_tenant` policies tested with an ordinary role and matching user IDs across two tenants.
- Check atomic conditional `claim_pending`, settings by primary key, authorized impersonation with expiring single-use tokens, tenant users and local redirects. Check explicit sync membership, allowlisted fields, one-way updates after commit, optional copy guards and `resync` or `tenants:sync` after quiet, bulk or raw writes. No sync or closing in rows.
- On MySQL or MariaDB with synced resources, check `tenant_resources` compares `resource_id` and `tenant_id` exactly (`utf8mb4_bin`), as `tenants:check` does. Before 0.19 a text-keyed tenant `abc` could receive the copies a deleted tenant `AbC` left behind.
- With `.provision_with` (0.19+), check `tenant.provision()` runs centrally in the transaction that creates the tenant, every recipe step is idempotent or uses `current_step().key()` as an idempotency key, `on_ready` is safe to run twice, follow-up jobs are dispatched from `on_ready` and not from steps, `DatabaseCreated` listeners don't do tenant work, and `retry()`, `cancel()` and `provisioning:retry` are reachable only by authorized staff. Every tenant made before provisioning was turned on must have been adopted with `provisioning:adopt`. Provisioning isn't available in rows or with pending tenants.
- For package events (0.20+), check queued listeners do tenant work only inside `event.run(..)` and central work in `tenancy::central`, never relying on `TenantAware`; one-time effects of `TenantReady` and `TenantDeprovisioned` are keyed by `event.id()`; chains started from them give every job `TenantAware` and wrap `catch` tenant work in `tenancy::queue::as_tenant`; `TenantDeprovisioned` cleanup targets `tenant_id()`, never a key lookup. With provisioning, pending tenants, closing or deprovisioning, check the `tenancy::lifecycle::tables!()` central migration and that the scheduler runs `tenants:dispatch-events`.
- Trace closing, reopening, deprovisioning, pruning and manual deletes. Check nothing changes the closing column or deletes tenant rows directly to retire a tenant, that every process runs the same release and provider options (and restarts on deploy), and `deprovision-*` findings. Verify `drop_database()` is never called from tenant work in any isolation mode (`database`, `schema` or `rows`), ownership checks, draining of jobs and streams in every process, expiry of `TENANCY_LOOKUP_CACHE` and handling of drop timeouts. Maintenance alone doesn't stop jobs. For rows require a successful central `drop_database()` before row deletion and no key reuse.

## Verify and report

In the isolated copy run `laravel tenants:check --json` where available and the app's tests (`cargo test --locked` plus project-specific checks). Review `ok`, tenant count and every finding including `strict-off`. Warnings can exit zero. Check `testing.md` coverage for two distinct tenant rows, requests, `run`, central isolation and an actual queued write. Flag missing evidence, empty fixtures and skipped backend tests.

Order findings by severity.

1. **Leak** — evidence that work can read, write or act across owners.
2. **Risk** — an unmet isolation prerequisite or conditional failure.
3. **Hygiene** — maintenance or coverage gaps without a demonstrated crossing.

Give each finding a `file:line`, evidence, affected scope, exact fix and regression test. For runtime-only evidence cite the check code and relevant config location if available. Never invent a line. Finish with versions, checks, backend, coverage and unknowns. State what you couldn't rule out even if every executed check passed.

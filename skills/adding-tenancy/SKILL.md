---
name: adding-tenancy
description: Add tenancy or multi-tenancy to a Laravel Rust application with tenancy-laravel-rust. Choose isolation with the developer, wire the app and prove two tenants stay apart.
---

# Add tenancy

Work from the app root. Use only disposable local or test services, including queues and storage. Never touch staging or production, edit `.env` or print credentials.

## Agree on the design before editing

Read the app instructions, manifests, lockfile, migrations, models, routes and `.env.example`. If tenancy is already installed, clarify what remains to add. Outside the app run `cargo info tenancy-laravel-rust` for the latest stable release or append `@<version>` for a specific one. Read its `Cargo.toml` and `docs/guide/{installation,isolation,isolation-modes,identification}.md` in Cargo's registry source. For missing guides use the matching release tag at `https://github.com/sitefinitysteve/tenancy-laravel-rust/tree/v<VERSION>/docs/guide`. Stop if the framework is incompatible (tenancy 0.19 needs Laravel Rust 0.4) or you can't verify the APIs.

Ask together, proposing answers from the app. Wait for decisions before writing anything.

1. Which backend and isolation? `database` works on SQLite, MySQL and PostgreSQL. PostgreSQL also offers `schema` and shared tables with row-level security (`rows`). Confirm direct or session pooling for the latter two. Explain role requirements and SQL limits from `isolation-modes.md`.
2. Which central hosts and tenant identifiers? Subdomain, verified custom domain, `/{tenant}` path, API header or API Origin? How does a caller prove membership?
3. Which tables stay central and which belong to tenants? Include users, billing, pivots and files. Who owns each existing row and how will you move it? Don't infer ownership from matching IDs.
4. Which tenant model, unique route key and permanent primary key type (integer, UUID, ULID or other)? Can the route key change? Is the database name stored separately?
5. Do you need synced resources (which columns and memberships), settings, impersonation, closing with a grace period, pending tenants or maintenance mode? Resolve conflicts first. `rows` excludes syncing and closing.

Write the agreed split, choices and rollout steps in a short `TENANCY.md` in the app. Keep secrets out.

## Install and provision

Add `tenancy = { package = "tenancy-laravel-rust", version = "<chosen requirement>" }` to the app's dependencies, preserving its Laravel database feature. Run `cargo build`. Find the resolved versions and crate directories.

```sh
cargo metadata --locked --format-version 1 | jq -r '.packages[] | select(.name=="tenancy-laravel-rust" or .name=="laravel-rust") | [.name,.version,(.manifest_path | rtrimstr("Cargo.toml"))] | @tsv'
```

Use the app's actual versions. Read tenancy's `docs/guide` pages named below and Laravel's `docs` as you work. Recheck the design if the resolved version differs. Verify settings in tenancy's `src/config.rs`.

1. Follow `installation.md` and `tenants.md`. Create the central migration and implement `Tenantable`. Pin `#[model(connection = "...", route_key = "...")]` to the actual central `DB_CONNECTION`. Pin other central models too. Leave tenant models on the default connection. Use `TenantKey` and uniqueness validation at sign-up, plus unique indexes on the key and any `Database::column`. Never recycle primary keys. Keep their text to 1–64 ASCII letters, digits, underscores or hyphens.
2. Register `TenancyServiceProvider::<Tenant>::new()` in `src/app.rs`. Keep tenants, queues, failed jobs, batches and workflow tables central. Check explicit and custom store connections too. Preserve applied migrations. Write forward migrations and plan a verified backfill for existing data. Never assign unowned rows to a default tenant.
3. **Database or schema** — Follow `migrations.md`. Add `database/migrations/tenant` to `build.rs`, declare `laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant");` and pass `.migrations(tenant_migrations())`. Put tenant tables there, never a copy of the tenants table. Include tenant database sessions, cache and `laravel::feature::table!()` where those stores follow the connection. Keep central equivalents as needed. Check dedicated database users or schema roles and users before provisioning. Keep central tables off tenant search paths.
4. **Rows** — Use ordinary central migrations only. Omit the tenant folder and `.migrations(..)`. On each empty tenant table use `id`, then `tenancy::rows::belongs_to_tenant`, then `tenancy::rows::unique` and `tenancy::rows::foreign` for constraints. Use an ordinary role without `BYPASSRLS` in tests and runtime. Keep tenant keys immutable and never reuse them. No tenant `TRUNCATE`, arbitrary SQL or views that bypass policies.
5. In `.env.example` set `TENANCY_STRICT=true`, `TENANCY_ISOLATION`, `TENANCY_CENTRAL_DOMAINS` and the agreed options. Enable strict mode explicitly in tests and local verification. Update CI and deployment instructions for `laravel migrate --database <central connection>` and `laravel db:seed --database <central connection>`. Run `laravel tenants:migrate` once per deploy for database/schema. Provision each new tenant with `tenant.create_database().await?` before serving it, even in rows mode. If the human wants sign-up setup to run in the background, with the tenant closed until it's done, follow `provisioning.md` instead (database or schema only, not with pending tenants). Don't turn provisioning on unasked.

## Follow every path through the app

Track every item in “What's yours to do” in `isolation.md`. Implement each or record why it doesn't apply.

- **Requests** (`identification.md`). The provider handles hosts. For custom domains implement `find_by_domain` and trust only verified, unique hosts. Guard tenant routes with `RequireTenant` or `Current<Tenant>`, and central routes with `RequireCentral`. Put `IdentifyTenantByPath` before authentication, immediately followed by `ScopeSessions` for tenant users. Avoid loading users in earlier web middleware. Limit `TENANCY_HEADER` and `TENANCY_ORIGIN` to API routes. Authorize the caller for the resolved tenant regardless of how you identified it.
- **Scopes** (`running-as-a-tenant.md`, `central.md`). Build queries, `db::transaction` and tenant names inside `tenant.run(async { ... })`. Use `laravel::task::spawn`. Never keep connections across scopes or share memo keys across identification. Wrap central work in commands, schedules and central dispatches in `tenancy::central(async { ... }).await`. Named connections still reach their databases in strict mode. Authorize central access explicitly. Package event listeners start centrally. Use the event's tenant for tenant work.
- **Jobs** (`queues.md`). Give every app job `fn middleware(&self) -> TenantAware { TenantAware }` from `tenancy::queue`, including central jobs. Dispatch in the intended scope. Pass IDs and reload in `handle`. Wrap tenant work in `failed`, chain and batch callbacks and custom notification channels in `tenancy::queue::as_tenant`.
- **Workflows**. Pass IDs. Await `tenancy::workflow::start`, `find` and `waiting_for` as the tenant that built them. Leave owner attributes to the package. Use `tenancy::queue::as_tenant` for querying steps and failure hooks. Use `tenancy::workflow::token` for waits, inboxes, resumes and token lookups. Use the same helper on claims and unique keys unless the installed package scopes them automatically, as 0.19 does. Require `tenancy::workflow::find` to return an owned run before cancelling by ID.
- **Cache and auth** (`cache.md`, `central.md`). Prefix shared cache keys, locks, `unique_id` and shared debounce IDs with `tenancy::cache::key`. Use a shared store for debounce. Keep password reset data isolated if you change stores. For unique jobs with database cache in database/schema, set `DB_CACHE_LOCK_CONNECTION` to central. Prefix direct Redis names with `tenancy::redis::key`. Use `tenancy::http::Throttle`. On shared stores including rows, replace login `.throttle(..)` with tenant-keyed `rate_limit` attempts and clear only on success. Include the tenant key and primary key in shared flag scopes (rows, pinned, memory or custom shared stores).
- **Passwords**. Never copy password hashes. With separate tenant users use `CACHE_STORE=database` and leave `DB_CACHE_CONNECTION` unset. In rows the cache is still shared. Verify user IDs are unique across all accounts sharing the reset cache and never reused or isolate reset tokens before enabling resets.
- **Files and links** (`files-and-urls.md`). Reject unsafe relative paths. Use `tenancy::storage::path` for every tenant disk operation, file URL and queued attachment. Serve only public files with `tenancy::storage::asset`. Use `tenancy::url::signed_route` or `temporary_signed_route` with `ValidateSignature`. A link on a central domain must point at a route behind `IdentifyTenantByPath` outside the `api` group, or in the `api` group with `TENANCY_HEADER` or `TENANCY_ORIGIN` set, or signing returns an error. Register fallbacks and catch-alls in the `web` group: one outside both groups that could answer a tenant-signed path makes the link signable but refused with a `403` when used. Reserve `_tenant` and never ignore it. Sign links for tenants on their own domains during a request to that domain.
- **Broadcasting and search** (`broadcasting.md`, `search.md`). Use `tenancy::broadcast::channel`, pass resolved names to the client and require `TenantChannel<Tenant>` plus user authorization on private `{tenant}` channels. Use `SEARCH_ENGINE=database` and leave `SEARCH_QUEUE` off for semantic search.
- **Optional features**. Follow `tenants.md` for `.settings()` with `tenancy::settings::table!()`, `.closing_tenants(..)` with scheduled pruning, and pending tenants with one conditional update in `claim_pending`. Follow `impersonation.md` for `tenancy::impersonation::table!()` centrally, authorized issuance and tenant-only redemption with local redirects.
- **Resource syncing**. Follow `syncing.md` for `tenancy::sync::tables!()`, `Synced`, `.sync::<M>()` and explicit attachments. Allowlist copied fields, consider copy `Hooks` and use `tenancy::sync::resync` or `tenants:sync` after quiet, bulk or raw writes.
- **Deletion**. Stop new work, wait out `TENANCY_LOOKUP_CACHE` and drain requests, streams, tasks and workers across processes. Maintenance alone leaves jobs running. Drop centrally, handle errors and keep the key unavailable. In rows require `drop_database()` to succeed before deleting the tenant row.

## Prove isolation

Follow `testing.md` with strict mode and the chosen backend. Wrap central test queries in `tenancy::central`. Provision two tenants. Write a distinct row as each. Assert exact results for both via real HTTP requests (use `for_tenant` for subdomains) and `run`. Check central sees neither. For database or schema use a same-named test table with a distinct central row and verify it stays unchanged. In rows assert central sees no tenant rows through RLS. Dispatch a job as one tenant, run the worker on an isolated queue and assert its exact write and unchanged results everywhere else. Test denied membership, session separation and the shared features you wired. A query error doesn't prove isolation.

Run `cargo fmt`, `cargo build`, `cargo clippy --all-targets`, `cargo test` and `laravel tenants:check --json` on a provisioned local fixture. Inspect warnings even on success. Report choices, changed files, each checklist result, backend, tests, findings and unverified paths. List required environment names, strict mode activation and rollout steps. Changing `.env.example` alone leaves strict mode off.

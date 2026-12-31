# Upgrading with a coding agent

Each version with changes you have to make has a prompt here. Copy the one for the version you're moving to, and paste it into your coding agent at the root of your application. Moving across several versions, run them oldest first. `0.16` needs no prompt: see [the upgrade guide](/guide/upgrade#to-0-16-from-0-15).

If you prefer to apply the changes yourself, or want the full details for each change, see the [upgrade guide](/guide/upgrade).

For repeat upgrades, [install the `upgrading-tenancy` skill](/guide/agent-skills#upgrade-tenancy) once. Then ask your agent to upgrade tenancy.

## To 0.27 from 0.26

```text
Upgrade tenancy 0.26 and Laravel Rust 0.6 together. Read https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade#to-0-27-from-0-26 and Laravel Rust 0.7's docs/upgrade.md. Use disposable services only. Do not deploy or edit secrets.

Keep existing features. Set tenancy-laravel-rust to 0.27 and laravel-rust to 0.7. Only if the workspace already patches laravel-rust-queue, pin Laravel Rust to =0.7.0 and change the patch tag to v0.27.0. Update Cargo.lock and check for a single queue crate.

Check App literals, ASSET_URL, SQS_REGION, workflow recovery timing, search filters and tenant-scoped paths for replayed AI attachments. Run formatting, Clippy, the application tests in its isolation mode and tenants:check. Report changes, verification and rollback steps.
```

## To 0.26 from 0.25

This prompt upgrades your application from tenancy `0.25` to `0.26` and from Laravel Rust `0.5` to `0.6` together, applies both upgrade guides, checks login/two-factor throttling and stateful API session scoping, and updates the optional queue component tag if used.

```text
Upgrade this application from tenancy-laravel-rust 0.25 to 0.26 and Laravel Rust 0.5 to 0.6 together. Follow these steps in order. Never run migrations or SQL against production or staging databases, never edit secrets in .env files, never print secrets or credentials, and do not deploy. See https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade#to-0-26-from-0-25 for full details.

0. Check versions and update together.
   Read Cargo.toml and Cargo.lock. If tenancy-laravel-rust is older than 0.25, apply the earlier prompts in order first. Otherwise update laravel-rust to "0.6" (keeping existing features) and tenancy-laravel-rust to "0.26" together. If the workspace patches laravel-rust-queue from tenancy-laravel-rust tag v0.23.0, pin laravel-rust to "=0.6.0" and move the patch tag to "v0.26.0". Run `cargo update -p laravel-rust -p tenancy-laravel-rust` (and `-p laravel-rust-queue` if patched) and read Laravel Rust 0.6's docs/upgrade.md. No new tenancy migration is required; rolling back to Laravel Rust 0.5 requires rolling back to tenancy 0.25 together.

1. Apply Laravel Rust 0.6 breaking changes.
   - Rename `isolation_lock_expires_at` to `isolated_for` on every isolated command, including commands registered with `.tenant_command`.
   - Check `#[model]` structs without `table = "..."`, `.constrained()`, `resource!`, `.plural()`, and `.singular()` for changed plural/singular names; add explicit `#[model(table = "...")]` or `.references("...")` where an existing table name changed.
   - Replace `RelationCount` with `RelationAggregate<u64>`, update exhaustive struct literals for `S3Disk`, `Mail`, `Anthropic`, `Cloud`, and AI SDK types (`Step`, `StepResponse`, `ProviderError`, `Event::StreamStart`), check `#[derive(Authenticatable)]` models for `fn token_can` or `two_factor` fields, and fix any scalar `#[validate(distinct)]`.
   - Check PostgreSQL `table.ip_address(..)` migrations against `String` model fields (0.6 creates `inet` on fresh migrations).

2. Check throttling, stateful APIs, tokens, and AI tables.
   - Login throttling is now on by default for `auth.attempt` and `auth.validate`, and `TwoFactor` throttles under `two_factor:...`, both on the default cache without the tenant. On a shared cache store (or `database` in `rows` mode), switch to a tenant cache store. If that isn't possible, also count attempts yourself with `tenancy::cache::key`; Laravel's shared count stays on.
   - If the app enables `middleware.stateful_api()`, verify cross-tenant session isolation on `api` routes and note that central-domain `api` requests carrying both a session cookie and a tenant header, or a tenant's Origin (with TENANCY_ORIGIN=true), are refused with 403 (bearer-token requests stay stateless).
   - If the app adopts `auth.tokens()`, put `laravel::auth::tokens_table!()` in tenant migrations (with `belongs_to_tenant` in `rows` mode) and run token pruning per tenant.
   - Note that `laravel::ai::tables!()` now uses MySQL-safe index names on all drivers in Laravel Rust 0.6.0.

3. Verify locally and report back.
   Run `cargo fmt --check`, `cargo clippy --all-targets`, the app's test suite on its real isolation mode, and `laravel tenants:check --json` on a disposable database. If using the optional queue component, verify one `laravel-rust-queue` 0.6.0 crate at `tag=v0.26.0` with `cargo tree --locked -i laravel-rust-queue`. Report versions changed, files updated, findings, and the deploy/rollback plan.
```

## To 0.25 from 0.24

```text
Upgrade tenancy-laravel-rust to 0.25 with the existing features, isolation and queue configuration. Check the broadcast warning default and SQL listeners. Follow the upgrade guide and plan a worker restart. Keep existing migration locks until all callers can coordinate on the same machine. Leave holds, handoffs and tenant subdomain roots disabled unless requested. Test tenant ownership and the post-logout redirect before replacing custom session logic.
```

## To 0.24 from 0.23

```text
Upgrade tenancy-laravel-rust to 0.24 with existing features and isolation settings. Keep the tenant model unchanged unless I ask for mixed PostgreSQL isolation. If requested, check the existing storage for every tenant before choosing the default for the central migration. Follow the upgrade guide and plan to restart all processes before creating a tenant in the second mode. Test one schema and one database with the same tenant migrations on disposable PostgreSQL servers.
```

## To 0.23 from 0.22

```text
Upgrade tenancy-laravel-rust to 0.23 with existing features. Keep stock Laravel unless requested to enable the community queue cache. Read guide/queue-cache and check tenants:check, strict mode, isolation, dispatchers, unique and debounce IDs, Redis databases, scheduled locks and SQS overflow. For the optional component verify the workspace patch with cargo tree, test worker commands on disposable services and plan a coordinated drain and rollback.
```

## To 0.22 from 0.21

```text
Upgrade tenancy-laravel-rust to 0.22, keeping Laravel Rust 0.5 and the application's features. Read the package upgrade guide. Check CACHE_STORE, cache.default and nested StoreConfig::failover calls. Keep strict mode enabled. Replace a mixed default with an isolated store for the configured mode. Check unique IDs and lock connections, login throttles, password resets and debounce behavior before changing stores. Run tenants:check and report cache-queue-signals. Test two tenants with identical keys and a failed job followed by another tenant's job. Plan a coordinated worker restart and retirement of any shared fallback entries. Don't flush shared infrastructure.
```

## To 0.21 from 0.20

This prompt upgrades your application from tenancy `0.20` to `0.21` and from Laravel Rust `0.4` to `0.5` together, applies both upgrade guides, checks retry safety and optional AI features, and produces a deploy and worker-restart plan.

```text
Upgrade this application from tenancy-laravel-rust 0.20 to 0.21 and Laravel Rust 0.4 to 0.5 together. Follow these steps in order. Never run migrations or SQL against production or staging databases, never edit secrets in .env files, never print secrets or credentials, and do not deploy. See https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade#to-0-21-from-0-20 for full details.

0. Check the current versions and update together.
   Read the resolved tenancy-laravel-rust and laravel-rust versions in Cargo.toml and Cargo.lock.
   - If tenancy-laravel-rust is older than 0.20, stop here and apply the earlier prompts on https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade-with-an-agent in order first.
   - If it's 0.20, update laravel-rust to "0.5" (keeping its existing features) and tenancy-laravel-rust to "0.21" together, then run `cargo update -p laravel-rust -p tenancy-laravel-rust`. Check the lockfile diff and confirm both resolved versions.
   - Read docs/upgrade.md bundled with the installed laravel-rust 0.5 crate and tenancy 0.21's docs/guide/upgrade.md. Note that no new tenancy migration is required, and rolling back to Laravel Rust 0.4 requires rolling back to tenancy 0.20 together.

1. Move tenant drops out of tenant work.
   Search for `drop_database(` and `tenants:drop` across src/ and tests/. In 0.21, every isolation mode (database, schema, and rows) waits for bound work in the current process and immediately refuses a drop called from the tenant's own work. Move any drop called inside a tenant request, `TenantAware` job, or `tenant.run(..)` to central work (for example, dispatch a central job and let the request finish), and handle `TENANCY_DROP_WAIT` timeout errors.

2. Update database retries and check PostgreSQL session rules.
   - Search for `retry_on_lost_connection` across src/, database/, and tests/, and remove every call.
   - Review writes outside transactions for duplicate-write safety: Laravel Rust 0.5 retries a query once after a lost connection outside transactions, including writes. Fresh connections check tenant ownership. A write whose reply was lost after committing can run twice unless wrapped in a transaction or guarded by a unique index. List any non-idempotent writes you wrapped or flagged.
   - In rows mode, check signups, renames and jobs. Start tenant work only after the central transaction commits so a fresh connection can verify the key and primary key. Test this without `refresh_database`.
   - If the app uses PostgreSQL (rows, schema, or database/role administration), check `.env.example`, config, and deployment notes to verify it connects directly or through a session-mode pooler, never a transaction-mode pooler. Note that lost administrative sessions stop instead of reconnecting, so operators must inspect database, role, and teardown state before retrying.

3. Handle optional job dispatch results.
   Search for `JobId`, `ChainDispatched`, and `let` bindings of `dispatch`, `queue::bulk`, and `queue::chain` across src/ and tests/. Update callers for `Option<JobId>`, `Vec<Option<JobId>>`, and `Option<ChainDispatched>`, handling `None` when a unique job is skipped. Keep `TenantAware`, `tenancy::cache::key` in `unique_id`, and a shared default cache store (or central `DB_CACHE_LOCK_CONNECTION`) for worker locks. Do not treat an ID returned inside a transaction (`after_commit`) as proof the worker ran.

4. Update locales, authentication, and throttles.
   - Search for exhaustive `App {` struct literals across src/ and tests/, and add `locale` and `fallback_locale` or spread `..App::from_env(env)`.
   - If the app uses localization, verify `lang/` translations and test validation (including `TenantKey`) and queued work in two languages across two tenants.
   - Search for custom login throttles using `.ip()` on a shared cache store and update them to `.ip_network()` with `tenancy::cache::key` for Laravel 0.5's IPv6 /64 grouping.
   - Search for `auth.validate(` on tenant routes (especially header- or origin-identified API routes) and confirm tenant authorization is checked separately from identification.

5. Check optional AI features (if `laravel-rust`'s `ai` feature is enabled).
   - Point `AI_EMBEDDINGS_CACHE_STORE` in `.env.example` at a tenant store (`tenant-database` or `tenant-redis`), keeping a shared default store for unique job locks, and verify embedding calls run inside the tenant's scope.
   - Confirm per-tenant provider keys are passed per call (e.g. `.provider(Gemini::with_api_key(api_key))`) and never serialized into queued payloads.
   - For conversation history: put `laravel::ai::tables!()` in a tenant migration on SQLite and PostgreSQL; on MySQL or MariaDB, use shorter index names (two generated names in Laravel Rust 0.5.0 exceed MySQL's 64-character limit — see https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/database/ai/2026_01_01_000000_create_conversations.rs). Verify `.for_user(...)` reads, writes, resumes, and `ai::prune_conversations(..)` run inside the tenant's scope. In `rows` mode, protect both `agent_conversations` and `agent_conversation_messages` with `tenancy::rows::belongs_to_tenant` before enabling history.

6. Verify on a disposable local environment.
   Run `cargo fmt`, `cargo build`, `cargo clippy --all-targets`, and the app's test suite on its actual isolation mode, including tests with two tenants that have matching user IDs and distinct records (and localized validation/jobs or AI conversation/embedding isolation where used). Run `laravel tenants:check --json` against a disposable local fixture and inspect all findings.

7. Report back to the human:
   - Resolved laravel-rust and tenancy-laravel-rust versions upgraded from and to.
   - Every file changed, moved `drop_database()` calls, removed `retry_on_lost_connection` calls, non-idempotent writes reviewed, dispatch call sites updated, `App {` literals fixed, throttle/auth/locale updates, and any AI checks.
   - Test and `tenants:check` results, plus any failures or unverified checks.
   - The deploy plan: restart every web server, queue worker, and scheduler so no process keeps pre-0.21 pools; stop new work, drain in-flight requests and jobs across every process, and wait for `TENANCY_LOOKUP_CACHE` to expire before reusing a tenant key or database name; rollback to Laravel Rust 0.4 requires rolling back to tenancy 0.20 together.
```

## To 0.20 from 0.19

The prompt changes your listeners of the package's events, adds the lifecycle tables migration where your provider needs it, and lists what has to happen at deploy. It doesn't switch your cache store: that's a choice to make yourself, after checking your unique and debounced jobs.

```text
Upgrade this application from tenancy-laravel-rust 0.19 to 0.20. Follow these steps in order. Never run migrations or SQL against production or staging databases, never edit secrets in .env files, and never print secrets or credentials. See https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade#to-0-20-from-0-19 for full details.

0. Find the current version.
   Read the tenancy-laravel-rust version in Cargo.toml and Cargo.lock. If it's older than 0.19, stop and apply the earlier prompts on https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade-with-an-agent first. If it's 0.19, change it to "0.20" and run `cargo update -p tenancy-laravel-rust`.

1. Fix listeners of the package's events.
   Search for `DatabaseCreated`, `DatabaseMigrated`, `DatabaseDropped`, `MaintenanceModeEnabled` and `MaintenanceModeDisabled`. They're no longer generic: change `Event<DatabaseCreated<Tenant>>` to `Event<DatabaseCreated>`, and the same for the other four. Change `event.tenant.run(..)` to `event.run(..)` and `event.migrations` to `event.migrations()`. Where a listener reads other fields of `event.tenant`, use `event.tenant_key()` or `event.tenant_id()`, or reload the model by `tenant_id()` inside `tenancy::central` with `.use_write_connection()`, and handle it being gone. Keep listeners that seed or repair the tenant without `queued`. If you add `queued` to any, run its tenant work inside `event.run(..)` and its central work in `tenancy::central`; don't add `TenantAware` to it. List each listener of `DatabaseDropped` that ran tenant work: `run` now refuses it.

2. Check maintenance and pending tenants.
   If the tenant model implements `MaintenanceMode` or `HasPending`, check that `put_down_for_maintenance`, `bring_up_from_maintenance` and `claim_pending` write through the model or the tenant model's connection, never another connection to the central database: they now run inside a central transaction with the tenant's row locked, and a write through another connection would wait forever. Search for `migrate()` or `create_database()` called inside a `db::transaction` on the tenant's own database, and move them out. List any `after_commit` used near `pull_pending` for the human, with the upgrade guide's rule.

3. Add the lifecycle tables.
   If the provider calls `.provision_with`, `.pending_tenants()`, `.closing_tenants(..)` or `.deprovisioning()`, add a central migration in database/migrations that holds only `tenancy::lifecycle::tables!();`. Don't run it against anything but a disposable local database. If the application has a console command named `tenants:dispatch-events`, list it: it now clashes with the package's.

4. Check closing tenants.
   If the provider calls `.closing_tenants(..)`, find code in the tenant model's `deleting` hook and `Deleted` listeners that reads the tenant's database: the database is now dropped before the row is deleted. List it, and suggest moving cleanup to a `TenantDeprovisioned` listener that finds what to clean up by `tenant_id()`. Also remove any `drop_database(` call from that hook and those listeners: the teardown has dropped the database already, and the call now fails the teardown. Tell the human to list tenants with a closing date before deploying and check each one was set for that customer, as the upgrade guide shows.

5. Check queues for SQS or Laravel Cloud.
   If the queue connection is SQS or Laravel Cloud, find its overflow store (`SQS_OVERFLOW_STORE` in .env.example, or the default cache store). If it's a tenant store, or, with `database` or `schema` isolation, Laravel's `database` store on the work's own connection (no `DB_CACHE_CONNECTION`), the application no longer boots: tell the human to point it at a store every worker shares.

6. Check data that 0.20 refuses.
   If the tenant model's primary key is text, tell the human to run the two queries in the upgrade guide's "Text keys that end in spaces, or run past 191 characters" section before deploying. If the central database is MySQL and TENANCY_DATABASE_USERS is on, tell them the application's MySQL user needs `GRANT SELECT ON mysql.*`.

7. Don't switch the cache store.
   Don't change CACHE_STORE. Search for `#[job(unique`, `unique_for`, `debounce_for` and `cache::memo`, and list them for the human with the upgrade guide's cache section, so they can decide.

8. Run `cargo build`, `cargo clippy --all-targets`, and `cargo test`, and fix what fails.

9. Report back to the human:
   - Each listener you changed, and each `DatabaseDropped` listener that ran tenant work.
   - Each maintenance or pending method that writes through another connection, and each `after_commit` near `pull_pending`.
   - The lifecycle tables migration you added, if any.
   - Cleanup in `deleting` hooks or `Deleted` listeners that reads the tenant's database.
   - Every `drop_database(` call removed from a `deleting` hook or `Deleted` listener.
   - The unique, debounced and memoized cache uses you found.
   - The deploy order: stop every 0.19 web server, queue worker and scheduler; run central migrations with `--database <central connection>` with the 0.20 build and provider options; run `laravel tenants:check` and fix its problems; then start every process with the same configuration. 0.19 and 0.20 processes must never run at once.
   - The test results.
```

## To 0.19 from 0.18

The prompt turns on strict mode and fixes the workflow starts that 0.19 refuses. Strict mode changes how central work runs, so the agent lists every change it makes for you to review.

```text
Upgrade this application from tenancy-laravel-rust 0.18 to 0.19. Follow these steps in order. Never run migrations or SQL against production or staging databases, never edit secrets in .env files, and never print secrets or credentials. See https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade#to-0-19-from-0-18 for full details.

0. Find the current version.
   Read the tenancy-laravel-rust version in Cargo.toml and Cargo.lock. If it's older than 0.18, stop and apply the earlier prompts on https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade-with-an-agent first. If it's 0.18, change it to "0.19" and run `cargo update -p tenancy-laravel-rust`.

1. Fix workflow starts and lookups.
   Search for `tenancy::workflow::start`, `tenancy::workflow::find`, and `tenancy::workflow::waiting_for`. Each must be awaited as the same tenant that built it, or centrally if it was built centrally. Separate `run` blocks for the same tenant are fine. Where one is built as one tenant and awaited as another or centrally, move the build next to the await. Remove any `.attribute("tenant", ..)`, `.attribute("tenant_id", ..)` or `.attribute("tenancy.owner", ..)` on a start. Replace `laravel::workflow::PendingStart` in type annotations for these values with `tenancy::workflow::PendingStart`. Find code that reads `tenant_id` from a run's attributes: that attribute is gone, and `tenancy.owner` must not be read or set by the application. Runs started before 0.19 are no longer returned by `find` or `waiting_for`, so a handler that looks a run up before resuming it can't resume them. List the routes that look runs up, and tell the human that every unfinished run (pending, delayed, waiting, running, or holding a claimed token) must finish or be cancelled before the upgraded application takes workflow traffic, since an ordinary 0.19 resume could otherwise reach an old run. There's no safe way to keep them.
   Central tokens are now prefixed `central:` too: find central code that resumes, waits for, or looks up a run with a token written by hand, and build it with `tenancy::workflow::token(..)` inside central work instead.

1a. Check the tenant model's primary key.
   If it's a `String` that can hold capital letters (not an integer, UUID or ULID), tell the human that each capital now goes in cache keys, Redis keys, storage paths, channel names and workflow tokens as `=` and the lowercase letter, so before deploying, with every worker and process that writes files stopped until the new version is running, such a tenant's files must be moved to their new directory, the directories of deleted tenants under `tenants/<key>/` with capitals in their name deleted or set aside (a later tenant could read them on a case-insensitive disk), and Redis keys kept without an expiry handled the same way. Its cache starts empty. Change nothing yourself.

1b. Fix signed links.
   Search for `tenancy::url::signed_route` and `tenancy::url::temporary_signed_route`. On a central domain (in jobs, commands and central requests, where links are built on APP_URL) each must point at a route that runs `IdentifyTenantByPath` outside the `api` group, or is in the `api` group with TENANCY_HEADER or TENANCY_ORIGIN set, or it now returns an error. Also list any route outside both the `web` and `api` groups that could answer a tenant-signed route's path, such as a catch-all or fallback: tenant links there are now refused. List each one that doesn't for the human; don't add middleware to a route without asking.

1c. Check synced memberships on MySQL.
   If the central database is MySQL or MariaDB (DB_CONNECTION and DATABASE_URL in .env.example) and a central migration calls `tenancy::sync::tables!()`, add a new central migration that changes the collation of `tenant_resources`, exactly as the "Synced memberships compare tenants exactly on MySQL" section of the upgrade guide shows. Don't run it. Tell the human to run it before or right after deploying, and that `tenants:check` fails with `attachments-ignore-case` until it has run. Skip this step on PostgreSQL and SQLite.

1d. Rename tenants with `rename`.
   If the provider calls `.sync::<..>()` or `.provision_with::<..>()`, search for `update!` of the tenant model that sets its route key (the column named by `route_key` in its `#[model(..)]`), and for updates of that column through `Tenant::query()`, `db::table(..)` or raw SQL. Replace each with `tenant.rename("new-key").await?`: an update that changes the route key now returns an error. If the tenant model implements `Tenantable::tenant_key` itself, or its database name comes from its key (no `Database::column` in `Tenantable::database()`), list those renames for the human instead of changing them, since the rename is refused, or moves the tenant to a database that doesn't exist yet.

2. Turn on strict mode.
   - Set TENANCY_STRICT=true in .env.example (not .env).
   - In deploy scripts, CI, and docs, change `migrate` and `db:seed` for central migrations to pass `--database` with the central connection's name (DB_CONNECTION in .env.example).
   - In each console command and scheduled task, wrap queries on central models or tables in `tenancy::central(async { .. }).await`. The built-in `tenants:*` commands need nothing.
   - Give every queued job `TenantAware` (`fn middleware(&self) -> TenantAware`), central jobs included. Where tenant work dispatches a job meant to run centrally, wrap the dispatch in `tenancy::central(async { .. }).await`, or it runs as the tenant.
   - In workflows, wrap every step that queries in `tenancy::queue::as_tenant(..)`.
   - In tests, keep the same setting so tests enforce the same rules.

2a. Don't turn on provisioning.
   0.19 adds optional provisioning (`.provision_with::<R>()`). Don't add it during the upgrade. If the application already calls `provision_with`, tell the human that every existing tenant must be adopted with `laravel provisioning:adopt --tenant <key>` before the new version takes traffic.

3. Run `cargo build`, `cargo clippy --all-targets`, and `cargo test`, and fix what fails.

4. Report back to the human:
   - Each workflow start or lookup you moved, the routes that look runs up, and each signed link that points at a route that can't identify its tenant.
   - Each command, task, and job you changed for strict mode.
   - The `tenant_resources` migration you added, if any, and that it must be run.
   - That TENANCY_STRICT=true must be set in every environment's .env, and central migrations run with `--database <central connection>`.
   - The test results.
```

## To 0.18 from 0.17

This one also moves the application to Laravel Rust `0.4`. The prompt has your agent apply Laravel's own upgrade steps, then the package's, and tell you what's left for deploy. Applications whose tenants are keyed by ULIDs have a data migration to review. The agent writes it but never runs it against production.

```text
Upgrade this application from tenancy-laravel-rust 0.17 to 0.18 and Laravel Rust 0.4. Follow these steps in order. Never run migrations or SQL against production or staging databases, never move files in production storage, never edit secrets in .env files, and never print secrets or credentials. See https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade#to-0-18-from-0-17 for full details.

0. Find the current versions.
   Read the tenancy-laravel-rust and laravel-rust versions in Cargo.toml and Cargo.lock.
   - If tenancy-laravel-rust is older than 0.17, stop here. Apply the earlier sections of https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade in order first (their prompts are further down https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade-with-an-agent), and ask the human before going further.
   - If it's 0.17, continue with step 1.

1. Upgrade to Laravel Rust 0.4 and bump tenancy to 0.18.
   - In Cargo.toml, change laravel-rust to "0.4" (keeping its existing features) and tenancy-laravel-rust to "0.18" (typically `tenancy = { package = "tenancy-laravel-rust", version = "0.18" }`), then run `cargo update -p laravel-rust -p tenancy-laravel-rust`.
   - Follow Laravel Rust's own upgrade guide for 0.4: read docs/upgrade.md bundled with the installed laravel-rust crate (in ~/.cargo/registry/src/*/laravel-rust-0.4.*/docs/upgrade.md) and apply every step that applies. Search tenant migrations (database/migrations/tenant/) and tenant code as well as central code: validation rules that now take an array (`one_of`, `not_one_of`, `contains`, `doesnt_contain`), fields or methods named `load_where`, `TypesenseEngine {` literals, and `Ulid` usage.
   - Tell the human that users who chose "remember me" will sign in once more when their sessions end (a Laravel 0.4 change).

2. Fix `run` and `try_run` blocks that return something not `Send`.
   `tenant.run(..)` and `tenant.try_run(..)` now need the block's result to be `Send`. Run `cargo build`; for each error at a `run` or `try_run` call about `Send`, change the block to return owned data (no `Rc`, `RefCell` borrow, or `MutexGuard`).

3. Move `db::transaction` inside tenant work.
   Search for `.run(db::transaction(`, `.try_run(db::transaction(`, and other places where a `db::transaction(..)` future is made outside `run`, `try_run`, `for_tenant`, or `tenancy::central` and awaited inside it. It takes its connection when it's called, so it runs on the outer connection. Change each to `tenant.run(async { db::transaction(..).await })`.

   Also, if TENANCY_ISOLATION is rows or schema, search for `drop_database(` and `tenants:drop` called from a tenant's own work (a route on the tenant's domain, a `TenantAware` job, or inside `run`). Those are now refused: move them to central work (a central route, a job without `TenantAware`, or a command), and report each to the human.

4. Key unique jobs and login throttles by tenant.
   - Search for `#[job(unique` and `unique_for`. For each job that also has `TenantAware`, make `unique_id` return `tenancy::cache::key(..)` around its ID. If the app uses the database cache store (CACHE_STORE=database in .env.example or config) with TENANCY_ISOLATION=database or schema, tell the human to set DB_CACHE_LOCK_CONNECTION to the central connection's name in every environment (read .env.example and config only; don't print .env values). See https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/queues#unique-jobs.
   - Search for `.throttle(` on `auth.attempt`. If the cache store is shared by all tenants (Redis, or anything with TENANCY_ISOLATION=rows), replace it with the rate-limit example at https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/central#login-attempts. With the database cache store and database or schema isolation, leave it.

5. Check for ULID tenant primary keys.
   Find the tenant model (the type given to TenancyServiceProvider). If its primary key is a `Ulid` (`laravel::str::Ulid`, or `ulid::Ulid` before this upgrade):
   - Write the migration Laravel's upgrade guide describes for the tenants table and every column that references it.
   - In the same central migration, lowercase the package's records: `UPDATE tenant_settings SET tenant_id = lower(tenant_id)` if the app uses tenancy settings, and `UPDATE tenant_resources SET tenant_id = lower(tenant_id)` if it syncs resources (`tenancy::sync`). If a synced central model is ULID-keyed too, also lowercase `tenant_resources.resource_id` and the copy model's link column in a tenant migration. Skip any table that doesn't exist.
   - Search for `tenancy::storage::path`. If tenant files are on a disk that tells case apart (S3, or local storage on Linux), tell the human each tenant's folder `tenants/<key>/<ULID>/` must be renamed to the lowercase ULID in every environment. Don't move files yourself.
   - Search for `tenancy::workflow::`. If the app uses it, tell the human to let tenants' workflow runs finish before deploying: runs waiting for a token made before the deploy won't resume, and `tenancy::workflow::find` won't return runs started before it.
   - Tell the human that tenant cache and Redis keys, Throttle counts, and broadcast channel names start fresh once, and that `laravel tenants:check` warns about settings or memberships still in uppercase after the migration.
   - Run the migration only against a local development database that's clearly not production.
   If the key isn't a ULID, skip this step.

6. Verify and report back.
   - Run `cargo build`, `cargo clippy --all-targets`, and `cargo test`.
   - Report back to the human:
     - The laravel-rust and tenancy-laravel-rust versions upgraded from and to.
     - Each file changed, and each Laravel 0.4 upgrade step applied.
     - Any `run`/`try_run` blocks changed (step 2) and transactions moved (step 3).
     - Unique jobs and login throttles changed, and whether DB_CACHE_LOCK_CONNECTION must be set (step 4).
     - For ULID keys: the migration written, and the storage folders and workflow runs to deal with before deploy (step 5).
     - The "remember me" sign-in note.
     - Build, clippy, and test results, plus any open questions or manual steps left before deploy.
```

## To 0.17 from 0.16

0.17 records in each tenant's database which tenant it belongs to. Databases made by earlier versions don't say yet, and a tenant whose database doesn't say can't run, so `tenants:adopt` has to run once in every environment after you deploy. The prompt has your agent find what needs changing and tell you what to run where. It never runs `tenants:adopt` against production itself.

```text
Upgrade this application from tenancy-laravel-rust 0.16 to 0.17. Follow these steps in order. Never run commands against production databases, never edit secrets in .env files, and never print secrets or credentials. See https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade#to-0-17-from-0-16 for full details.

0. Find the current version.
   Read the tenancy-laravel-rust version in Cargo.toml and Cargo.lock.
   - If it's older than 0.16, stop here. Apply the earlier sections of https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade in order first (the 0.15 prompt is further down https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade-with-an-agent), and ask the human before going further.
   - If it's 0.16, continue with step 1.

1. Bump tenancy to 0.17.
   In Cargo.toml, change tenancy-laravel-rust to "0.17" (typically `tenancy = { package = "tenancy-laravel-rust", version = "0.17" }`), then run `cargo update -p tenancy-laravel-rust`. Laravel Rust stays on 0.3.

2. Rename database connections that look like a tenant's.
   The application now refuses to boot if one of its own database connections is named like the package's tenant connections: starting with `tenant_` and containing `#`. Search config/database.rs, other config files, and code that registers connections for such names, and rename any you find.

3. Find code that uses a tenant's connection outside that tenant's work.
   A query on a tenant's connection is now refused unless it comes from that tenant's own work: inside `tenant.run(..)`, a tenant request, or a tenant job. Search for places that keep a connection, a query builder, or a model's connection beyond the work that made it, then use it later: `static`, `OnceLock`, `LazyLock`, struct fields, caches, or `tokio::spawn` (as opposed to `laravel::task::spawn`) holding something from `db::manager().default_connection()`, `db::connection(..)`, or a model query. Also look for `tenancy::central(..)` blocks inside tenant work that use the tenant's connection, and for tests that query a tenant's database from outside `run` or `for_tenant`.
   - Change each to run as the tenant, with `tenant.run(..)` or `tenant.try_run(..)`, getting the connection inside it.
   - Report any site you're unsure of to the human instead of guessing.

4. Find code that makes tenant databases without `create_database()`.
   A tenant's database is now used only when it records the tenant's id, which `create_database()` writes. A database made any other way (restored from a backup, cloned, copied from a template file, made by raw SQL or a script, or a SQLite file copied into place) is refused until `tenants:adopt` records it.
   Search code, scripts, deployment files, and tests for CREATE DATABASE, CREATE SCHEMA, pg_restore, mysqldump restores, and copied .sqlite files used for tenants. Report each to the human: after making such a database, run `laravel tenants:adopt --tenant <key> --force` for that tenant. Don't put `tenants:adopt` into a deploy script that runs on every deploy.

5. Tell the human to adopt existing databases, once per environment.
   Do not run this against production or staging yourself. Tell the human that after deploying 0.17, and before tenants take traffic, they need to run this once in every environment that already has tenants (development, staging, production):
     laravel tenants:adopt --force
   It records each tenant's existing database as its own. It refuses a database another tenant's record names, and the central database or a copy of it. Explain the one risk: run it only when each tenant's database is really its own, since a database that a deleted tenant left behind under the same key would be adopted too. Until it runs, those tenants' requests and jobs fail with an error naming `tenants:adopt`.
   You may run it against a local development database if one is configured and clearly not production.

6. Check impersonation, `_tenant`, and command names.
   - Search for `tenancy::impersonation::token(`. Its third argument must now be a path on the tenant's domain, such as "/dashboard". Change a full URL to its path, and report any you can't.
   - Search routes, links, forms, and tests for a query parameter named `_tenant`, and rename the application's own. Check that APP_SIGNED_URL_IGNORE in .env.example and config doesn't list `_tenant` (read only; don't print .env values).
   - Search for console commands named `tenants:run`, `tenants:check`, `tenants:close`, `tenants:reopen`, or `tenants:prune` in the application, and rename them: the package now registers those names.

7. Check for PostgreSQL with TENANCY_DATABASE_USERS (optional, new).
   If the app uses PostgreSQL with TENANCY_ISOLATION=database, tell the human that TENANCY_DATABASE_USERS=true now gives each tenant a PostgreSQL role of its own (PostgreSQL 15+), and link https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation-modes#a-role-for-each-tenant-on-postgresql. Don't turn it on yourself: it needs the application's role to have CREATEROLE and to own each tenant's database.

8. Verify and report back.
   - Run `cargo build`, `cargo clippy --all-targets`, and `cargo test`. Tests that build tenant databases with `create_database()` or the package's testing helpers need no change.
   - Report back to the human:
     - The tenancy-laravel-rust version upgraded from and to.
     - Each file changed.
     - Any connection renamed in step 2.
     - Every site found in steps 3, 4 and 6, and what you changed or left for them.
     - That `laravel tenants:adopt --force` must run once per environment after deploying, before traffic, with the caveat from step 5.
     - Build, clippy, and test results, plus any open questions.
```

## To 0.15 from 0.14

This one also moves the application to Laravel Rust `0.3`.

```text
Upgrade this application from tenancy-laravel-rust 0.14 to 0.15 and Laravel Rust 0.3. Follow these steps in order. Never run data migrations against production databases or production storage, never edit secrets in .env files, and never print secrets or credentials. See https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade for full details.

0. Find the current versions.
   Read the tenancy-laravel-rust and laravel-rust versions in Cargo.toml and Cargo.lock.
   - If tenancy-laravel-rust is older than 0.14, stop here. Apply the earlier sections of https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade in order first (0.14's own coding-agent steps are in the v0.14.0 GitHub release notes at https://github.com/sitefinitysteve/tenancy-laravel-rust/releases/tag/v0.14.0), and ask the human before going further. Never run data migrations against production.
   - If tenancy-laravel-rust is 0.14, continue with step 1.

1. Upgrade to Laravel Rust 0.3 first, and bump tenancy to 0.15.
   tenancy-laravel-rust 0.15 works with Laravel Rust 0.3 releases only, so the application must be on Laravel Rust 0.3 first.
   - In Cargo.toml, update laravel-rust to "0.3" (keeping its existing features) and update tenancy-laravel-rust to "0.15" (typically `tenancy = { package = "tenancy-laravel-rust", version = "0.15" }`), then update the lockfile (for example `cargo update -p laravel-rust -p tenancy-laravel-rust`).
   - Follow Laravel Rust's own upgrade guide for the framework changes: read docs/upgrade.md bundled with the installed laravel-rust crate (also at https://laravel.com/rust/docs/upgrading) and apply every applicable step, including updating central migrations in database/migrations/.
   - Stop and ask the human if any framework upgrade step requires a decision or a change in deployment environments.

2. Update tenant migrations.
   Search database/migrations/tenant/ (and database/migrations/ if any were missed during Laravel's upgrade) for `AnyTransaction` and `AnyConnection`.
   Change tenant migrations the same way as central ones:
   - Replace `laravel::db::AnyTransaction` with `laravel::db::Transaction` (`tx: &mut Transaction<'_>`).
   - Replace `laravel::db::AnyConnection` with `laravel::db::Connection` (`conn: &Connection`) for migrations that run without a transaction.

3. Update cross-tenant session checks (419 to TokenMismatch).
   A state-changing request carrying a session from another tenant or a central domain now gets Laravel 0.3's `TokenMismatch` error (a 403 response with an `X-CSRF-Error: token-mismatch` header) instead of 419.
   - Search Rust files, tests, and frontend files for `419` and `Page Expired`.
   - Switch server-side checks to `TokenMismatch`, and switch tests and frontend checks to `403` and the `X-CSRF-Error` header (`token-mismatch`), following Laravel's upgrade guide.
   - An `errors.render(|_: &TokenMismatch, ..|)` handler that redirects expired Inertia forms handles these requests too.

4. Check DATABASE_URL and tenant server URLs for disallowed query options.
   Tenancy 0.15 refuses any database URL that tenants' URLs are made from if its query string sets `dbname`, `user`, or `password`, or (for SQLite) `mode=memory`, because Laravel 0.3 reads those options over the database and user in the URL itself. Tenants' work fails with an error until those options are removed and the database and user are put in the URL itself.
   - Search config files, .env.example, and code that builds database URLs or implements `database_server` for `dbname=`, `user=`, `password=`, and `mode=memory`.
   - If a local .env file exists, inspect whether DATABASE_URL or tenant server URLs set any of those query options. Never edit .env secrets yourself and never print secret values, passwords, or full connection strings.
   - Tell the human which variable or server URL uses a disallowed option so they can move the database and user into the URL itself in .env and in every deployment environment.

5. Find code that deletes tenants and flag the deletion caveat.
   Search the codebase, scripts, and docs/workflows for `drop_database` and `tenants:drop`.
   Do not remove them, but report every site you find to the human with this caveat: Laravel Rust 0.3's connection pool can still hand out a connection that a query was taking just as the pool closed, after `drop_database()` has stopped waiting for the tenant's work. Tell the human to stop a tenant's work before deleting it (for example, put it in maintenance mode and let its requests and jobs finish) and not to give its key to a new tenant straight away. See https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/isolation.

6. Check for tenancy::http::Throttle.
   Search for `tenancy::http::Throttle` (or `Throttle` imported from `tenancy`). No code change is needed. When given no explicit `bucket`, `Throttle` names a tenant's counts after its limits in a new way, so inside a tenant those counts start again from zero once at deploy. Note this for the human if the app uses it.

8. Verify and report back.
   - Run `cargo build`, `cargo clippy --all-targets`, and `cargo test` (plus frontend build and tests if frontend files changed). Do not run migrations against production.
   - Grep the codebase again for `AnyTransaction`, `AnyConnection`, `419`, and `Page Expired` to confirm none remain unintentionally.
   - Report back to the human:
     - The laravel-rust and tenancy-laravel-rust versions upgraded from and to.
     - Each file changed.
     - Any DATABASE_URL or tenant server URL query options to fix in .env or deployment environments (without printing secrets).
     - Every `drop_database` and `tenants:drop` site found and the Laravel 0.3 deletion caveat.
     - Whether `tenancy::http::Throttle` is used (counts reset once at deploy).
     - Build, clippy, and test results, plus any open questions or manual steps left before deploy.
```

# Upgrading

Using a coding agent? [Install the `upgrading-tenancy` skill](/guide/agent-skills#upgrade-tenancy). It checks your installed version and applies each upgrade below in order.

## To 0.30 from 0.29

Update `tenancy-laravel-rust` to `0.30`. Laravel Rust stays on `0.7`. No database migration is required.

- For [saved migration rollouts](/guide/migrations#pausing-and-resuming-a-rollout), enable migration coordination on one Unix host with a private, persistent directory. For multiple hosts or ephemeral disks, use the existing staged command without `--rollout`.
- [Disk scans](/guide/commands#resource-usage) run only when you pass `--disk`. Check that your storage credentials allow listing and reading metadata. Budget for up to 16 concurrent metadata requests per scan.
- [Command and scan events](/guide/observability) run centrally. Use the tenant ID to verify the owner before starting tenant work in a listener.

## To 0.29 from 0.28

Update `tenancy-laravel-rust` to `0.29`. Laravel Rust stays on `0.7`. The cache changes require no migration. The new APIs are opt-in. Before enabling [editable public slugs](/guide/identification#editable-public-slugs), migrate the central registry and configure wildcard DNS and TLS. [Tenant mail](/guide/tenants#mail-identity) uses the existing settings table and an application-owned approval rule.

## To 0.28 from 0.27

Update `tenancy-laravel-rust` to `0.28`. No migration or configuration changes are required. For [PlanetScale](/guide/planetscale) PostgreSQL and other providers that route tenant logins by username, see [PostgreSQL connection usernames](/guide/isolation-modes#postgresql-connection-usernames). Laravel Rust stays on `0.7`.

## To 0.27 from 0.26

Upgrade both dependencies together. Keep your existing features. No tenancy migration or application API change is required by tenancy.

```toml
laravel-rust = { version = "0.7", features = ["database-postgres"] }
tenancy = { package = "tenancy-laravel-rust", version = "0.27" }
```

If you use the [optional queue component](/guide/queue-cache), drain workers first. Pin Laravel Rust to `=0.7.0` and change the patch tag from `v0.26.0` to `v0.27.0`. Check that `cargo tree -i laravel-rust-queue` shows a single patched copy. Stock installations need no patch. To roll back, restore the previous application code and lockfile with Laravel Rust 0.6, tenancy 0.26 and the previous patch if used.

Read [Laravel Rust's 0.7 upgrade guide](https://github.com/laravel/rust-framework/blob/v0.7.0/docs/upgrade.md#v070). Check these changes before deployment.

- Add `asset_url: None` to exhaustive `laravel::config::app::App` literals. An existing `ASSET_URL` now changes where Vite loads public assets. Keep private tenant files off that CDN.
- [Provisioning](/guide/provisioning) still schedules recovery every five minutes. For a saved run missing its queued step, Laravel allows 15 minutes for the queue to catch up. Leave the tenant pending while you wait. If you run `workflow:recover` manually, run it again after that interval.
- Laravel reads [AI conversation attachments](/guide/search) from disk again on later turns. Use a fresh tenant-scoped path for each file and keep it while the conversation can resume. Check which files your provider receives. OpenAI-compatible providers now receive non-image attachments too.
- Check `SQS_REGION` if you use SQS. It now takes precedence over `AWS_DEFAULT_REGION`. Check search filters if you use Typesense, Meilisearch or Gemini. Unsupported filters can now return errors.

## To 0.26 from 0.25

Tenancy `0.26` moves the package to Laravel Rust `0.6` (`>=0.6.0, <0.7`), updates `tenants:run` for Laravel's `isolated_for` rename, scopes sessions on `stateful_api()` routes, and rebases the optional queue component onto Laravel Rust `0.6.0`.

Upgrade `laravel-rust` and `tenancy-laravel-rust` together, keeping your database driver and any other features you use:

```toml
laravel-rust = { version = "0.6", features = ["database-postgres"] }
tenancy = { package = "tenancy-laravel-rust", version = "0.26" }
```

Laravel Rust `0.5` is no longer supported. If your application stays on Laravel Rust `0.5`, stay on tenancy `0.25` (`0.25.x`). No new tenancy migration is required for `0.26`. To roll back, stop the new processes and restore your application code, Laravel Rust `0.5`, and tenancy `0.25` together.

Read [Laravel Rust's 0.6 upgrade guide](https://github.com/laravel/rust-framework/blob/v0.6.0/docs/upgrade.md) for all framework changes, or paste the [coding agent prompt](/guide/upgrade-with-an-agent#to-0-26-from-0-25) into your agent.

### Breaking changes from Laravel Rust 0.6

- **Isolated commands:** Rename `isolation_lock_expires_at` to `isolated_for` on any isolated command, including commands registered with `.tenant_command`. Laravel ignores the old method name and falls back to the one-hour default.
- **Table and route parameter names:** Laravel 0.6 updates English plural and singular rules (for example `Feedback` → `feedback`, `Schema` → `schemas`, `caches` → `{cache}`). Check `#[model]` structs without `table = "..."`, `.constrained()`, `resource!`, `.plural()`, and `.singular()` before deploying.
- **Other API renames and struct fields:** Replace `RelationCount` with `RelationAggregate<u64>`, update exhaustive literals for `S3Disk`, `Mail`, `Anthropic`, `Cloud`, and AI SDK types (`Step`, `StepResponse`, `ProviderError`, `Event::StreamStart`), check `#[derive(Authenticatable)]` models for `fn token_can` or a `two_factor` field, and move `#[validate(distinct)]` to list fields.
- **PostgreSQL `ip_address` columns:** Fresh migrations now create `inet` instead of `varchar(45)`. Use `std::net::IpAddr` on models or `table.string("ip_address").length(45)` in migrations.

### Authentication, throttling, and stateful APIs

- **Login and two-factor throttling are on by default:** `auth.attempt` and `auth.validate` now throttle to five attempts per minute under `login:{max}:{millis}:{email}|{network}`, and `TwoFactor` throttles under `two_factor:{purpose}:{type}:{id}`, both on the default cache without the tenant. On a [tenant store](/guide/cache#tenant-stores) or an unpinned `database` cache in `database` or `schema` mode, each tenant is isolated. On a shared cache store (including `database` in `rows` mode), switch to a tenant store. If you can't, [also count attempts yourself](/guide/central#login-attempts) with `tenancy::cache::key`; Laravel's shared count stays on.
- **Stateful SPA APIs (`middleware.stateful_api()`):** Tenancy now scopes sessions on `api` routes too, so a browser session from one tenant (or central) can't cross to another tenant's `stateful_api()` route. A central-domain `api` request carrying both a session cookie and a tenant header, or a tenant's `Origin` (with `TENANCY_ORIGIN=true`), is refused with `403`; bearer-token requests stay stateless and continue to work with header identification.
- **Personal access tokens (`auth.tokens()`):** Put `laravel::auth::tokens_table!()` in your tenant migrations (and add `tenancy::rows::belongs_to_tenant` in `rows` mode). Register `auth:prune-tokens` per tenant rather than running it centrally.

### AI tables and optional queue component

- **AI tables on MySQL:** Laravel Rust `0.6.0` gives `laravel::ai::tables!()` shorter index names that fit within MySQL's 64-character limit, so new migrations can use `laravel::ai::tables!()` on all drivers.
- **Optional queue component:** If you use `compat/laravel-rust-queue` for strict Redis workers, update `laravel-rust` to `=0.6.0`, move the `[patch.crates-io]` tag from `v0.23.0` to `v0.26.0`, and re-verify with `cargo tree` and `tenants:check`. Tag `v0.23.0` remains the component for Laravel Rust `0.5.0`. See [Queue cache](/guide/queue-cache).

## To 0.25 from 0.24

Update `tenancy-laravel-rust` to `0.25` with your existing features. Laravel Rust `0.5` is still supported. You can keep your current isolation mode. No migration is required for a default upgrade.

Workers no longer warn about Laravel's prepared broadcast delivery. Restart workers to pick up the default. Remove `laravel.broadcast.deliver.v1` from `central_jobs` to restore the warning. Pool eviction and wait defaults are unchanged.

With provisioning enabled, ordinary admission now joins the tenant and its provisioning on the writer. Update SQL listeners that count these reads separately. No migration is needed. For multi-process tests, pass `TENANCY_TEST_NAMESPACE` only to the owner's test workers and stop them before the owner exits.

Holds use the existing lifecycle tables and a new `held` status. First install the lifecycle migration if needed, then enable deprovisioning and coordination everywhere. Older workers cannot read this status. Do not start holds during a mixed rollout. Resolve every hold and stop workers before rolling back. A finalized hold is permanent.

Browser handoffs require the optional [central migration](/guide/identification#returning-a-result-from-a-central-callback) before the first start. To roll back, stop new starts, allow five minutes for outstanding returns and remove the routes before dropping `tenant_browser_handoffs`. Leave new options unset for existing routing and migration behavior. Deploy [coordination](/guide/migrations#coordinating-processes-on-one-machine) to every web, worker and CLI process before relying on it. Coordinated operations refuse central transactions and fresh defers the drop event until the rebuild attempt finishes. Keep external exclusion during mixed versions and restore it before rollback. Restart all workers when changing settings. Roll out subdomain roots together so workers and web processes agree on generated URLs.

## To 0.24 from 0.23

Update `tenancy-laravel-rust` to `0.24` with your existing features. Laravel Rust `0.5` is still supported. You can keep your current isolation mode without changing your model or running a migration.

### Opting into mixed PostgreSQL isolation

To [mix schemas and databases](/guide/isolation-modes#mixing-schemas-and-databases), add the guarded column using the mode your tenants have today. Run the central migration first. Deploy the model change to every process, including queue workers, before creating tenants in the other mode. After that, only roll back to a build that understands both modes.

Back up central before adding the column. Check each assignment with `laravel tenants:list` before migrating tenants. Run `laravel tenants:check --require-migrated` to verify the migration histories. Leave shared-table apps on `rows`.

If you used the wrong default, stop the rollout and pause writes. Changing `TENANCY_ISOLATION` won't correct existing rows. If nothing has been written since the backup, restore central, correct the migration and run it again. Otherwise reconcile intervening writes and verify each tenant's original location before restoring. Keep the guard in place and leave tenant data untouched.

## To 0.23 from 0.22

Change `tenancy-laravel-rust` to `0.23`, keeping your features. No migration or queue change is required. Ordinary installations still support Laravel Rust `>=0.5.0, <0.6`.

If you need worker controls with an isolated default, follow [Queue cache](/guide/queue-cache) for the optional 0.5.0 component. Drain old work before changing stores. A Cargo update alone leaves stock behavior in place.

## To 0.22 from 0.21

Keep Laravel Rust `0.5` and change `tenancy-laravel-rust` to `0.22`, keeping your features. No migration is required.

### Check the default cache before deploying

**High impact if you use strict mode and a failover cache.** Search for `CACHE_STORE=failover`, `cache.default` and `StoreConfig::failover`. An idle worker can send subsequent tenant cache calls to a shared fallback, even with a healthy database. In strict mode, boot now fails if the default combines a database store on the current connection with a shared or unknown store. This includes nested stores.

- In database or schema mode, replace the built-in `CACHE_STORE=failover` with `CACHE_STORE=database`. Leave `DB_CACHE_CONNECTION` unset. Check [unique jobs and chains](/guide/cache#strict-mode) before moving locks.
- In any mode you can use `CACHE_STORE=tenant-database` with your own `CACHE_PREFIX` and central cache tables. If you need failover, use only [tenant stores](/guide/cache#failing-over). Review unique and debounced jobs first.

Stop old workers before restarting on the new configuration. Treat values written to a shared fallback as potentially visible to other tenants. Retire the old cache namespace, including outstanding password reset tokens, without flushing unrelated data. Run `tenants:check` and review `cache-queue-signals`. Laravel Rust 0.5.0 still needs a separate queue cache setting for worker controls and error counts.

## To 0.21 from 0.20

Tenancy `0.21` moves the package to Laravel Rust `0.5` (`>=0.5.0, <0.6`), verifies tenant ownership on every fresh database connection, stops database and role administration when its session is lost, and carries the caller's language through tenant scopes and queued jobs.

Upgrade `laravel-rust` and `tenancy-laravel-rust` together, keeping your database driver and any other features you use:

```toml
laravel-rust = { version = "0.5", features = ["database-postgres"] }
tenancy = { package = "tenancy-laravel-rust", version = "0.21" }
```

Laravel Rust `0.4` is no longer supported. If your application stays on Laravel Rust `0.4`, stay on tenancy `0.20` (`0.20.x`). No new tenancy migration is required for `0.21`. To roll back, stop the new processes and restore your application code, Laravel Rust `0.4` and tenancy `0.20` together.

Read [Laravel Rust's 0.5 upgrade guide](https://github.com/laravel/rust-framework/blob/v0.5.0/docs/upgrade.md) for all framework changes, or paste the [coding agent prompt](/guide/upgrade-with-an-agent#to-0-21-from-0-20) into your agent.

### Dropping a tenant

**Impact:** High if you delete tenants from a tenant request, job, or `run` block; low otherwise.

In `0.21`, `drop_database()` withdraws the tenant's pool and waits for all work bound to the tenant in this process across **every** isolation mode (`database`, `schema`, and `rows`), including work between queries or waiting for Laravel to retry a lost connection. Calling `drop_database()` from the tenant's own work would wait for itself and now fails immediately.

Move tenant deletion to central work — a central route, a central job dispatched inside `tenancy::central`, or a console command — and handle timeout errors if in-flight work exceeds `TENANCY_DROP_WAIT`. To delete a tenant from a tenant request, dispatch a central job and let the request finish.

**What to search for:** `drop_database(` and `tenants:drop` across `src/` and `tests/`.

#### Deploying and draining before reuse

`drop_database()` can wait only for work in its own process. Before reusing a tenant key or database name, stop new work, drain in-flight requests and jobs on every web server and queue worker, and wait for `TENANCY_LOOKUP_CACHE` (and read-replica lag) to expire. When deploying `0.21`, restart every web server, queue worker, and scheduler so no process keeps pre-0.21 pools without connection-open ownership checks.

### Database retries and PostgreSQL sessions

**Impact:** Medium if you call `retry_on_lost_connection` or run non-idempotent writes outside transactions.

Laravel Rust `0.5` automatically retries a query once after a lost connection outside transactions (including writes, though not cursors or transactions), and removes `Query::retry_on_lost_connection`. Remove every call to `retry_on_lost_connection`.

Every fresh connection opened by a tenant pool checks database, schema, role, or row ownership before running tenant queries. This check covers new connections, including retries. Drain existing connections in other processes before reuse. If the database committed a write before the reply was lost, retrying that query can apply the write twice. Make writes safe to repeat, or protect writes that must not run twice (such as creating an order or charging a balance) with a transaction or a unique index.

Administrative operations that depend on one physical session — creating or dropping databases, schemas, and roles under a PostgreSQL advisory lock or `SET ROLE` — refuse to reconnect and stop immediately if that session is lost. If an administrative operation fails with a lost-session error, inspect the database, role, and [teardown status](/guide/tenants#tearing-a-tenant-down-now) before retrying. Always connect to PostgreSQL directly or through a session-mode pooler (never a transaction-mode pooler) for `rows`, `schema`, and database or role administration.

**What to search for:** `retry_on_lost_connection` across `src/`, `database/`, and `tests/`.

In PostgreSQL `rows` mode, commit the tenant's creation or key change before starting tenant work. A new connection checks the key and primary key together and can't see an uncommitted change. Check signup handlers and jobs dispatched before commit.

### Unique job dispatches

**Impact:** Medium if you bind or return the result of `dispatch`, `queue::bulk`, or `queue::chain`.

Awaiting a job dispatch now tells you whether the job was queued or suppressed by a unique lock:

| Call | 0.20 (Laravel Rust 0.4) | 0.21 (Laravel Rust 0.5) |
| --- | --- | --- |
| `job.dispatch().await?` / `queue::dispatch(job).await?` | `JobId` | `Option<JobId>` |
| `queue::bulk(jobs).await?` | `Vec<JobId>` | `Vec<Option<JobId>>` |
| `queue::chain(jobs).await?` | `ChainDispatched` | `Option<ChainDispatched>` |

Handle `None` when a unique job is skipped. Inside a database transaction (`after_commit`), `dispatch` returns `Some(id)` immediately before commit and before the unique lock is taken, so don't treat an ID as proof that the worker ran. Keep `TenantAware`, tenant-scoped `unique_id` via `tenancy::cache::key`, and a shared default cache store (or central `DB_CACHE_LOCK_CONNECTION`) for worker locks. See [Unique jobs](/guide/queues#unique-jobs).

**What to search for:** `JobId`, `ChainDispatched`, and `let` bindings of `dispatch`, `queue::bulk`, and `queue::chain` across `src/` and `tests/`.

### Languages, authentication, and throttles

**Impact:** Low.

- **`App` config struct literals:** `laravel::config::app::App` adds `locale` and `fallback_locale` (read from `APP_LOCALE` and `APP_FALLBACK_LOCALE`, defaulting to `en`). Update exhaustive `App { ... }` literals to set both fields or spread `..App::from_env(env)`.
- **Tenant languages:** Choosing a language with `laravel::lang::set_locale` carries across nested `tenant.run(..)` and `tenancy::central(..)` scopes and into queued jobs without leaking across tenants. `TenantKey` validation and signed-link refusals read from your `lang/` files. See [Choosing a language](/guide/tenants#choosing-a-language).
- **Credential validation and IPv6 throttles:** `auth.validate(&email, &password).await?` checks credentials against the identified tenant's users without signing in (verify tenant authorization separately). Laravel Rust `0.5` groups IPv6 addresses by `/64` in guest rate limits and login throttles; `tenancy::http::Throttle` keeps each tenant's counts apart across IPv4 and IPv6 `/64` networks. If you build your own login throttle on a shared cache store, switch `request.ip()` to [`request.ip_network()`](/guide/central#login-attempts) alongside `tenancy::cache::key`.

**What to search for:** `App {` and `.ip()` in custom login throttles across `src/` and `tests/`.

### Optional AI features

If you adopt Laravel Rust `0.5`'s `ai` feature for tenants:

- Point `AI_EMBEDDINGS_CACHE_STORE` at a [tenant store](/guide/search#embedding-caches) (`tenant-database` or `tenant-redis`) so cached embeddings don't cross tenants while your default `CACHE_STORE` stays shared for unique job locks.
- Pass per-tenant provider keys per call (for example, `.provider(Gemini::with_api_key(api_key))`) and keep keys out of queued job payloads.
- Put `laravel::ai::tables!()` in a tenant migration on SQLite and PostgreSQL. On MySQL and MariaDB, two index names generated by Laravel Rust `0.5.0` exceed MySQL's 64-character limit: use [the tenant migration with shorter index names](https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/tests/database/ai/2026_01_01_000000_create_conversations.rs) instead.
- Run `.for_user(...)` reads, writes, resumes, and `ai::prune_conversations(..)` inside the tenant's scope. In `rows` isolation, protect both `agent_conversations` and `agent_conversation_messages` with `tenancy::rows::belongs_to_tenant` before enabling history. See [Conversation history](/guide/search#conversation-history).

## To 0.20 from 0.19

0.20 turns the package's events into records you can queue, adds `TenantReady` and `TenantDeprovisioned` delivered from your central database, lets a teardown take up where it stopped, and adds cache stores that keep tenants apart without a prefix of your own. The breaking changes come first, then how to deploy, then what's new and only changes things once you use it.

Using a coding agent? See [Upgrading with a coding agent](/guide/upgrade-with-an-agent#to-0-20-from-0-19) for a prompt you can paste into it.

### Tenant events no longer carry your model

`DatabaseCreated`, `DatabaseMigrated`, `DatabaseDropped`, `MaintenanceModeEnabled` and `MaintenanceModeDisabled` are no longer generic over your tenant model, and don't carry it. Every listener of them stops compiling until you change it:

| 0.19 | 0.20 |
| --- | --- |
| `Event<DatabaseCreated<Tenant>>` | `Event<DatabaseCreated>` |
| `Event<DatabaseMigrated<Tenant>>` | `Event<DatabaseMigrated>` |
| `Event<DatabaseDropped<Tenant>>` | `Event<DatabaseDropped>` |
| `Event<MaintenanceModeEnabled<Tenant>>` | `Event<MaintenanceModeEnabled>` |
| `Event<MaintenanceModeDisabled<Tenant>>` | `Event<MaintenanceModeDisabled>` |
| `event.tenant.run(..)` | `event.run(..)` |
| `event.tenant.<field>` | `event.tenant_key()`, `event.tenant_id()`, or the model reloaded by `tenant_id()` |
| `event.migrations` | `event.migrations()` |

```rust
// Before
pub async fn seed_new_tenant(event: Event<DatabaseCreated<Tenant>>) -> laravel::Result<()> {
    event.tenant.run(async { Category::seed_defaults().await }).await
}

// After
pub async fn seed_new_tenant(event: Event<DatabaseCreated>) -> laravel::Result<()> {
    event.run(async { Category::seed_defaults().await }).await
}
```

Where a listener reads your model's fields, reload it by `tenant_id()` from the writer, as [Events](/guide/tenants#events) shows, and handle it being gone.

`run` now checks the tenant is still the one the event is about, and returns `tenancy::events::StaleTenantEvent` when it isn't. A listener of `DatabaseDropped` that ran as the tenant now gets that error: the database is gone. A listener without `queued` still runs where the event is dispatched, before the call that did the work returns, so seeding a new tenant's database from `DatabaseCreated` works as before. It can still seed a pending tenant before it's handed out, and repair a tenant while it's down for the maintenance the event announced. With [provisioning](/guide/provisioning), keep required setup in a step of the recipe instead.

The events can now be queued with `#[listener(queued)]`. A queued listener starts as a job with no tenant: run its tenant work in the event's `run`, which enters the tenant only while it takes requests, and its central work in `tenancy::central`. Adding `TenantAware` to it doesn't give it the event's tenant. While the tenant is down for maintenance, `run` returns the `503` a request would get, so give the listener `tries` or `retry_for`. An event about a pending tenant or its database, or about putting a tenant down, never runs as the tenant from the queue. See [Running as the tenant](/guide/tenants#running-as-the-tenant).

`DatabaseDropped` is no longer dispatched when there was no database to drop, and putting down a tenant that's down already, or bringing up one that's up, no longer dispatches a maintenance event.

**What to search for:** `DatabaseCreated<`, `DatabaseMigrated<`, `DatabaseDropped<`, `MaintenanceModeEnabled<`, `MaintenanceModeDisabled<`, and `event.tenant` in your listeners.

### Maintenance methods run in a transaction, and database events wait for a commit

`tenants:down` and `tenants:up` now call your `put_down_for_maintenance` and `bring_up_from_maintenance` inside a central transaction, with the tenant's row locked, and change only the tenants they selected. A method that writes through the model, or a query on the tenant model's connection, needs no change. One that writes through another connection to the central database waits for that lock, and the command never finishes: write through the model's connection instead. See [Maintenance mode](/guide/tenants#maintenance-mode).

`tenant.migrate()` and `create_database()` now return an error when they're called inside a transaction on the tenant's own database. Call them before the transaction begins, or after it ends. On SQLite, `create_database()` also returns an error inside a central transaction unless the database is already the tenant's own, since SQLite gives a rolled-back row's primary key to the next tenant. Create it once the transaction commits.

The database events wait for a central transaction around the call to commit, listeners marked `at_dispatch` included, and a rollback drops them, even when the call ran inside a transaction on another connection. A listener's error then comes back from the central transaction, as an `AfterCommitError`, rather than from `create_database()`. With no central transaction but one on another tenant's database, they wait for that one. See [the table of when each event is dispatched](/guide/tenants#events).

`pull_pending()`, `tenants:pending-clear`, and `tenants:pending-create` when a build fails, now call your `claim_pending` inside a central transaction with the tenant's row locked. The commands delete the row in the same transaction. `pull_pending()` passes over a tenant whose key, database or server changed after it was listed, and one whose row another transaction holds a lock on, and returns an error when `claim_pending` returns `true` but `is_pending` still says the tenant is pending. Passing over locked rows needs MySQL 8.0 or later, or MariaDB 10.6 or later, which Laravel's database queue needs already. The same rule applies: write through the model's connection, never another one. If you write the customer's first data from an `after_commit` callback after `pull_pending()`, register it with `tx.after_commit(..)` on the handle of the transaction or savepoint that called `pull_pending()`, not on an outer transaction's handle, and not with `laravel::db::after_commit` inside a transaction on another connection. See [Pending tenants](/guide/tenants#pending-tenants).

**What to search for:** `impl MaintenanceMode`, `impl HasPending`, `after_commit` near `pull_pending`, and calls to `migrate()` or `create_database()` inside `db::transaction`.

### Closing tenants are torn down in steps

`tenants:prune` now records a teardown before it drops anything, and takes up a teardown that stopped partway on its next run. What changes for you:

- The tenant's database is dropped before its row is deleted, not after. Your model's `deleting` hook and `Deleted` listeners run once the database is gone, so don't read the tenant's database there. Do cleanup that needs the tenant's key in a [`TenantDeprovisioned`](/guide/tenants#tenantdeprovisioned) listener instead.
- Remove any call to `drop_database()` from your model's `deleting` hook and from `Deleted` listeners. The teardown has dropped the database by then, and an ordinary drop of a tenant with a teardown is refused, so a `deleting` hook that drops would fail the teardown's last step on every run, and a listener that drops would make every `tenants:prune` report a failure.
- Once `tenants:prune` claims a tenant, `reopen` returns `false` and `close_in` returns an error. A tenant reopened before the claim is kept, as before.
- A tenant whose teardown fails stays closed, and a request to it gets a `404`, until a later run finishes the teardown. `tenants:check` reports it as `deprovision-failed`.
- `tenants:prune` still prints `acme: deleted.` for each tenant. With nothing to do, it prints `No tenant is due to close. No teardown is waiting.`

Deploy with every process on 0.20 before `tenants:prune` next runs, as [Deploying 0.20](#deploying-0-20) shows: a process still on 0.19 doesn't read the teardown records, so it would let work into a tenant that's being torn down. Keep `.closing_tenants` or `.deprovisioning()` on in every process for as long as you keep torn-down tenants' rows or teardown records: without either, the package doesn't read the records, and a kept row would be let in again.

Runs for every tenant, such as `tenants:migrate`, `tenants:seed` and `tenants:run`, and `tenancy::console::Tenants` in your own commands, now leave out tenants that have been torn down.

Pending tenants no longer take a closing date, and `pull_pending` clears one a pending tenant has. In 0.19, `close_in` worked on a pending tenant and the date stayed when the tenant was handed out, so a customer could have been given a closing date they never chose. Before `tenants:prune` next runs on 0.20, list the tenants that have a closing date and check each one was set for that customer:

```sql
SELECT id, closes_at FROM tenants WHERE closes_at IS NOT NULL ORDER BY closes_at;
```

Use the column your model's closing date is stored in. For a date the customer didn't choose, call `reopen` on the tenant.

A pending tenant that was given a closing date in 0.19 is no longer pruned: `tenants:prune` reports it as a pending tenant and exits with an error until you `reopen` it or remove it with `tenants:pending-clear`.

### Text keys that end in spaces, or run past 191 characters

On MySQL and MariaDB, a tenant whose text primary key ends in a space (`abc `) no longer has [settings](/guide/tenants#settings), and can't be provisioned or adopted: the package's central tables can't tell its key from `abc`. Settings it saved before stay its own and go when its row is deleted. Writing a setting to `abc` fails while `abc ` holds the same name. If `abc ` holds a provisioning, `abc` counts as not ready until `abc ` is deleted.

On every database, a primary key longer than 191 characters, the most the package's central tables hold, is now refused for settings, provisioning, teardowns and lifecycle events. PostgreSQL and MySQL cut trailing spaces off a value that's too long instead of refusing it, so before 0.20 such a key could be recorded as a shorter one.

Integer keys, ULIDs, and text keys of up to 191 characters with no trailing spaces are unaffected. Otherwise, before 0.20 two tenants could share a setting: on MySQL, `abc ` saving a setting `abc` already had kept `abc`'s row with `abc `'s value, and on PostgreSQL or MySQL, a 192-character key ending in a space saved its settings under the 191-character key in front of it. The package can't tell those apart afterwards, so check them by hand before you deploy 0.20. The first query lists the tenants concerned. The second lists the settings stored under a key of exactly 191 characters or ending in a space, which includes those a deleted tenant left behind:

```sql
SELECT id FROM tenants
WHERE id LIKE '% ' OR CHAR_LENGTH(id) > 191;

SELECT tenant_id, name FROM tenant_settings
WHERE tenant_id LIKE '% ' OR CHAR_LENGTH(tenant_id) = 191;
```

### MySQL tenant users: grant `SELECT` on the `mysql` schema

With `TENANCY_DATABASE_USERS` on MySQL, a teardown now reads what the tenant's user was granted before it drops the user, and leaves a user granted anything beyond its own database. Give your application's MySQL user `SELECT` on the whole `mysql` schema, not only `mysql.user`:

```sql
GRANT SELECT ON mysql.* TO 'app'@'%';
```

Without it, a teardown stops before it drops anything, and says so.

### SQS and Laravel Cloud overflow stores

An SQS or Laravel Cloud queue connection that keeps overflowing payloads in a tenant store, including your default store when it names none, now stops the application from booting, since its workers would lose those jobs. So does one that keeps them in Laravel's `database` store on the work's own connection with `database` or `schema` isolation. Set `SQS_OVERFLOW_STORE` to a store every worker shares, such as `redis` or a database store on your central connection. On Laravel Cloud, change the managed queue's overflow store in Laravel Cloud. See [SQS and Laravel Cloud overflow](/guide/cache#sqs-and-laravel-cloud-overflow).

### Add the lifecycle tables

If your provider calls `.provision_with`, `.pending_tenants()` or `.closing_tenants(..)`, or you turn on `.deprovisioning()`, add a central migration with `tenancy::lifecycle::tables!();`, and run it as [Deploying 0.20](#deploying-0-20) shows:

```rust
// database/migrations/2026_12_19_000000_create_tenant_lifecycle_tables.rs
tenancy::lifecycle::tables!();
```

Until it has run, no work runs as a tenant, and `pull_pending`, `tenants:prune`, `tenants:dispatch-events` and `provisioning:dispatch` fail: the error names the migration. `tenants:check` reports it as `lifecycle-tables`. See [the lifecycle tables](/guide/tenants#the-lifecycle-tables).

### Deploying 0.20

0.19 and 0.20 processes must never run side by side: a 0.19 process doesn't read teardown records or the lifecycle tables, so it would let work into a tenant 0.20 is tearing down. Deploy in this order:

1. Stop every 0.19 process: web servers, queue workers and the scheduler.
2. With the 0.20 build and the provider options you'll run with, such as `.closing_tenants`, `.deprovisioning()`, `.pending_tenants()` or `.provision_with`, run your central migrations on the named central connection, as [strict mode](/guide/central#strict-mode) needs: `laravel migrate --database central`, with your central connection's name. The lifecycle tables aren't checked at boot, so `migrate` runs before they exist.
3. Run `laravel tenants:check`. Fix every problem it reports, such as `lifecycle-tables`, before you go on, and read the warnings.
4. Start every process, all with that same configuration.

Once it's running:

- A teardown is for good. Once `tenants:prune` or `deprovision` claims a tenant, nothing reopens it: give the customer a new tenant.
- A teardown that stops partway, or whose worker dies, is taken up again by the next `tenants:prune` once its worker's hold runs out, after two minutes or `TENANCY_DROP_WAIT` plus 30 seconds. You don't need to do anything, but `tenants:check` reports one that failed or stalled.
- Before you give a torn-down or deleted tenant's key to a new tenant, let its work finish in every process, as before. Run `tenants:check` after restoring a backup: `deprovision-leftover` reports a torn-down tenant's database that's back.
- Tenants that were ready before the upgrade get no `TenantReady`. Nothing replays it for them.
- `pull_pending` now calls your `claim_pending` in a central transaction, as [above](#maintenance-methods-run-in-a-transaction-and-database-events-wait-for-a-commit) says.
- The provider adds the command `tenants:dispatch-events`. A command of your own with that name clashes with it: rename yours.

### Keep the cache apart with a tenant store

0.20 adds three cache stores that keep every value and lock apart by tenant without a prefix of your own: `tenant-memory` for one process, `tenant-database` on your central database's cache tables, and `tenant-redis`, which needs the package's `redis` feature. See [Tenant stores](/guide/cache#tenant-stores) to pick one.

Before you make one your default, check your queued jobs. A `unique` job a tenant dispatches stays locked for good once it has run on a tenant store, `unique_for` stays locked until it expires, and `debounce_for` holds nothing back. If you rely on them, keep your shared default and use a tenant store by name. With strict mode on, a tenant store as your default also keeps central unique jobs locked and stops `queue:restart` working. See [Queued jobs](/guide/cache#queued-jobs).

To switch, set the store and, for `tenant-database` or `tenant-redis`, a prefix no other application on the same database or Redis uses:

```ini
CACHE_STORE=tenant-database
CACHE_PREFIX=acme_production_
```

A new store starts empty: values your old store held aren't read, password reset links already sent stop working, and locks taken there, unique jobs' included, are no longer seen. Switch once your queues are drained of unique jobs, and expect a cold cache. Likewise, a new `CACHE_PREFIX` starts every store on fresh names. Payloads that SQS or Laravel Cloud overflow already holds are read under the worker's current prefix, so they're lost, along with reset links and locks under the old prefix. If you already have a prefix of your own, keep it. Otherwise change it when the queue is drained, and keep `SQS_OVERFLOW_STORE` where it is until it is.

For `tenant-database`, add `laravel::cache::tables!();` to your central migrations if they don't have it, and run them. A name longer than 255 characters once stored is refused with an error rather than shortened. For `tenant-redis`, turn on the feature:

```toml
tenancy = { package = "tenancy-laravel-rust", version = "0.20", features = ["redis"] }
```

You can then drop `tenancy::cache::key` from ordinary `get`, `put`, `remember` and lock calls on that store. Keep it in three places:

- Every key you memoize with `cache::memo()`, on reads and writes. See [Memoized values](/guide/cache#memoized-values).
- Keys on Laravel's own stores, such as `memory` or `redis`, used by name.
- Rate-limit keys you pass to `laravel::rate_limit` on such a store.

`cache::flush()` on a tenant store returns an error in a tenant's work. Flush from central work, such as a console command. `tenant-redis` can't be flushed at all. With strict mode on, wrap central cache work in `tenancy::central`.

If you already use the name `tenant-memory`, `tenant-database` or `tenant-redis`, rename it. A cache store of yours under one of those names stops the application from booting. A driver of yours registered under one, with `app.cache().extend(..)`, replaces the package's without an error, and `tenants:check` can't tell, so rename that too.

### `tenants:check` has a new cache warning

`tenants:check` now warns with `cache-tenant-queue-locks` when your default store is a tenant store, and reports a cache store whose driver it doesn't know as one it couldn't check, instead of as shared.

### Strict mode and the scheduler

With strict mode on, a task marked `without_overlapping` or `on_one_runner` doesn't run when the scheduler's locks are on a tenant store or on a store on the default connection, such as Laravel's `database` store as it comes, since the scheduler takes them unscoped. This was already true before 0.20 for the `database` store. Give the scheduler a `database` store on the central connection by name, with tables of its own, or use Laravel's `redis` store. See [The scheduler](/guide/cache#the-scheduler).

### New: `TenantReady`, and `tenants:dispatch-events`

[`TenantReady`](/guide/tenants#tenantready) says a tenant is ready for its customer, from a finished recipe or a pending tenant handed out. It's delivered at least once, so key what mustn't happen twice by `event.id()`. Tenants that were ready before the upgrade get none. The provider schedules the new [`tenants:dispatch-events`](/guide/commands#tenants-dispatch-events) every minute, so make sure your scheduler runs. A command of your own named `tenants:dispatch-events` now clashes with it.

### New: `deprovision`, and `TenantDeprovisioned`

[`tenant.deprovision()`](/guide/tenants#tearing-a-tenant-down-now) tears a tenant down now and keeps its row, for billing or audit. Turn it on with `.deprovisioning()` on the provider, which needs the lifecycle tables. `.closing_tenants` turns it on too. [`TenantDeprovisioned`](/guide/tenants#tenantdeprovisioned) is delivered once each teardown finishes, from either. Nothing changes until you use them.

### New: a sign-in event, and jobs that wait out maintenance

`tenancy::impersonation::sign_in` now dispatches [`ImpersonationSignedIn`](/guide/impersonation#signing-in) once someone is signed in. A job with [`TenantAware.wait_for_maintenance()`](/guide/queues#waiting-out-maintenance) waits while its tenant is down instead of running. Neither changes anything until you use it.

```rust
use laravel::time::ToSpan;

#[job(retry_for = 1.hours())]
impl IndexProjects {
    fn middleware(&self) -> impl laravel::queue::IntoMiddleware {
        TenantAware.wait_for_maintenance()
    }

    async fn handle(self) -> laravel::Result<()> {
        // ...
    }
}
```

Each wait uses an attempt, so give the job `tries` or `retry_for` to outlast your longest maintenance. Without `.maintenance_mode()` on the provider, it's the same as `TenantAware`. `ImpersonationSignedIn` announces a sign-in only: nothing announces the end of an impersonation, so record sign-ins centrally:

```rust
#[listener(queued)]
pub async fn audit_impersonation(event: Event<ImpersonationSignedIn>) -> laravel::Result<()> {
    tenancy::central(async {
        AuditEntry::record(event.tenant_id(), event.user_id(), event.impersonator_id()).await
    })
    .await
}
```

### What to search for

`DatabaseCreated`, `DatabaseMigrated`, `DatabaseDropped`, `MaintenanceModeEnabled`, `MaintenanceModeDisabled`, `event.tenant`, `event.migrations`, `TenantAware`, `impl MaintenanceMode`, `impl HasPending`, `claim_pending`, `pull_pending`, `closing_tenants`, `pending_tenants`, `provision_with`, `CACHE_STORE`, `cache::store`, `.memo()`, `cache::memo`, `cache::flush`, `cache::key`, `unique`, `debounce_for`, and a command of your own named `tenants:dispatch-events`.

## To 0.19 from 0.18

0.19 closes five ways work could cross from a tenant to central data or to another tenant, asks every application to run in strict mode, and adds optional [provisioning](/guide/provisioning) for new tenants.

Using a coding agent? See [Upgrading with a coding agent](/guide/upgrade-with-an-agent#to-0-19-from-0-18) for a prompt you can paste into it.

### Turn on strict mode

**Impact:** Medium. Recommended for every application. Nothing changes until you turn it on.

Without [strict mode](/guide/central#strict-mode), work that loses its tenant, such as a job without `TenantAware`, runs on your central database. `tenants:check` now warns about it, with the code `strict-off`. To turn it on:

1. Set `TENANCY_STRICT=true` in every environment.
2. Run central migrations and seeders on your central connection by name: `laravel migrate --database postgres`.
3. Wrap central queries in your console commands and scheduled tasks in `tenancy::central(..)`.
4. Give every job `TenantAware`, central ones included. A central job that tenant work dispatches, such as a report for your own staff, is dispatched inside `tenancy::central(..)`, or it runs as the tenant.

**What to search for:** `#[job]` impls without `TenantAware`, `.dispatch()` calls for central jobs in tenant requests, `#[command]` handlers and `schedule()` tasks that query central models, and `migrate` in deploy scripts.

### Workflow starts belong to the tenant that builds them

**Impact:** Medium if runs are unfinished when you deploy. Low otherwise.

`tenancy::workflow::start` now returns `tenancy::workflow::PendingStart`, with the same methods as Laravel's, instead of Laravel's own. A start built as one tenant and awaited as another, or centrally, returns an error. `find` and `waiting_for` check the same way when they're awaited.

Each run now records its owner in a `tenancy.owner` attribute, signed with `APP_KEY`, central runs included, and `find` and `waiting_for` go by that alone. Rotating `APP_KEY` leaves waiting runs found by no one, so let them finish first. The `tenant` attribute stays as a label for `workflow:list`, and `tenant_id` is gone. Naming `tenant` or `tenancy.owner` in `.attribute(..)` is an error. `.unique(..)` and `.claim(..)` now make the key the tenant's own, so `.unique(tenancy::workflow::token(..))` still works, and so does a plain key. Central keys and tokens get a prefix too: `tenancy::workflow::token("report")` now returns `central:report` in the central context, and a central `.unique(..)` or `.claim(..)` is prefixed the same way. Build central tokens you resume with `token`, never by hand.

A run started before 0.19 has no owner, so `find` and `waiting_for` don't return it, and a handler that looks a run up before resuming it, as the [queues guide](/guide/queues#workflows) shows, can't resume it. Before you deploy, let every unfinished run finish, or cancel it: pending, delayed and waiting runs alike, and runs that claimed a token. An unfinished run from 0.18 can hold a `unique` key or a claimed token that's now the text of a tenant's. A `unique` start that finds such a run returns an error instead of its ID, but a resume would still reach it. `workflow:list --status pending`, `--status waiting` and `--status running` show what's left. Don't open the upgraded application to workflow traffic until that list is empty: an ordinary 0.19 resume could otherwise deliver a tenant's value to an old run.

```rust
// Before: built as Acme, awaited as Globex, its steps ran as Globex.
let start = acme.run(async { tenancy::workflow::start(Report) }).await;
globex.run(async { start.await }).await?;

// After: await it as the tenant that built it.
acme.run(async { tenancy::workflow::start(Report).await }).await?;
```

**What to search for:** `tenancy::workflow::start`, `find` or `waiting_for` whose result is stored or returned before it's awaited, `laravel::workflow::PendingStart` in type annotations next to it, and `"tenant_id"` read from a run's attributes.

### Primary keys with capital letters get new names

**Impact:** Low. Only for tenant models whose primary key is text with capital letters in it. Integers, UUIDs and ULIDs aren't affected.

MySQL compares text without regard to case by default, and so do the file systems macOS and Windows use by default. A tenant whose primary key is `AbC` shared names there with a later tenant given the key `abc`. Each capital in a primary key now goes in names as `=` and the letter in lowercase, so `AbC` is written `=ab=c`: in `tenancy::cache::key`, `tenancy::redis::key`, `tenancy::storage::path`, `tenancy::broadcast::channel` and `prefix`, and `tenancy::workflow::token`. Before you deploy, stop every worker and process that writes files, and keep them stopped until the new version runs, so an old one can't recreate a directory you've cleared. Then list the directories under `tenants/<key>/` whose name has capitals in it. Move each live tenant's to its new name. Delete or set aside those whose tenant no longer exists: on a case-insensitive disk, a later tenant given the key, whose primary key is the same letters in lowercase, would read them. Do the same for Redis keys you keep without an expiry, which start `tenant:<key>:<id>:`. Expect the cache of such a tenant to start empty.

**What to search for:** your tenant model's primary key type. Only a `String` key with capitals needs anything.

### Synced memberships compare tenants exactly on MySQL

**Impact:** Medium on MySQL and MariaDB, if you sync resources and your tenant model's primary key, or a synced model's, is text. None otherwise.

The table of synced memberships compared tenants' primary keys without regard to case on MySQL and MariaDB, so a tenant `abc` could receive the copies a deleted tenant `AbC` left behind. `tenancy::sync::tables!()` now makes the table compare exactly, and the package checks each key itself, so an existing table no longer leaks while you upgrade it. Change your existing table's collation with a new central migration:

```rust
// database/migrations/2026_12_18_000000_make_tenant_resources_compare_exactly.rs
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query(
        "ALTER TABLE tenant_resources \
         MODIFY resource varchar(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL, \
         MODIFY resource_id varchar(191) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL, \
         MODIFY tenant_id varchar(191) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL, \
         MODIFY tenant_key varchar(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL",
    )
    .statement()
    .await
    .map(drop)
}
```

Until you do, `tenants:check` fails with `attachments-ignore-case`, and attaching a record to a tenant is refused while the table holds another tenant's attachment of it under a key that differs only in case, rather than changing that tenant's attachment. Skip this on PostgreSQL and SQLite, which compare exactly already.

A synced model whose primary key is text is now compared with the key it was read by, so a central table that ignores case never has `X1`'s columns copied in for `x1`. Nothing to change for that.

**What to search for:** `tenancy::sync::tables!()` in your central migrations, on an application that runs on MySQL or MariaDB.

### Jobs with half a tenant don't run

**Impact:** Very low.

A job or workflow run that carries a tenant's primary key without its key, as only a forged or damaged one does, now fails instead of running centrally.

### Signed links to routes that can't identify a tenant

**Impact:** Low.

On a central domain, only a route that identifies its tenant can check that a signed link is its tenant's: one with `IdentifyTenantByPath` outside the `api` group, or one in the `api` group with `TENANCY_HEADER` or `TENANCY_ORIGIN` set. `tenancy::url::signed_route` and `temporary_signed_route` now return an error for a link on a central domain to any other route, such as one signed in a queued job for a tenant on its own domain. Those links were always refused with a `403` when used, and the handler of a route in neither group could run first.

A link like that, made before you upgraded, is refused before its handler runs. So is a link to a route with a `{tenant}` parameter that doesn't run `IdentifyTenantByPath`, which was let through before. Because Laravel doesn't let a package see which route will answer until it runs, a tenant's link on a central domain is also refused when a route outside both groups could answer its path, such as a catch-all or a fallback outside the `web` group. Register fallbacks in the `web` group, and move such catch-alls there too if your tenants' signed links stop working.

**What to search for:** `tenancy::url::signed_route` and `temporary_signed_route` in jobs, commands and central requests. Point them at a route with `IdentifyTenantByPath` outside the `api` group, or in the `api` group with `TENANCY_HEADER` or `TENANCY_ORIGIN` set, or sign the link during a request to the tenant's domain.

### Rename tenants with `rename`

**Impact:** Only if you sync resources and rename tenants.

A synced record's attachment used to follow a tenant to a new key however its key changed. It now follows only `tenant.rename("acme-corp")`, which checks the tenant's row, locked, before it moves anything. An update that changes the model's route key, such as `update!(tenant { slug: "acme-corp" })`, returns an error and carries nothing, since it can't tell which key the row had before it: inside a transaction it's rolled back when you return the error. If you implement `Tenantable::tenant_key` to build the key from other columns, `rename` refuses the tenant. A tenant renamed by a query, or by an update outside a transaction, can't be told apart from a new tenant given a deleted tenant's primary key, so the attachments made under its old key reach no one, and `tenants:check` warns about them (`attachments-under-another-key`). Give such a tenant its old key back, then rename it.

0.19 also makes a rule explicit: a tenant's primary key is never given to another tenant, even after it's deleted. Use ULIDs or UUIDs, or an auto-incrementing key that never hands out a value twice, delete tenants through the model, and rename them with `rename`. `tenants:check` warns about a SQLite tenants table that reuses primary keys (`primary-keys-reused`). See [A primary key is for good](/guide/tenants#a-primary-key-is-for-good).

**What to search for:** `update!` of your tenant model that sets its route key, and updates of that column with `Tenant::query()...update()`, `db::table("tenants")` or raw SQL. Replace each with `tenant.rename(..)`.

### `tenants:check` warns about shared cache stores

**Impact:** Low. Nothing changes until you read the warnings.

`tenants:check` now warns when your default cache store, or a store it fails over to, is shared by every tenant: memory, Redis or a custom store, or the database store in `rows` mode (`cache-shared` and `cache-failover-shared`). It also warns about a database store with `DB_CACHE_CONNECTION` set (`cache-pinned`), and with `DB_CACHE_LOCK_CONNECTION` set (`cache-locks-pinned`): keep the second if you set it for [unique jobs](/guide/queues#unique-jobs), and name your locks with `tenancy::cache::key`. If your tenants have users of their own, switch to `CACHE_STORE=database` with the cache tables in your tenant migrations. Otherwise check that every key goes through `tenancy::cache::key`, built inside the tenant's work. See [Cache](/guide/cache#tenants-check-warns-about-shared-stores).

**What to search for:** `CACHE_STORE` and `DB_CACHE_CONNECTION` in your environments, `cache::lock(` names without `tenancy::cache::key`, and `cache::flush()` in tenant code.

### A migration history that can't be read has its own code

**Impact:** Low, unless a script reads `tenants:check --json`.

`tenants:check` used to report a tenant whose migration history it couldn't read as `migrations-pending`. It now reports it as `migrations-unverified`, since running `tenants:migrate` can't fix it. Both are still warnings. A script that looks for `migrations-pending` to hold a deploy should look for both codes, or run `tenants:check --require-migrated`, which fails on either. See [Holding a deploy until every tenant is migrated](/guide/commands#holding-a-deploy-until-every-tenant-is-migrated).

**What to search for:** `migrations-pending` in deploy scripts and CI.

### Maintenance events carry the tenant as saved

**Impact:** Low, unless a listener reads a relation.

`MaintenanceModeEnabled` and `MaintenanceModeDisabled` used to carry the model your `put_down_for_maintenance` or `bring_up_from_maintenance` method left behind. They now carry the tenant read again from your central database's writer after the method runs, so the event matches what was saved even when your method writes with a query. Relations the method loaded aren't on it. A listener that reads one should load it first, as Laravel's [Reading loaded relationships](https://github.com/laravel/rust-framework/blob/0.x/docs/model-relationships.md) describes.

**What to search for:** listeners for `MaintenanceModeEnabled` and `MaintenanceModeDisabled` that read relations.

### Turning on provisioning

**Impact:** None unless you turn it on.

0.19 adds [provisioning](/guide/provisioning): a new tenant's database and first records are set up in the background, and the tenant stays closed until they're done. If you turn it on with `.provision_with::<R>()`:

1. Add a central migration with `tenancy::provisioning::table!();` and, unless you have the workflow tables already, one with `laravel::workflow::tables!();` on the connection your workflow store uses (central unless you've set `DB_WORKFLOW_CONNECTION`), each in its own file, and run them. Nothing checks at boot that they're there.
2. Before traffic reaches the new version, run `laravel provisioning:adopt --tenant <key>` for every tenant you already have. A tenant with no provisioning is closed.
3. Move work your listeners of `DatabaseCreated` do as the tenant into a step of your recipe. A provisioning tenant isn't ready when its database is created, so that work is refused.
4. Replace the code that calls `create_database()` and `migrate()` at sign-up with `tenant.provision()`.
5. If you move tenants to another database, run `laravel provisioning:adopt --tenant <key>` after each move. A ready tenant is closed at a database it wasn't set up at until it's checked there, and its status is `NeedsAdoption`. Rename tenants with `rename`: one renamed by a query is closed too, and so is one whose database is named from its key, until its database is moved to the new name and checked there.

**What to search for:** `create_database()` and `migrate()` in your sign-up code, and listeners of `tenancy::events::DatabaseCreated`.

## To 0.18 from 0.17

0.18 moves to Laravel Rust 0.4, and supports the features 0.4 adds that would otherwise cross tenants.

Using a coding agent? See [Upgrading with a coding agent](/guide/upgrade-with-an-agent#to-0-18-from-0-17) for a prompt you can paste into it.

### Laravel Rust 0.4

**Impact:** High.

0.18 works with Laravel Rust 0.4 releases only. Update both together, keeping your features:

```toml
laravel-rust = { version = "0.4", features = ["database-postgres"] }
tenancy = { package = "tenancy-laravel-rust", version = "0.18" }
```

Then follow Laravel Rust's own [upgrade guide](https://github.com/laravel/rust-framework/blob/0.x/docs/upgrade.md#v040). Do the same to your tenant migrations as to your central ones, such as the validation rules that now take an array. Users who chose "remember me" sign in once more when their sessions end, as Laravel's guide says.

### `run` and `try_run` need a `Send` result

**Impact:** Low.

`Tenant::run` and `try_run` now require the future's output to be `Send`, because it's held while the tenant's [finish callbacks](#finish-callbacks-run-as-their-tenant) run. A block that returns an `Rc` or a `MutexGuard` no longer compiles: return owned data instead.

### ULID primary keys

**Impact:** Medium, for tenant models keyed by `laravel::str::Ulid`. Nothing for any other key.

Laravel Rust 0.4 writes ULIDs in lowercase where 0.3 wrote them in uppercase, so a tenant's primary key reads in lowercase from now on. Laravel's guide has you lowercase the keys you stored, in a migration. Do that for your tenants table, then for the package's own central tables, which record tenants' primary keys too:

```sql
UPDATE tenant_settings SET tenant_id = lower(tenant_id);
UPDATE tenant_resources SET tenant_id = lower(tenant_id);
```

Run the second only if you [sync resources](/guide/syncing). If a synced central model is keyed by a ULID as well, lowercase `resource_id` there too, and the column on each tenant's copy that links it back.

The package still recognizes the uppercase ULIDs it recorded before the upgrade, so these need nothing from you: each tenant's database record (`tenancy_identity`), jobs waiting in the queue, sessions, impersonation tokens, and signed URLs. `tenants:check` warns about settings and memberships still in uppercase. Some names are made from the primary key, though, and now come out in lowercase:

- **Files.** `tenancy::storage::path` gives `tenants/acme/01kc.../` now. On a disk that tells case apart, such as S3 or a Linux file system, move each tenant's folder to its lowercase name.
- **Cache and Redis.** Keys from `tenancy::cache::key` and `tenancy::redis::key`, and `Throttle` counts, start empty once.
- **Channels.** `tenancy::broadcast::channel` names change: pages open during the deploy subscribe to the new names when they reload.
- **Workflows.** A run waiting for a token made with `tenancy::workflow::token` before the deploy waits for the uppercase token, and a token made now doesn't match it, and `tenancy::workflow::find` doesn't return runs started before the deploy. Let tenants' workflow runs finish before you deploy.

### Finish callbacks run as their tenant

**Impact:** Low.

Laravel Rust 0.4 adds `laravel::context::on_finish`. A callback registered in a tenant's request, job, or `run` block runs as that tenant when that work ends, before the response is sent or `run` returns. Laravel alone would run a request's callbacks after the tenant's middleware had returned, on the central connection, and never run those registered in `run`. See [How tenants are kept apart](/guide/isolation#what-s-guaranteed).

### Unique jobs and login throttles

**Impact:** Low.

Two features new in Laravel Rust 0.4 name their locks and counts without a tenant:

- A [unique job](/guide/queues#unique-jobs)'s lock: put the tenant in `unique_id` with `tenancy::cache::key`. With the database cache store in `database` or `schema` isolation, also set `DB_CACHE_LOCK_CONNECTION` to your central connection, or the lock is never let go of.
- `auth.attempt(..).throttle(..)`: on a cache store every tenant shares, or with `rows` isolation, count attempts yourself. See [Login attempts](/guide/central#login-attempts).

### `db::transaction` outside `run`

**Impact:** Low.

`db::transaction(..)` takes its connection when it's called, not when it's awaited, in Laravel Rust 0.3 and 0.4 alike. Built outside `acme.run(..)` and awaited inside it, it runs on the connection outside, usually your central one. On SQLite, Laravel Rust 0.4 starts every transaction with `BEGIN IMMEDIATE`, so such a transaction now also holds your central database's write lock. Build it inside: `acme.run(async { db::transaction(..).await })`. See [Running code as a tenant](/guide/running-as-a-tenant).

### Deleting a tenant

**Impact:** Medium with `rows` or `schema` isolation. Low otherwise.

While `drop_database()` runs, no new work starts as that tenant: a request for it gets a `503`, a job fails and is retried, `run` panics, and `try_run` returns an error. With `rows` or `schema` isolation, the drop now also waits for every piece of the tenant's work to end, within `TENANCY_DROP_WAIT`, and is refused from the tenant's own work, such as a "delete my account" route on the tenant's domain. Delete tenants from central work: a central request, a job without `TenantAware`, or a command. See [Creating and dropping](/guide/tenants#creating-and-dropping).

### Isolated commands in `tenants:run`

**Impact:** Low.

A command marked `isolated` that you run with [`tenants:run`](/guide/commands#tenants-run) now takes its lock for each tenant apart, so a run still going for one tenant skips only that tenant.

## To 0.17 from 0.16

Using a coding agent? See [Upgrading with a coding agent](/guide/upgrade-with-an-agent#to-0-17-from-0-16) for a prompt you can paste into it.

### Record whose each database is

**Impact:** High.

Each tenant's database now records which tenant it belongs to, and a tenant whose database doesn't say runs nowhere: `run`, `tenants:migrate`, and `drop_database()` refuse it with an error naming `tenants:adopt`. Databases made by earlier versions don't say yet. After you deploy 0.17, and before tenants take traffic, run:

```shell
laravel tenants:adopt --force
```

It records each tenant's existing database as its own. Run it only once you're sure each tenant's database is really its own: one that a deleted tenant left behind under the same key would be adopted too. See [Whose database it is](/guide/tenants#whose-database-it-is). New tenants need nothing: `create_database()` records it.

### A role for each tenant on PostgreSQL

**Impact:** Low.

`TENANCY_DATABASE_USERS` now works on PostgreSQL 15 or later too, with `database` isolation: each tenant's connection signs in as a role of its own. It's off by default. An application that turned it on with PostgreSQL in 0.16 failed to boot; it now boots. Before you turn it on, check that your application's role owns each tenant's database, and that no role but yours may create in the `public` schema of your central database: `create_database()` refuses otherwise. See [A role for each tenant on PostgreSQL](/guide/isolation-modes#a-role-for-each-tenant-on-postgresql).

### Tenant connections kept from a tenant's work

**Impact:** Low.

A query on a tenant's connection that doesn't come from that tenant's work is now refused with an error: a connection handle or model kept from one tenant's request and used by another, by central work, or by a raw `tokio::spawn` task. Run that work as the tenant with `run`. See [How tenants are kept apart](/guide/isolation).

The application also refuses to boot if one of your own database connections has a name that starts with `tenant_` and contains `#`, the names the package gives tenants' connections. Rename it.

### SQLite `ATTACH` on a tenant's connection

**Impact:** Low.

On SQLite, a tenant's connection now refuses `ATTACH`, `DETACH`, and `VACUUM INTO`, which reach other database files. If tenant work attached another file on purpose, read that data through its own connection instead. See [How tenants are kept apart](/guide/isolation).

### Impersonation redirects and stored tokens

**Impact:** Low.

An impersonation token now only sends its bearer to a path on the tenant's domain. `token(&tenant, user_id, "https://...")`, or a path that starts with `//`, now returns an error: pass a path such as `/dashboard`. The tokens table now keeps a hash of each token instead of the token, with no change to the table. Tokens made before you deploy, which live a minute, stop working. See [User impersonation](/guide/impersonation).

### The `_tenant` query parameter

**Impact:** Low.

[Signed URLs for one tenant](/guide/files-and-urls#signed-urls-for-one-tenant) name their tenant in a `_tenant` query parameter. A request to a tenant that carries `_tenant` naming any other tenant now gets a `403`. So does a request on a central domain that carries `_tenant` and reaches no tenant: a route that identifies tenants by header, or any central route that doesn't identify one by path. If your own URLs use a parameter called `_tenant`, rename it. The application refuses to boot when `APP_SIGNED_URL_IGNORE` lists `_tenant`.

### New commands

**Impact:** Low.

The package now registers `tenants:run`, `tenants:check`, `tenants:close`, `tenants:reopen`, and `tenants:prune`. If your application has commands with those names, rename yours. `tenants:prune` is only scheduled when you turn on [closing tenants](/guide/tenants#closing-tenants).

## To 0.16 from 0.15

0.16 adds settings you turn on when you want them, and needs no changes to most applications.

### Sessions from before 0.8

**Impact:** Low.

A tenant's session that names only the tenant's key, as sessions made before 0.8 did, is no longer taken as the tenant's. It's replaced with a new one, so anyone still signed in with a session that old signs in once more. Sessions made since 0.8 also name the tenant's primary key, and are unaffected.

### New settings in `TenancyConfig`

**Impact:** Low.

`TenancyConfig` has three new fields: `open_tenant_wait`, `schema_users`, and `central_jobs`. Code that builds a `TenancyConfig` with every field named, or takes one apart field by field, must name them too. Changing fields of the config Laravel gives you, in `with_config`, needs no change.

### Impersonation tokens

**Impact:** Low.

`tenancy::impersonation::token` now returns a `PendingToken` that makes the token when you await it, so you can name who's impersonating with `.impersonator(admin.id)`. `token(..).await?` works as before.

A `PendingToken` can be awaited (`IntoFuture`), but isn't a `Future` itself. Where you pass `token(..)` to something that wants a `Future` without awaiting it, such as `join!`, `try_join!`, or `join_all`, call `.into_future()` on it (with `use std::future::IntoFuture;`).

To name impersonators, a tokens table made with `table!` before 0.16 needs an `impersonator_id` column. See [Who's impersonating](/guide/impersonation#who-s-impersonating) for the migration. Without it, tokens that name nobody keep working.

## To 0.15 from 0.14

Using a coding agent? See [Upgrading with a coding agent](/guide/upgrade-with-an-agent#to-0-15-from-0-14) for a prompt you can paste into it.

### Laravel Rust 0.3

**Impact:** High. 0.15 works with Laravel Rust `0.3` releases only.

Upgrade your application to Laravel Rust `0.3` first, following its [upgrade guide](https://laravel.com/rust/docs/upgrading). Then change your tenant migrations the same way as your central ones: they take `&mut Transaction<'_>`, or `&Connection` when they run without a transaction.

**What to search for:** `AnyTransaction` and `AnyConnection` in `database/migrations/tenant/`.

```rust
// Before
use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {

// After
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
```

`make:tenant-migration` writes the new form.

### Deleting a tenant

**Impact:** Low.

Laravel Rust 0.3's connection pool can hand out a connection that a query was taking just as the pool closed, after `drop_database()` has stopped waiting for the tenant's work. Stop a tenant's work before you delete it, and don't give its key to a new tenant straight away. See [Isolation](/guide/isolation).

### Another tenant's session

**Impact:** Low.

A state-changing request that brings a session from another tenant, or from a central domain, is refused the way Laravel 0.3 refuses a stale CSRF token: with its `TokenMismatch` error, a `403` response and an `X-CSRF-Error: token-mismatch` header. It used to get `419`.

**What to search for:** `419` in your tests and frontend. Check for `TokenMismatch` on the server, or the `X-CSRF-Error` header in the browser, as Laravel's upgrade guide describes. An `errors.render(|_: &TokenMismatch, ..|)` handler that redirects expired Inertia forms handles these requests too.

### Throttle counts

**Impact:** Low.

`tenancy::http::Throttle` names a tenant's counts after its limits in a new way when you give it no `bucket`. Inside a tenant, those counts start again from zero once, at deploy.

### Database URLs

**Impact:** Low.

The URL tenants' connections are made from can't set `dbname`, `user`, or `password` in its query string, and a SQLite one can't set `mode=memory`. Laravel 0.3 reads these options over the database and user in the URL itself, so tenants could have connected to the database the option names, or all shared one in-memory database. Tenants' work fails with an error until you remove the option. Put the database and user in the URL itself.

## To 0.14 from 0.13

### Names carry the tenant's primary key

**Impact:** High if you keep tenant files, cache entries, or Redis keys made with the package's helpers, or broadcast on tenant channels.

`tenancy::cache::key`, `tenancy::redis::key`, `tenancy::storage::path`, `tenancy::broadcast::channel`, and `tenancy::http::Throttle` now put the tenant's primary key beside its key. A new tenant given a deleted tenant's key used to get the same names, and so read the old tenant's cache entries and files and heard on its channels. Now it starts clean.

For the `acme` tenant whose primary key is `7`:

| Helper | 0.13 | 0.14 |
| --- | --- | --- |
| `tenancy::cache::key("report")` | `tenant:acme:report` | `tenant:acme:7:report` |
| `tenancy::redis::key("visits")` | `tenant:acme:visits` | `tenant:acme:7:visits` |
| `tenancy::storage::path("logo.png")` | `tenants/acme/logo.png` | `tenants/acme/7/logo.png` |
| `tenancy::broadcast::channel("orders")` | `acme.orders` | `acme@7.orders` |
| `tenancy::http::Throttle` counts | `tenant:acme:…` | `tenant:acme:7:…` |

**What to search for:** `tenancy::storage::path`, `tenancy::cache::key`, `tenancy::redis::key`, `tenancy::broadcast::channel`, and names you build by hand in the old formats, such as `"tenants/`, `"tenant:`, and channel names in your frontend (`Echo.private(`, `useEcho(`).

What to do:

- **Files.** Move each tenant's files from `tenants/{key}/` into `tenants/{key}/{primary key}/` before you deploy, or your application won't find them. `tenancy::storage::asset` serves from the new place too. Stop writes while you move them: put the application in maintenance mode and stop its queue workers. For each row in your tenants table, first list every file under `tenants/{key}/`, then move each one to the same place under `tenants/{key}/{primary key}/`. List before you move: a tenant may already have a folder named like its primary key (`tenants/acme/7/avatar.png`, saved with `tenancy::storage::path("7/avatar.png")`), and it has to move to `tenants/acme/7/7/avatar.png` like everything else. Record each tenant you finish and skip it if the script runs again, since a second pass would nest its files once more.
- **Deleted tenants' leftovers.** Delete whatever tenants you've already deleted left under the 0.13 names: folders in `tenants/` with no tenant row, and `tenant:{key}:…` cache and Redis keys for keys no tenant has. A leftover such as `tenants/acme/7/…`, written by an old `acme` with `tenancy::storage::path("7/…")`, would read as the files of a new `acme` whose primary key is `7`.
- **Cache and Redis.** Entries under the old names are no longer read. Most caches refill on their own. Copy any Redis data you keep for good (counters, lists) to the new names, then delete the old ones.
- **Throttles.** Counts start again from zero once, at deploy.
- **Channels.** Your `{tenant}.orders` channel patterns keep working: `{tenant}` now matches `acme@7`. Update your frontend to subscribe to the new names: pass it the names `tenancy::broadcast::channel` returns, or `tenancy::broadcast::prefix()` when it builds several. `prefix()` returns `"acme@7."` inside a tenant and `""` centrally, so `` `${prefix}orders` `` matches `channel("orders")`. A page still subscribed under the old name is refused.
- **Primary keys.** These helpers, `tenancy::broadcast::prefix`, and `tenancy::workflow::token` panic for a tenant whose primary key is empty, longer than 64 characters, or holds anything but ASCII letters, digits, `-`, and `_`. `Throttle` returns an error instead, and `TenantChannel` refuses the subscription. Integers, UUIDs, and ULIDs are fine. If your primary keys mix upper and lower case, such as NanoIDs, and your files are on a disk that ignores case (macOS and Windows file systems usually do), two tenants given the same key one after the other could get the same folder: keep such keys in one case.

### Work that names a tenant without its primary key

**Impact:** Low. Only work that was queued before 0.4.0, or whose context you build by hand, is affected.

A job that carries a tenant's key (`tenancy.tenant`) without its primary key (`tenancy.tenant_id`) now fails without running under `TenantAware` and `tenancy::queue::as_tenant`. The `tenancy::workflow` helpers panic in such work instead of treating it as central. Jobs dispatched since 0.4.0 carry both.

**What to search for:** `tenancy.tenant` and `add_hidden`. Dispatch inside `tenant.run(..)` instead of writing these values yourself, and drain queues left from before 0.4.0.

### Deleting a tenant waits for its work

**Impact:** Low.

`drop_database()` now closes the tenant's connections and waits up to `TENANCY_DROP_WAIT` seconds (default `30`) for work still using them. If work still holds one after that, nothing is dropped and it returns an error. Handle the error where you delete tenants, and try again later. See [Creating and dropping](/guide/tenants#creating-and-dropping).

## To 0.13 from 0.12

**Impact:** Low. There are no API changes. Three checks got stricter, and only matter if one of these is true for you:

- **`drop_database()` checks the database first.** It, and the commands that call it (`tenants:drop`, `tenants:migrate-fresh`, `tenants:pending-clear`), fail for a database that has a table named like your central tenants table, or that exists and can't be reached for the check (PostgreSQL and SQLite). Rename the table, or drop an unreachable database yourself once you've made sure it isn't your central database.
- **A duplicate key stops a tenant at once.** When a second row with a tenant's key appears, the first tenant stops right away rather than up to a minute later. Remove the duplicate and put a unique index on the key column.
- **`TENANCY_SCHEMA_ROLES=true` checks the role too.** Every recheck also checks the tenant's role, which adds one central query per tenant each `TENANCY_CHECK_INTERVAL`.

## To 0.12 from 0.11

### Naming a tenant's database

**Impact:** Medium, and only if your tenant model implements `database`.

`Tenantable::database` now names the column that holds the tenant's database name, instead of returning the name. The package needs the name to be data so it can ask your central database whether another tenant already uses it, and refuse a tenant that would share another's database.

**What to search for:** `fn database(&self)`

```rust
// Before
impl Tenantable for Tenant {
    fn database(&self) -> Option<String> {
        self.database_name.clone()
    }
}

// After
use tenancy::Database;

impl Tenantable for Tenant {
    fn database() -> Database<Self> {
        Database::column(Tenant::database_name)
    }
}
```

If you computed the name in Rust instead of reading a column, store it in a column first. If you only added a prefix, set `TENANCY_DATABASE_PREFIX` and drop the method. See [The tenant's database](/guide/tenants#the-tenant-s-database).

### Tenant databases are checked before they are used

**Impact:** Low for most applications. Read the list to see whether one of the cases is yours.

Before a tenant's connection pool is first used, and once a minute while it stays in use, the package now checks that the tenant's database is its own. A tenant that fails a check gets an error instead of a connection. See [How tenants are kept apart](/guide/isolation).

- **A tenant database with a table named like your central tenants table is refused.** The table is how the package recognizes your central database, or a copy of it. If your tenant migrations create a table with that name (for a `Tenant` model, `tenants`), rename it, or rename your central table.
- **Two tenants with the same key are refused.** Give the key's column a unique index if it has none.
- **Two tenants whose column names the same database are refused, even on different servers.** In 0.11 nothing checked this. Give each tenant a database name of its own.
- **A tenant whose database doesn't exist, or can't be reached, fails when work starts as it.** In 0.11, it failed at its first query, so a `run` that made no queries succeeded.

`TENANCY_CHECK_INTERVAL` sets how many seconds a tenant's open pool goes between checks. The default is `60`. Set it to `0` to check every time work starts as the tenant.

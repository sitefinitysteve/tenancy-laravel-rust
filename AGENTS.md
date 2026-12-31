# Tenancy for Laravel Rust

Multi-tenancy for Laravel Rust applications: a community package inspired by Tenancy for Laravel (stancl/tenancy v4). The library crate is called `tenancy`. Its one job is to make sure **tenants never see each other's data**. Every change is judged by that first.

**Think about tenant data leaks on every change, before anything else.** A leak is the worst bug this package can have. Before you finish any change, however small, ask how it could let one tenant's work reach another tenant's data or the central database's: under concurrency, when a key is reused, when a tenant is deleted while its work is still running, across processes, in caches, sessions, files, queues and streamed responses. If it could, close the hole and add a regression test that fails without the fix. If you can't rule a leak out, say so plainly in your report.

It is not a port of stancl/tenancy. PHP handles one request at a time, so stancl can switch the application over to a tenant and switch it back. Laravel Rust runs many requests at once on the same threads, so here tenancy is a *scope*. A piece of work (a request, a job, a `run` block) is bound to one tenant for its whole life. Running as another tenant starts a separate piece of work. It never switches the current one. Don't bring in PHP-style "switch the global connection" designs.

## Layout

| Path | What it is |
| --- | --- |
| `src/` | The package. `lib.rs` sets the public surface. |
| `src/scope.rs` | Binding a context to a tenant (`enter`, `bind`, `central`, `key`). The heart of the isolation guarantees. |
| `src/tenancy.rs` | `Tenancy`: per-tenant connections and pools, name validation, the pool budget, isolation modes. |
| `src/database.rs` | Creating, migrating and dropping tenant databases and schemas. |
| `src/mixed.rs` | Per-tenant PostgreSQL schemas and databases, the guarded central column and target locks. Tests in `tests/mixed.rs`. |
| `src/rows.rs` | Shared-table isolation with PostgreSQL row-level security (`belongs_to_tenant`). |
| `src/http.rs` | Tenant identification middleware (domain, subdomain, path, header) and session scoping. |
| `src/queue.rs` | `TenantAware` jobs. |
| `src/provisioning.rs` | Resumable provisioning: the recipe workflow, the `tenant_provisions` table, and the gate that keeps an unready tenant closed (`admit`). Tests in `tests/provisioning.rs`, including crash tests that kill a worker process. |
| `src/lifecycle.rs`, `src/lifecycle/` | The lifecycle outbox that delivers `TenantReady` and `TenantDeprovisioned` at least once, and resumable teardowns (`deprovision`, `tenants:prune`) with the gate that keeps a torn-down tenant closed. Tests in `tests/lifecycle.rs` and `tests/deprovisioning.rs`. |
| `src/cache.rs`, `src/cache/` | The tenant cache stores (`tenant-memory`, `tenant-database`, `tenant-redis` behind the `redis` feature), `TenantStore`, and `tenancy::cache::key`. Tests in `tests/cache.rs`. |
| `src/storage.rs` | Tenant-prefixed storage paths. |
| `src/impersonation.rs` | Single-use impersonation tokens. |
| `src/commands.rs` | The `tenants:*`, `provisioning:*` and `make:tenant-migration` console commands. They're auto-discovered. |
| `src/commands/rollout.rs` | Saved migration plans, local locks, progress and retry rules. Tests in `tests/rollouts.rs`. |
| `src/events/operations.rs` | Best-effort notifications and structured logs for commands, disk scans and rollouts. |
| `src/config.rs` | `TenancyConfig`. Every setting comes from a `TENANCY_*` env var. |
| `src/framework.rs` | **The only file allowed to touch Laravel internals.** See below. |
| `src/testing/` | Helpers the package ships for *applications'* tests (tenant databases of their own, `for_tenant`). |
| `tests/` | The package's integration tests. `tests/common/mod.rs` builds the test app. |
| `docs/` | The VitePress docs site, published to GitHub Pages on every push to `main` that touches `docs/`. |

## Commands

Run these from the repository root:

```shell
cargo test                                   # SQLite, no server needed
cargo clippy --all-targets
cargo fmt

# The same suite on PostgreSQL or MySQL: set a server URL with no database name
TENANCY_TEST_SERVER=postgres://postgres@127.0.0.1:5432 cargo test

# A schema for each tenant instead of a database (PostgreSQL only)
TENANCY_TEST_SERVER=postgres://postgres@127.0.0.1:5432 TENANCY_TEST_ISOLATION=schema cargo test

# Shared tables with row-level security. Use an ordinary role, NOT a superuser:
# superusers bypass row-level security, so the tests would pass while proving nothing.
TENANCY_TEST_ROWS_SERVER=postgres://app:password@127.0.0.1:5432 cargo test --test rows

# The cache tests on the other tenant stores (Redis on 127.0.0.1:6379 for tenant-redis)
TENANCY_TEST_CACHE=tenant-database cargo test --test cache
TENANCY_TEST_CACHE=tenant-redis cargo test --features redis --test cache
cargo clippy --all-targets --features redis
```

Plain `cargo test` covers SQLite only. If your change touches connections, schemas, SQL, migrations or queues, run the PostgreSQL and MySQL variants too, or say clearly that you didn't. If it touches the cache, run the cache tests on all three tenant stores.

To release, write the notes in `releases/v0.7.0.md` and commit them, then run `scripts/release 0.7.0` on a clean, up-to-date `main`. It bumps the version, runs the checks, commits and pushes, waits for CI to pass, tags the release, releases it on GitHub with the notes, and asks before publishing to crates.io. Only release when asked.

When the user requests a release, including a framework upgrade with release notes for publication, carry that instruction through the whole release unless they ask for a draft or a pause. Commit and push the tested changes and notes, run the release script, wait for CI, answer the crates.io prompt with `y`, and verify the GitHub notes and registry version. Do not ask again for the same approval. Resolve routine issues yourself and ask if a problem needs the user's decision.

Every version gets a GitHub Release, with notes written by hand for the people who use the package, never a list of commits. Keep them concise and focused on what changed for users; leave out internal reasoning, implementation blow-by-blows, and review process details. Follow the earlier releases: a short opening that says what the release is about, then sections such as **Leaks closed**, **Fixed**, **New**, **Breaking changes** (each with what to do), **How it was checked**, and **Not here yet**, with links to the docs.

To work on the docs, run `npm install && npm run dev` inside `docs/`. Toolchain: Rust 1.99+ and edition 2024. No custom lint or rustfmt config exists, so stock `clippy` and `rustfmt` apply. Leave clippy clean, and put an `#[allow(...)]` with a reason only where a lint is genuinely wrong.

## Rules that protect isolation

1. **Fail closed. Never fall back to the central database.** Work with no tenant context panics or aborts. It never quietly runs against central data or an unprefixed name. `cache::key` and `storage::path` panic outside a context. `tenancy::key()` and `Tenant::current()` answer `None`. Shared-table policies match no rows when no tenant is set. Keep it that way.
2. **Every isolation fix ships with a regression test** that fails without the fix. That's how this project works: see commits like "Close the tenant leaks an audit found, and add a regression test for each".
3. **Tests must be able to catch a leak.** The central test database has a `projects` table on purpose, with the same name as the tenants' table (`tests/database/migrations/2026_01_01_000000_create_tenants_table.rs`). A query that strays to central then finds rows and fails the test. Don't "fix" this by removing the table or by asserting on errors.
4. **No tenant may reach central or system data.** Name validation in `src/tenancy.rs` refuses the central database (however its URL is spelled), system databases, `public` and other system schemas, and over-long or malformed keys. New ways to name a database, schema, role or connection need the same checks.
5. **Queues live in the central database.** `TenantAware` carries the tenant's key *and* primary key, so a job never runs as a later tenant that reused the key. Don't weaken that check.
6. **Identification is not authorization.** The header identifies a tenant only on `api` routes. Don't widen that.
7. **`src/framework.rs` is the only file that may use `laravel_internals` (the `laravel-rust-database` crate) or Laravel's `__`-prefixed items.** Keeping it to one file is what lets `Cargo.toml` accept every `0.7` release (`>=0.7.0, <0.8`), so a Laravel Rust patch release needs no release here. CI runs every job on `0.7.0` and on the newest release, and runs daily so a new release is tested even when nothing here changed. If a new patch release fails CI, fix `src/framework.rs` (or lower the upper bound) and release promptly. Supporting `0.8` is a deliberate change: check that file, read the framework's `docs/upgrade.md`, run the full matrix, and move the range. Every minor release before 1.0 can break the public API, so never widen the range past the next minor.

`docs/guide/isolation.md` lists every guarantee and what's left to the application, and `tests/isolation.rs` has a test for each (`tests/mixed.rs` for mixed PostgreSQL isolation, `tests/sync.rs` for synced resources, `tests/provisioning.rs` for provisioning, `tests/deprovisioning.rs` for teardowns). If you add, change or remove a guarantee, update both.

## Writing tests

- Use `#[laravel::test(app = common::create)]` and the helpers in `tests/common/mod.rs` (`create`, `configure_with`, `configure_refreshed`). Look at a sibling test before you write a new one.
- The test `Tenant` model gets special behavior from its fields. A `database` sets its database name (the model uses `Database::column`), `Down` puts the tenant in maintenance, `Pending` makes it pending, a `slug` of `remote` gives it its own server, and `<slug>.test` is its domain. Reuse these. Don't invent parallel fixtures.
- A test that only makes sense in one mode returns early when the mode doesn't match. Check `TENANCY_TEST_ISOLATION` like the existing ones in `tests/isolation.rs` do. `tests/rows.rs` is self-contained, with its own app and migrations under `tests/database/rows*`. `tests/text_keys.rs` is too, with a tenant model whose primary key is text, for names that must differ in any case.
- Name tests as plain sentences about behavior: `a_spawned_task_keeps_its_tenant`, `no_tenant_can_be_given_the_central_database`.
- Test behavior through the public API and real HTTP requests or jobs. Don't test Laravel Rust itself.

## Code style

- Return `laravel::Result` and use `laravel::abort*` for request-facing errors. Panic only on programmer or boot mistakes, such as no context, the provider not registered, or a bad key passed to `run` (`try_run` is the fallible version). Validate configuration eagerly in `TenancyServiceProvider::boot`.
- No `unsafe`. No `.unwrap()` in `src/` outside tests. Recover poisoned mutexes with `PoisonError::into_inner` like the existing code does.
- Keep the public surface small. `lib.rs` re-exports deliberately, and most modules are private. Mark pure functions and builders `#[must_use]`.
- New settings go in `TenancyConfig` with a `TENANCY_*` env var, a default, and a doc comment, and get documented in the docs.
- Comments explain *why*, in plain sentences. Doc comments say what something does for the caller.
- Match the backend behavior that's already there. `schema` and `rows` isolation are PostgreSQL-only. Schema DDL uses its own single-connection pool, so it never joins a caller's transaction.

## Docs live alongside the code

A change that a user would notice isn't finished until the docs say so. Each module has a guide page: `http.rs` maps to `identification.md`, `queue.rs` to `queues.md`, `commands.rs` to `commands.md`, and so on. Also:

- `docs/guide/feature-parity.md` and `docs/guide/coming-from-stancl.md` track every stancl/tenancy v4 feature. Update them whenever a feature lands, changes or is dropped.
- New pages go in the sidebar in `docs/.vitepress/config.ts`.
- The README's comparison table must match `docs/guide/feature-parity.md` row for row, and `CONTRIBUTING.md` should stay true.

Write docs the way the existing pages are written: short, plain sentences, second person, concrete examples, no marketing.

## Working in this repo (agents)

- Don't guess. Look up config keys, env vars, Laravel Rust APIs and file paths in the code, in `Cargo.toml`, or in the installed framework's docs. Never guess from Laravel PHP or other Rust frameworks. If you can't verify something, say so.
- Don't create branches. Don't commit or push unless asked. When you do commit, write the message as plain sentences that say what changed and why, like the existing history ("Limit how many tenants keep a connection pool, add try_run, ...").
- Report what you ran honestly: which backends the tests ran on, what failed, and what you skipped.
- Don't commit `.env` files or database files. `Cargo.lock` is not committed, because this is a library.

## Skills

Load the relevant skill under `.agents/skills/` when working on these areas:

- `taylor-review`: Reviews a new or changed feature as if Taylor Otwell had built this crate as a first-party Laravel Rust package. Run it after adding or changing a feature or public API, and before a release.

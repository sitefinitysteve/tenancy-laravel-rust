# Upgrading with a coding agent

This page is for applications upgrading `tenancy-laravel-rust` from `0.14` to `0.15` (and moving to Laravel Rust `0.3`). Copy the prompt below and paste it into your coding agent at the root of your application.

If you prefer to apply the changes yourself, or want the full details for each change, see the [upgrade guide](/guide/upgrade).

```text
Upgrade this application from tenancy-laravel-rust 0.14 to 0.15 and Laravel Rust 0.3. Follow these steps in order. Never run data migrations against production databases or production storage, never edit secrets in .env files, and never print secrets or credentials. See https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade for full details.

0. Find the current versions.
   Read the tenancy-laravel-rust and laravel-rust versions in Cargo.toml and Cargo.lock.
   - If tenancy-laravel-rust is older than 0.14, stop here. Apply the earlier sections of https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/upgrade in order first (0.14's own coding-agent steps are in the v0.14.0 GitHub release notes at https://github.com/sitefinitysteve/tenancy-laravel-rust/releases/tag/v0.14.0), and ask the human before going further. Never run data migrations against production.
   - If tenancy-laravel-rust is 0.14, continue with step 1.

1. Upgrade to Laravel Rust 0.3 first, and bump tenancy to 0.15.
   tenancy-laravel-rust 0.15 works with Laravel Rust 0.3 releases only, so the application must be on Laravel Rust 0.3 first.
   - In Cargo.toml, update laravel-rust to "0.3" (keeping its existing features) and update tenancy-laravel-rust to "0.15" (typically `tenancy = { package = "tenancy-laravel-rust", version = "0.15" }`), then update the lockfile (for example `cargo update -p laravel-rust -p tenancy-laravel-rust`).
   - Follow Laravel Rust's own upgrade guide for the framework changes: read docs/upgrade.md bundled with the installed laravel-rust crate (also at https://laravel.com/rust/docs/upgrade) and apply every applicable step, including updating central migrations in database/migrations/.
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

7. Verify and report back.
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

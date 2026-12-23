# Contributing

## What you need

- **Rust 1.99 or newer.** The package sets it as `rust-version`.
- **Node.js** 22.18+, 24.11+, or 26+, for the docs site.
- **PostgreSQL and MySQL**, optional. Plain `cargo test` uses SQLite and needs no server.

## Testing the package

From the repository root:

```shell
cargo test
```

`tests/docs.rs` checks the docs too: every test `docs/guide/proof.md` names must exist, and the README's comparison table must match `docs/guide/feature-parity.md` row for row, with only the links' root changed.

The tests use SQLite files in temporary directories, so you don't need a database server. To run them against PostgreSQL or MySQL, set `TENANCY_TEST_SERVER` to a server URL with no database name. Each test creates and cleans up its own databases there:

```shell
TENANCY_TEST_SERVER=postgres://postgres@127.0.0.1:5432 cargo test

# The same tests with a schema for each tenant instead of a database (PostgreSQL only)
TENANCY_TEST_SERVER=postgres://postgres@127.0.0.1:5432 TENANCY_TEST_ISOLATION=schema cargo test

# Both PostgreSQL layouts together. Omit TENANCY_TEST_REMOTE_SERVER to use one server.
TENANCY_TEST_SERVER=postgres://postgres@127.0.0.1:5432 TENANCY_TEST_REMOTE_SERVER=postgres://postgres@127.0.0.1:5433 cargo test --test mixed
```

The shared-table tests in `tests/rows.rs` only run when `TENANCY_TEST_ROWS_SERVER` is set to a PostgreSQL URL. Use an ordinary role, not a superuser, because superusers skip row-level security:

```shell
TENANCY_TEST_ROWS_SERVER=postgres://app:password@127.0.0.1:5432 cargo test --test rows
```

The cache tests in `tests/cache.rs` run on `tenant-memory` by default. Set `TENANCY_TEST_CACHE` to run them on another tenant store. `tenant-redis` needs the `redis` feature and Redis on `127.0.0.1:6379`, and its tests use keys of their own, so a Redis you share with other projects is fine:

```shell
TENANCY_TEST_CACHE=tenant-database cargo test --test cache
TENANCY_TEST_CACHE=tenant-redis cargo test --features redis --test cache
```

Run `scripts/test-worker` with Docker to exercise strict Redis workers and scheduler locks. It starts disposable PostgreSQL 18 and Redis servers on local ports and removes both on exit. The tests use schema isolation, login roles, database sessions and Laravel's database cache. They reproduce the stock warning, then run a separate application with the [optional queue component](compat/README.md), both configured and unconfigured. Recheck that diff on every Laravel upgrade. Keep the worker tests when core takes over.

Run `cargo clippy --all-targets`, `cargo clippy --all-targets --features redis` and `cargo fmt` before you open a pull request.

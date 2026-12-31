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

Run both `cargo test --doc` and `cargo test --features redis --doc` when editing examples. The `no_run` examples compile against the package with small application types under `tests/examples`. The integration suites exercise runtime behavior. Keep process helpers inside their parent tests so ordinary test runs exercise the parent and only the child process runs the worker branch.

`tests/docs.rs` checks the docs too: every test `docs/guide/proof.md` names must exist, and the README's comparison table must match `docs/guide/feature-parity.md` row for row, with only the links' root changed.

The tests use SQLite files in temporary directories, so you don't need a database server. To run them against PostgreSQL or MySQL, set `TENANCY_TEST_SERVER` to a server URL with no database name. Each test creates and cleans up its own databases there:

```shell
TENANCY_TEST_SERVER=postgres://postgres@127.0.0.1:5432 cargo test

# The same tests with a schema for each tenant instead of a database (PostgreSQL only)
TENANCY_TEST_SERVER=postgres://postgres@127.0.0.1:5432 TENANCY_TEST_ISOLATION=schema cargo test

# Both PostgreSQL layouts together. Omit TENANCY_TEST_REMOTE_SERVER to use one server.
TENANCY_TEST_SERVER=postgres://postgres@127.0.0.1:5432 TENANCY_TEST_REMOTE_SERVER=postgres://postgres@127.0.0.1:5433 cargo test --test mixed
```

On machines with many cores, several load tests can exhaust PostgreSQL's default connection limit together. If you see `sorry, too many clients already`, give the disposable server more connections or run `cargo test --test load -- --test-threads=2`. Each load test still runs its own concurrent work.

The shared-table tests in `tests/rows.rs` only run when `TENANCY_TEST_ROWS_SERVER` is set to a PostgreSQL URL. Use an ordinary role, not a superuser, because superusers skip row-level security:

```shell
TENANCY_TEST_ROWS_SERVER=postgres://app:password@127.0.0.1:5432 cargo test --test rows
```

The cache tests in `tests/cache.rs` run on `tenant-memory` by default. Set `TENANCY_TEST_CACHE` to run them on another tenant store. `tenant-redis` needs the `redis` feature and defaults to Redis on `127.0.0.1:6379`. Use a disposable server. Set `TENANCY_TEST_REDIS` to its URL or `TENANCY_TEST_REDIS_CLUSTER` to a cluster seed URL.

```shell
TENANCY_TEST_CACHE=tenant-database cargo test --test cache
TENANCY_TEST_CACHE=tenant-redis cargo test --features redis --test cache
```

When changing isolation rules, check the [Lean models and their assumptions](proofs/README.md). Run `scripts/test-proofs` with Lean installed and `cargo test lean_model` to compare the generated cases with Rust. Set `TENANCY_TEST_ROWS_SERVER` as above for the PostgreSQL policy checks. Lean is only needed to check the models.

Run `scripts/test-worker` with Docker to exercise strict Redis workers and scheduler locks. It starts disposable PostgreSQL 18 and Redis servers on local ports and removes both on exit. The tests use schema isolation, login roles, database sessions and Laravel's database cache. They reproduce the stock warning, then run a separate application with the [optional queue component](compat/README.md), both configured and unconfigured. Recheck that diff on every Laravel upgrade. Keep the worker tests when core takes over.

Run `cargo clippy --all-targets`, `cargo clippy --all-targets --features redis` and `cargo fmt` before you open a pull request.

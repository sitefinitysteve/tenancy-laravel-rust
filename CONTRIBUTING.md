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

These tests use SQLite files in temporary directories, so you don't need a database server. To run them against PostgreSQL or MySQL, set `TENANCY_TEST_SERVER` to a server URL with no database name. Each test creates and cleans up its own databases there:

```shell
TENANCY_TEST_SERVER=postgres://postgres@127.0.0.1:5432 cargo test

# The same tests with a schema for each tenant instead of a database (PostgreSQL only)
TENANCY_TEST_SERVER=postgres://postgres@127.0.0.1:5432 TENANCY_TEST_ISOLATION=schema cargo test
```

The shared-table tests in `tests/rows.rs` only run when `TENANCY_TEST_ROWS_SERVER` is set to a PostgreSQL URL. Use an ordinary role, not a superuser, because superusers skip row-level security:

```shell
TENANCY_TEST_ROWS_SERVER=postgres://app:password@127.0.0.1:5432 cargo test --test rows
```

Run `cargo clippy --all-targets` and `cargo fmt` before you open a pull request.

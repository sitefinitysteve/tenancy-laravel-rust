# Contributing

## What you need

- **Rust 1.99 or newer.** Both the package and the example app set it as `rust-version`.
- **Node.js** 22.18+, 24.11+, or 26+, for the example app's frontend and the docs site.
- **PostgreSQL**, for the example app. Its database user must be allowed to create databases, because every tenant gets its own database and the tests make copies of the central one. The default `postgres` superuser is fine.
- **The [Laravel CLI](https://laravel.com/rust/docs/installation)**, optional. Without it, use `cargo run -- <command>` from `example-app/` wherever this section says `laravel <command>`.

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

## Running the example app

The example app uses the package straight from this checkout (`path = ".."` in its `Cargo.toml`), so your changes to `src/` show up the next time it builds.

1. Install the frontend dependencies and create your `.env`:

   ```shell
   cd example-app
   npm install
   cp .env.example .env
   laravel key:generate
   ```

2. Check `DATABASE_URL` in `.env`. It defaults to `postgres://postgres@127.0.0.1/laravel`.

3. Create the central tables and seed the demo data:

   ```shell
   laravel migrate --seed
   ```

   If the `laravel` database doesn't exist yet, `migrate` offers to create it. The seeder creates three tenants (`acme`, `globex` and `initech`), creates each one's database with its projects, and adds three users, each attached to the tenants they belong to, and an admin.

4. Start the app, a queue worker and Vite together:

   ```shell
   laravel dev
   ```

   Without the Laravel CLI, `npm run dev` starts the same three processes. The app rebuilds and restarts when you change its Rust code or `.env`. The queue worker matters: it runs the exports, and it brings each tenant's copy of a user up to date after the user changes.

5. Open `http://127.0.0.1:8000` and log in:

   | Email | Password | Tenants |
   | --- | --- | --- |
   | `test@example.com` | `password` | Acme and Globex. Switch between them with the picker in the sidebar. |
   | `peter@example.com` | `password` | Initech only. |
   | `ada@example.com` | `password` | Acme only. |
   | `admin@example.com` | `password` | None. An admin, who can sign in as any tenant's member from **Support**. |

6. Try what the package does:

   - **Compare tenants.** Switch between Acme and Globex. Each dashboard names the database it read, and shows only that tenant's projects and team.
   - **Change who you are.** In Settings, rename yourself. Acme's and Globex's teams show the new name once the worker has run, and Initech's team is untouched. The role next to your name is each tenant's own.
   - **Create a workspace.** Choose **New workspace** in the picker. Try the address `admin` or `settings` first: both are refused. A valid one gets a database of its own, with you as its owner.
   - **Build workspaces ahead of time.** Run `laravel tenants:pending-create --count 3`, then create a workspace. It takes one of the three, so no database is built while you wait. Its dashboard names a database such as `workspace_k3x9…`: the name kept in the tenant's `database` column, which stays put when the tenant gets your address.
   - **Export.** Choose **Export to CSV** on a dashboard, then reload. The file was written by a queued job, as that tenant, to a folder of that tenant's own under `storage/app/private/tenants/<tenant>/`.
   - **Sign in as someone.** Log in as `admin@example.com` and open **Support**. Each **Sign in as** button makes a single-use token that only that tenant accepts.
   - **Close a tenant.** Run `laravel tenants:down --tenant globex`. Globex answers `503` and Acme carries on. `laravel tenants:up --tenant globex` opens it again.

To start over, run `laravel tenants:migrate-fresh`, then `laravel migrate:fresh --seed`. The first empties each tenant's database while the tenants are still listed in the central database, and the second rebuilds the central database and seeds everything again. `laravel tenants:list` shows each tenant and its database.

If you set up the example app before it had members, its old tenant databases (`tenant_acme`, `tenant_globex`, `tenant_initech`) have no `members` table. Drop them, then run `laravel migrate:fresh --seed`.

## Testing the example app

```shell
cd example-app
cargo test
```

The tests read `DATABASE_URL` from `.env`, so do step 2 above first. Each test gets a numbered copy of that database, such as `laravel_1`, and its own tenant databases. Nothing needs cleaning up afterwards. `npm run types:check` and `npm run check` check the frontend.

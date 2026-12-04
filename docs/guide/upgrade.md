# Upgrading to 0.11 from 0.10

Version `0.11` adds support for Laravel Rust `0.2` and reshapes the package's API to match Laravel Rust's own conventions. Apps still on Laravel Rust `0.1` stay on `0.10`.

Work through each section below in order.

## Dependency and tenant migrations

**Impact:** High

Update both `laravel-rust` (`0.2`) and `tenancy-laravel-rust` (`0.11`) in `Cargo.toml`, and follow [Laravel Rust's 0.2 upgrade guide](https://github.com/laravel/rust-framework/blob/0.x/docs/upgrade.md#v0-2-0) first.

Laravel Rust `0.2` moved `laravel::db::migrations!` to a module-level declaration. Declare your tenant migrations at module level and pass the generated function to `.migrations(..)` on `TenancyServiceProvider`:

**What to search for:** `tenancy-laravel-rust`, `migrations!(`

```toml
# Cargo.toml
[dependencies]
tenancy = { package = "tenancy-laravel-rust", version = "0.11" }
```

```rust
// Before (src/app.rs)
providers.add(
    TenancyServiceProvider::<Tenant>::new()
        .migrations(laravel::db::migrations!("database/migrations/tenant")),
);
```

```rust
// After (src/app.rs)
laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant");

providers.add(
    TenancyServiceProvider::<Tenant>::new()
        .migrations(tenant_migrations()),
);
```

## `Tenantable` split into opt-in traits and `TenantOperations`

**Impact:** High

`Tenantable` is now split the way Laravel Rust splits model capabilities into opt-in traits:

- `Tenantable` keeps only what identifies and locates a tenant: `tenant_key`, `database`, `database_server`, `domain`, and `find_by_domain`.
- Operations (`run`, `try_run`, `create_database`, `migrate`, `drop_database`, `url`, `current`, `pull_pending`) moved to `TenantOperations`, which is blanket-implemented for every `Tenantable`. Bring them into scope with `use tenancy::prelude::*;` (which exports `TenantOperations as _` and `Current`).
- Maintenance mode moved to a separate `MaintenanceMode` trait (`is_down_for_maintenance`, `put_down_for_maintenance`, `bring_up_from_maintenance`), enabled with `.maintenance_mode()` on `TenancyServiceProvider`.
- Pending tenants moved to a separate `HasPending` trait (`is_pending`, `create_pending`, `claim_pending`, and optional `only_pending`), enabled with `.pending_tenants()` on `TenancyServiceProvider`.

Without `.maintenance_mode()` or `.pending_tenants()` on the provider, `tenants:down`, `tenants:up`, `tenants:pending-create`, `tenants:pending-clear`, and `Tenant::pull_pending()` return an error telling you which provider method to add.

**What to search for:** `use tenancy::Tenantable`, `is_down_for_maintenance`, `put_down_for_maintenance`, `bring_up_from_maintenance`, `is_pending`, `create_pending`, `claim_pending`, `only_pending`

Where you call tenant operations (`run`, `create_database`, `migrate`, `drop_database`, `url`, `current`, `pull_pending`), import the prelude:

```rust
// Before
use tenancy::Tenantable;

acme.create_database().await?;
let count = acme.run(async { Project::query().count().await }).await?;
```

```rust
// After
use tenancy::prelude::*;

acme.create_database().await?;
let count = acme.run(async { Project::query().count().await }).await?;
```

If your model implements maintenance mode or pending tenants, move those methods into their own trait blocks and opt in on `TenancyServiceProvider`:

```rust
// Before
impl Tenantable for Tenant {
    fn is_down_for_maintenance(&self) -> bool {
        self.down_since.is_some()
    }

    async fn put_down_for_maintenance(&mut self) -> laravel::Result<()> {
        update!(self { down_since: Some(Timestamp::now()) }).await
    }

    async fn bring_up_from_maintenance(&mut self) -> laravel::Result<()> {
        update!(self { down_since: None }).await
    }

    fn is_pending(&self) -> bool {
        self.pending_since.is_some()
    }

    async fn create_pending() -> laravel::Result<Self> { /* .. */ }
    async fn claim_pending(&mut self) -> laravel::Result<bool> { /* .. */ }
    async fn only_pending() -> laravel::Result<Vec<Self>> { /* .. */ }
}
```

```rust
// After
use tenancy::{HasPending, MaintenanceMode, Tenantable};

impl Tenantable for Tenant {}

impl MaintenanceMode for Tenant {
    fn is_down_for_maintenance(&self) -> bool {
        self.down_since.is_some()
    }

    async fn put_down_for_maintenance(&mut self) -> laravel::Result<()> {
        update!(self { down_since: Some(Timestamp::now()) }).await
    }

    async fn bring_up_from_maintenance(&mut self) -> laravel::Result<()> {
        update!(self { down_since: None }).await
    }
}

impl HasPending for Tenant {
    fn is_pending(&self) -> bool {
        self.pending_since.is_some()
    }

    async fn create_pending() -> laravel::Result<Self> { /* .. */ }
    async fn claim_pending(&mut self) -> laravel::Result<bool> { /* .. */ }
    async fn only_pending() -> laravel::Result<Vec<Self>> { /* .. */ }
}
```

```rust
// src/app.rs
providers.add(
    TenancyServiceProvider::<Tenant>::new()
        .migrations(tenant_migrations())
        .maintenance_mode()
        .pending_tenants(),
);
```

## Root re-exports trimmed

**Impact:** High

Four items were removed from the crate root so each lives in its module (or in `tenancy::prelude::*`):

| `0.10` | `0.11` |
| --- | --- |
| `tenancy::Current` | `tenancy::http::Current` or `tenancy::prelude::*` |
| `tenancy::belongs_to_tenant` | `tenancy::rows::belongs_to_tenant` |
| `tenancy::resync` | `tenancy::sync::resync` |
| `tenancy::Tenancy` | Removed (internal) |

**What to search for:** `tenancy::Current`, `tenancy::belongs_to_tenant`, `tenancy::resync`, `tenancy::Tenancy`

```rust
// Before
use tenancy::Current;
tenancy::belongs_to_tenant(tx, "projects").await?;
tenancy::resync(User::query().filter(User::id.is_in([3, 7]))).await?;
```

```rust
// After
use tenancy::prelude::*;   // or: use tenancy::http::Current;
tenancy::rows::belongs_to_tenant(tx, "projects").await?;
tenancy::sync::resync(User::query().filter(User::id.is_in([3, 7]))).await?;
```

## `TenantAware::run` replaced by `tenancy::queue::as_tenant`

**Impact:** Medium

The helper for running a job's `failed` hook, chain/batch callback, or workflow step as its tenant is now the free function `tenancy::queue::as_tenant`. The `TenantAware` job middleware itself is unchanged.

**What to search for:** `TenantAware::run`

```rust
// Before
async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
    TenantAware::run(async {
        Export::find_or_fail(self.export_id).await?.mark_failed().await
    })
    .await
}
```

```rust
// After
async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
    tenancy::queue::as_tenant(async {
        Export::find_or_fail(self.export_id).await?.mark_failed().await
    })
    .await
}
```

## Impersonation table, column, and `Impersonation` methods

**Impact:** Medium

Three changes apply if you use [user impersonation](/guide/impersonation):

1. The migration macro is renamed from `tenancy::impersonation::tables!()` to `tenancy::impersonation::table!()`.
2. The `tenant_impersonation_tokens` table needs a new `tenant_id varchar(191) NOT NULL` column so tokens record the tenant's primary key and cannot outlive a deleted tenant. Add a central migration to existing applications. Because unredeemed tokens expire after a minute, an empty default is safe (tokens with an empty `tenant_id` are refused).
3. `Impersonation`'s fields are now private. Call `impersonation.user_id::<i64>()?` (which returns `403` if parsing fails), `impersonation.redirect()`, or `impersonation.redirect_url()`.

**What to search for:** `impersonation::tables!`, `impersonation::redeem`, `.user_id`, `.redirect_url`

```rust
// Before (migration)
tenancy::impersonation::tables!();
```

```rust
// After (new apps)
tenancy::impersonation::table!();
```

```rust
// Migration for existing apps:
// database/migrations/2026_12_03_000000_add_tenant_id_to_tenant_impersonation_tokens.rs
use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query(
        "ALTER TABLE tenant_impersonation_tokens ADD COLUMN tenant_id varchar(191) NOT NULL DEFAULT ''",
    )
    .statement()
    .await
    .map(drop)
}
```

```rust
// Before (route handler)
let impersonation = tenancy::impersonation::redeem(&token).await?;
let id: i64 = impersonation.user_id.parse().map_err(|_| laravel::abort(403))?;
let user = User::find_or_fail(id).await?;
auth.login(&user).await?;

Ok(Redirect::to(impersonation.redirect_url))
```

```rust
// After (route handler)
let impersonation = tenancy::impersonation::redeem(&token).await?;
let user = User::find_or_fail(impersonation.user_id::<i64>()?).await?;
auth.login(&user).await?;

Ok(impersonation.redirect())
```

## Shared-table `unique` and `foreign` builders

**Impact:** Medium

If you use `TENANCY_ISOLATION=rows`:

- `tenancy::rows::unique` now accepts `impl IntoColumns` (a single column name like `"email"`, or an array like `["team_id", "user_id"]`, matching Laravel's schema builder) instead of `&[&str]`.
- `tenancy::rows::foreign_key(tx, table, column, parent)` is replaced by the `tenancy::rows::foreign(tx, table, column).on(parent)` builder, which supports `.cascade_on_delete()`, `.null_on_delete()` (PostgreSQL 15+, emitting `ON DELETE SET NULL (column)` so `tenant_id` stays intact), `.restrict_on_delete()`, and `.no_action_on_delete()`.

**What to search for:** `rows::foreign_key`, `rows::unique`

```rust
// Before
tenancy::belongs_to_tenant(tx, "users").await?;
tenancy::rows::unique(tx, "users", &["email"]).await?;

tenancy::belongs_to_tenant(tx, "tasks").await?;
tenancy::rows::foreign_key(tx, "tasks", "project_id", "projects").await
```

```rust
// After
tenancy::rows::belongs_to_tenant(tx, "users").await?;
tenancy::rows::unique(tx, "users", "email").await?;

tenancy::rows::belongs_to_tenant(tx, "tasks").await?;
tenancy::rows::foreign(tx, "tasks", "project_id")
    .on("projects")
    .cascade_on_delete()
    .await
```

## Configuration: `TENANCY_LOOKUP_CACHE` and `Isolation`

**Impact:** Low

- `TENANCY_CACHE_SECONDS` is renamed to `TENANCY_LOOKUP_CACHE`, and the `TenancyConfig` field is now `lookup_cache: ExactDuration` (instead of `cache_seconds: u64`). `TENANCY_CACHE_SECONDS` is still read as a fallback in `.env`, so only code that touched the struct field breaks immediately.
- `TenancyConfig.isolation` is now the `tenancy::Isolation` enum (`Database`, `Schema`, `Rows`), parsed case-insensitively from `TENANCY_ISOLATION`. Unknown values fail at boot.

**What to search for:** `TENANCY_CACHE_SECONDS`, `cache_seconds`, `.isolation`

```rust
// Before (with_config)
let tenancy = config.section_mut::<tenancy::TenancyConfig>();
tenancy.cache_seconds = 30;
tenancy.isolation = "schema".into();
```

```rust
// After (with_config)
use laravel::time::ToSpan;
use tenancy::Isolation;

let tenancy = config.section_mut::<tenancy::TenancyConfig>();
tenancy.lookup_cache = 30.seconds().into();
tenancy.isolation = Isolation::Schema;
```

## Typed identification errors

**Impact:** Low

Identification failures now return the typed errors `tenancy::http::TenantNotFound` (`404`) and `tenancy::http::TenantDownForMaintenance` (`503`) instead of plain `abort(404)` / `abort(503)` responses. Both derive Laravel's `Status`, so you can match them in `with_errors` to render custom pages. The provider registers `dont_report::<TenantDownForMaintenance>()` automatically.

If you matched on generic HTTP status errors for unknown or down tenants in custom error-handling code, match on these types instead.

**What to search for:** `with_errors`, `errors.render`

```rust
errors.render(|_: &tenancy::http::TenantNotFound, _request, status| {
    Some((status, view("errors/no-workspace", data! {})).into_response())
});
```

## Testing prelude

**Impact:** Low

`tenancy::testing::prelude::*` now exports `TenantOperations as _` instead of `Tenantable`. Tests that only call operations (`create_database`, `run`, `migrate`, `drop_database`) need no change; tests that name the `Tenantable` trait directly should import `tenancy::Tenantable`.

**What to search for:** `testing::prelude`

If you seeded tenant sessions with `.with_session(json!({ "_tenant": "acme", .. }))`, switch to [`.with_tenant_session(&acme, json!({ .. }))`](/guide/testing#seeding-a-tenants-session), which records both `_tenant` and `_tenant_id`.

## Behavioral changes and optional cleanups

- **Tenant throttle buckets reset once on deploy.** `tenancy::http::Throttle` changed its internal bucket naming format when adding `Throttle::per(max, span)`, so active rate-limit counters start fresh once when you deploy `0.11`.
- **`tenancy::storage::Asset` is now `#[doc(hidden)]`.** Register `tenancy::storage::asset` as a route handler directly; do not construct or import `Asset`.
- **Impersonation tokens use Laravel's clock.** `tenancy::impersonation::token` and `redeem` now use `laravel::now()` instead of the system clock, so `app.travel(..)` in tests expires tokens. Set `TENANCY_IMPERSONATION_LIFETIME` (in seconds, default `60`) to change the lifetime.
- **Durable workflow helpers.** If you prefixed workflow tokens with `tenancy::cache::key` and tagged runs with a `"tenant"` attribute by hand, you can switch to [`tenancy::workflow`](/guide/queues#workflows) (`start`, `token`, `find`, `waiting_for`), which tags runs and tokens with both the tenant's key and primary key.
- **Custom tenant commands.** If you parsed `--tenant` and `--skip-tenant` flags yourself in custom commands, you can flatten [`tenancy::console::Tenants`](/guide/commands#writing-a-command-of-your-own) instead.

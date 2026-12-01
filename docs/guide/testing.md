# Testing

The package's testing helpers sit on top of Laravel's own. One import brings in both:

```rust
use tenancy::testing::prelude::*;
```

## Requests as a tenant

`for_tenant` sends a test request to a tenant's subdomain, the way that tenant's browser would:

```rust
use laravel::model::create;
use tenancy::testing::prelude::*;

#[laravel::test]
async fn tenants_only_see_their_own_projects(app: Application) -> laravel::Result<()> {
    let acme = create!(Tenant { slug: "acme", name: "Acme" }).await?;
    let globex = create!(Tenant { slug: "globex", name: "Globex" }).await?;
    acme.create_database().await?;
    globex.create_database().await?;

    acme.run(async { create!(Project { name: "Rocket" }).await }).await?;

    app.get("/projects").for_tenant(&acme).await.assert_ok().assert_see("Rocket");
    app.get("/projects").for_tenant(&globex).await.assert_ok().assert_dont_see("Rocket");

    Ok(())
}
```

A request without `for_tenant` goes to your central domain, as before.

## Code as a tenant

A test runs in the central context. Use `run` to set up a tenant's data or to call your own code as a tenant, exactly as your application does:

```rust
acme.run(async { create!(Project { name: "Rocket" }).await }).await?;

let count = acme.run(async { Project::query().count().await }).await?;
```

## Jobs and commands

With `QUEUE_CONNECTION=sync`, which new applications use in tests, a job dispatched as a tenant runs straight away, as that tenant. The `tenants:*` commands work with Laravel's `app.command(..)`:

```rust
app.command("tenants:migrate").await.assert_successful();
```

## Tenant databases in tests

::: warning Tenant databases aren't rolled back
Laravel's `refresh_database` gives each test a copy of your central database and rolls the test's changes back. A tenant's database is a real database created during the test. Nothing rolls it back or removes it.
:::

Until the package manages this for you, give each test a place of its own. With SQLite that's a temporary directory, since a tenant's file sits beside the central database's file:

```rust
fn app() -> Application {
    let directory = tempfile::tempdir().expect("a temporary directory").keep();
    let url = format!("sqlite://{}/central.sqlite?mode=rwc", directory.display());

    app::testing::configure().with_env("DATABASE_URL", url).create()
}

#[laravel::test(app = app)]
async fn a_tenant_can_be_created(app: Application) -> laravel::Result<()> {
    // ...
}
```

With PostgreSQL or MySQL, give each test's tenants keys no other test uses, and drop their databases with `drop_database` when the test is done.

# Testing

The package's testing helpers build directly on Laravel's own. A single prelude import brings in both:

```rust
use tenancy::testing::prelude::*;
```

## Requests as a tenant

Use `for_tenant` to send a test request to a tenant's subdomain, just like a browser visiting that tenant:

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

Requests without `for_tenant` hit your central domain as usual.

## Code as a tenant

Tests start in the central context. Use `run` to seed tenant data or test tenant-scoped code directly:

```rust
acme.run(async { create!(Project { name: "Rocket" }).await }).await?;

let count = acme.run(async { Project::query().count().await }).await?;
```

## Jobs and commands

With `QUEUE_CONNECTION=sync` (the default for new apps in tests), jobs dispatched inside a tenant run immediately in that tenant's context. The `tenants:*` commands work with Laravel's `app.command(..)` helper:

```rust
app.command("tenants:migrate").await.assert_successful();
```

## Tenant databases in tests

Laravel's `refresh_database` gives each test its own copy of your central database and rolls back changes afterward. Because tenant databases are created dynamically during a test, the package manages their lifecycle automatically in the `testing` environment:

- Each test gets a unique prefix for its tenant databases (such as `tenant_test_4821_3_acme`). Two parallel tests that both create an `acme` tenant never collide.
- When a test run creates its first tenant database, it cleans up any databases left behind by previous finished runs.

No manual setup or teardown is needed. Databases from the most recent run remain on disk until the next run, which is handy if you want to inspect what a failing test wrote.

Your test database user needs permission to create and drop databases, just as it does for `refresh_database`.

On MySQL, `CREATE TABLE` implicitly commits any open transaction, which would normally break `refresh_database` (since `refresh_database` wraps each test in a transaction). The package runs tenant migrations on a separate connection on MySQL so `create_database()` works inside `refresh_database` tests: the tables stay for the duration of the test, while row changes still roll back.

## Seeding a tenant's session

Because sessions are bound to the tenant where they started, any session seeded with `with_session` for a tenant request must include `_tenant`. Otherwise, the session middleware replaces it with a fresh empty session:

```rust
app.get("/projects")
    .with_session(json!({ "_tenant": "acme", "locale": "fr" }))
    .for_tenant(&acme)
    .await
    .assert_ok();
```

## Keeping a large suite fast

Every tenant created in a test provisions a database or schema and runs your tenant migrations. In large test suites, that overhead adds up. Only create tenants in tests that actually need them, and reuse a single tenant across multiple assertions inside a test when you can.

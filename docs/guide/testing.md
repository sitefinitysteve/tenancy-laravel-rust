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

Laravel's `refresh_database` gives each test a copy of your central database and rolls the test's changes back. A tenant's database is created while the test runs, so the package looks after those itself. In the `testing` environment:

- Every test names its tenants' databases with a prefix of its own, such as `tenant_test_4821_3_acme`. Two tests that both create an `acme` tenant never share a database, so your tests can run in parallel.
- The first tenant database a test run creates also drops the ones that earlier, finished runs left behind.

There's nothing to set up, and no cleanup to write. The databases of the most recent run stay until the next one, which is useful when you want to look at what a failing test left.

The database user your tests connect as needs permission to create and drop databases, as it does for `refresh_database`.

On MySQL, creating a table commits the transaction it's in, and `refresh_database` keeps each connection in one transaction for the length of a test. The package runs a tenant's migrations on a connection of their own there, so `create_database` works in such a test. A tenant's tables stay for the rest of the test, and its rows roll back with it.

## Seeding a tenant's session

A session belongs to the tenant it began in, so a session you seed with `with_session` for a tenant's request has to say so, or the package replaces it with an empty one. Name the tenant under `_tenant`:

```rust
app.get("/projects")
    .with_session(json!({ "_tenant": "acme", "locale": "fr" }))
    .for_tenant(&acme)
    .await
    .assert_ok();
```

## Keeping a large suite fast

Each tenant a test creates gets a database or schema of its own, with your tenant migrations run on it. With many migrations and many tests, that adds up. Create tenants only in the tests that need one, and share one tenant between the assertions of a test where you can.

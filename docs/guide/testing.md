# Testing

The package's testing helpers build directly on Laravel's own. A single prelude import brings in Laravel's testing prelude, `ForTenant`, and `TenantOperations` (so `create_database`, `run`, `migrate`, and `drop_database` are in scope):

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

For a [mixed PostgreSQL app](/guide/isolation-modes#mixing-schemas-and-databases), give `acme` the field `isolation: "schema"` and `globex` the field `isolation: "database"` in the example above. Run the test on PostgreSQL. Create a different project in each tenant and check both responses. Run `tenants:migrate` again and check that each tenant still sees only its own project.

## Code as a tenant

Tests start in the central context. Use `run` to seed tenant data, run database assertions against a tenant's database, or test tenant-scoped code directly:

```rust
acme.run(async { create!(Project { name: "Rocket" }).await }).await?;

let count = acme.run(async { Project::query().count().await }).await?;

acme.run(async {
    app.assert_database_has("projects", json!({ "name": "Rocket" })).await;
})
.await;
```

## Jobs and commands

With `QUEUE_CONNECTION=sync` (the default for new apps in tests), jobs dispatched inside a tenant run immediately in that tenant's context. The `tenants:*` commands work with Laravel's `app.command(..)` helper:

```rust
app.command("tenants:migrate").await.assert_successful();
```

## Tenant databases in tests

Laravel's `refresh_database` gives each test its own copy of your central database and rolls back changes afterward. Because tenant databases are created dynamically during a test, the package manages their lifecycle automatically in the `testing` environment:

- Each test gets a unique prefix for its tenant databases (such as `tenant_test_4821_3_acme`). Two parallel tests that both create an `acme` tenant never collide.
- A database name kept in a [column](/guide/tenants#the-tenant-s-database) gets the test's prefix too, so two tests that both store `ledger` never share a database either.
- When a test run creates its first tenant database, it cleans up any databases left behind by previous finished runs, with the MySQL users and PostgreSQL roles made for them. One your application's account may not drop is left in place.

No manual setup or teardown is needed. Databases from the most recent run remain on disk until the next run, which is handy if you want to inspect what a failing test wrote.

Your test database user needs permission to create and drop databases, just as it does for `refresh_database`.

### Database names kept in a column

Store the name in the column the way you would in production. The package translates it for the test, and leaves the column as you wrote it:

| The column holds | In production | In a test |
| --- | --- | --- |
| `NULL` (key `acme`) | `tenant_acme` | `tenant_test_4821_3_acme` |
| `tenant_acme` | `tenant_acme` | `tenant_test_4821_3_acme` |
| `ledger` | `ledger` | `tenant_test_4821_3-ledger` |

A stored name that starts with `TENANCY_DATABASE_PREFIX` has that prefix swapped for the test's. Any other name follows the test's prefix and a `-`. Two tenants therefore share a database in a test exactly when they would in production, and a tenant that would share one is [refused](/guide/isolation) in both. The names production refuses are refused in a test too: your central database's name, a system database such as `postgres`, and with schemas, `public` and the schemas of `TENANCY_SEARCH_PATH`.

Three things follow:

- Don't assert that a tenant's database has the name in its column. In a test, `current_database()` returns the translated name.
- Don't store a name you read back from a tenant's connection. It already has the test's prefix, and it would be given another.
- The translated name is longer than the stored one, and must still fit in 63 characters. Keep the names your tests store short. The same is true of long tenant keys.

This makes a tenant whose key changes safe to test. A [pending tenant](/guide/tenants#pending-tenants) that keeps its database name in a column can be given the customer's key when it is claimed:

```rust
let mut tenant = Tenant::pull_pending().await?.expect("a pending tenant");
update!(tenant { slug: "hooli" }).await?;

// Still the database that was built for it.
tenant.run(async { /* .. */ }).await?;
```

A renamed tenant keeps the connection it already had, as long as its database and server stay the same. Under `refresh_database` that matters: each tenant connection is a transaction that never commits, so a new one wouldn't see the tables and rows the tenant wrote before it was renamed. A tenant that later takes the old key gets a connection of its own.

On MySQL, `CREATE TABLE` implicitly commits any open transaction, which would normally break `refresh_database` (since `refresh_database` wraps each test in a transaction). The package runs tenant migrations on a separate connection on MySQL so `create_database()` works inside `refresh_database` tests: the tables stay for the duration of the test, while row changes still roll back.

## Seeding a tenant's session

Because sessions are bound to the tenant where they started, a session seeded with Laravel's plain `with_session` began nowhere, so a tenant request replaces it with a fresh empty session. Use `with_tenant_session` instead to seed a session that began at that tenant:

```rust
app.get("/projects")
    .for_tenant(&acme)
    .with_tenant_session(&acme, json!({ "locale": "fr" }))
    .await
    .assert_ok();
```

If you test [user impersonation](/guide/impersonation), tokens expire by Laravel's clock (`laravel::now()`), so `app.travel(2.minutes())` expires them without sleeping.

## Keeping a large suite fast

Every tenant created in a test provisions a database or schema and runs your tenant migrations. In large test suites, that overhead adds up. Only create tenants in tests that actually need them, and reuse a single tenant across multiple assertions inside a test when you can.

## Sharing a disposable test database

Before creation, `tenancy::testing::storage_name(&tenant).await?` resolves the effective database or schema without connecting to it. For a cooperating worker, pass the owner's `tenancy::testing::namespace().await?` as `TENANCY_TEST_NAMESPACE` only to that child. Use the same central database, configured prefix, mode and test environment. The namespace is local to one machine. The owner must outlive every worker, including cancelled ones. A later run can sweep storage after the owner exits. Give the test its own cache prefix and queue names separately. Never set this variable for your whole test suite.

# Tenants

A tenant is a row of your own model, which implements `Tenantable`. The package never needs to know what else is on that model: your plan, your billing details, your feature flags are all yours.

## The tenant key

Every tenant has a key, a short name such as `acme`. The key:

- names the tenant's database (`tenant_acme`),
- is what a request's subdomain is matched against,
- appears on every log line the tenant's work writes, as `tenant="acme"`.

The key is the value of the model's route key column, so with `#[model(route_key = "slug")]` it's the tenant's `slug`. A model without a `route_key` uses its primary key.

A key is made of letters, digits, `-`, and `_`, and is at most 48 characters long. Anything else is refused before it gets near a database name.

To compute the key yourself, implement `tenant_key`:

```rust
impl Tenantable for Tenant {
    fn tenant_key(&self) -> String {
        format!("t{}", self.id)
    }
}
```

If you do, keep it equal to the model's route key, since tenants are looked up by route key.

## The tenant's database

A tenant's database is named after its key, with a prefix: `tenant_acme`. Change the prefix with `TENANCY_DATABASE_PREFIX`.

For a tenant whose database has a name of its own, implement `database`:

```rust
impl Tenantable for Tenant {
    fn database(&self) -> Option<String> {
        self.database_name.clone()
    }
}
```

A tenant's database lives on the same server as your central database, and is reached with the same credentials. With SQLite, its file sits beside your central database's file.

### Creating and dropping

```rust
acme.create_database().await?;   // creates it, and runs your tenant migrations
acme.migrate().await?;           // runs the tenant migrations it hasn't run yet
acme.drop_database().await?;     // drops it, with everything in it
```

`create_database` is safe to call again. An existing database is kept, and only the migrations it hasn't run are run, so after a failure you may simply call it again.

Creating a tenant's row doesn't create its database. That's deliberate: creating a database can fail halfway, and you decide when it happens, whether that's in the request that signs the tenant up or in a queued job afterwards.

### Connections

Each tenant has a connection pool of its own, opened the first time the tenant is used. A pool holds at most `TENANCY_MAX_CONNECTIONS` connections (5 by default), and an idle tenant's connections close after the same idle timeout as your central connection, so a tenant nobody is using holds no connections at all.

## The current tenant

Inside a tenant's request, job, or `run` call, `Tenant::current()` returns the tenant:

```rust
use tenancy::Tenantable;

let tenant = Tenant::current().await?;   // Option<Tenant>
```

The tenant is read from your central database once for each request or job, however many times you ask. In the central context, it's `None`.

When you only need the key, `tenancy::key()` returns it without a query.

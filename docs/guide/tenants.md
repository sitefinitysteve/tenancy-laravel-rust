# Tenants

A tenant is a row of your own model, which implements `Tenantable`. The package never needs to know what else is on that model: your plan, your billing details, your feature flags are all yours.

## The tenant key

Every tenant has a key, a short name such as `acme`. The key:

- names the tenant's database (`tenant_acme`),
- is what a request's subdomain is matched against,
- appears on every log line the tenant's work writes, as `tenant="acme"`.

The key is the value of the model's route key column, so with `#[model(route_key = "slug")]` it's the tenant's `slug`. A model without a `route_key` uses its primary key.

A key is made of lowercase letters, digits, `-`, and `_`, and is at most 48 characters long. Anything else is refused before it gets near a database name. Capital letters are out because `Acme` and `acme` would be the same subdomain, and on some servers the same database.

Don't give a deleted tenant's key to a new tenant. The key names the tenant's database, its files, and its cache entries, and anything left behind would become the new tenant's. A queued job is the exception the package covers for you: it carries its tenant's primary key too, and fails instead of running as a later tenant with the same key.

::: tip Validate the key when a tenant signs up
When people choose their own key, validate it with those rules, and require it to be unique, before you create the tenant. A tenant whose key breaks the rules can be saved, but can't be run.
:::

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

The name is made of lowercase letters, digits, `-`, and `_`, is at most 63 characters long, and can't be your central database's name.

A tenant's database lives on the same server as your central database, and is reached with the same credentials. With SQLite, its file sits beside your central database's file.

### A database server of the tenant's own

A tenant can live on another database server, or connect with credentials of its own. Return that server's URL from `database_server`:

```rust
impl Tenantable for Tenant {
    fn database_server(&self) -> Option<String> {
        self.database_server.clone()   // postgres://acme:secret@db2.internal:5432
    }
}
```

The tenant's database on that server is still named after its key, or by `database`. This applies when each tenant has a database.

### Creating and dropping

```rust
acme.create_database().await?;   // creates it, and runs your tenant migrations
acme.migrate().await?;           // runs the tenant migrations it hasn't run yet
acme.drop_database().await?;     // drops it, with everything in it
```

`create_database` is safe to call again. An existing database is kept, and only the migrations it hasn't run are run, so after a failure you may simply call it again.

Creating a tenant's row doesn't create its database. That's deliberate: creating a database can fail halfway, and you decide when it happens, whether that's in the request that signs the tenant up or in a queued job afterwards.

### Connections

Each tenant has a connection pool of its own, opened the first time the tenant is used. A pool holds at most `TENANCY_MAX_CONNECTIONS` connections (3 by default), and an idle tenant's connections close after the same idle timeout as your central connection, so a tenant nobody is using holds no connections at all.

At most `TENANCY_MAX_OPEN_TENANTS` tenants (20 by default) keep a pool at once. When one more tenant is used, the pool of the tenant that has gone unused longest is closed, and opens again the next time that tenant is used. A tenant with a request, a job, or a spawned task still running never loses its pool, so when every tenant is busy the limit is passed for a while. Set it to `0` for no limit.

## The current tenant

Inside a tenant's request, job, or `run` call, `Tenant::current()` returns the tenant:

```rust
use tenancy::Tenantable;

let tenant = Tenant::current().await?;   // Option<Tenant>
```

The tenant is read from your central database once for each request or job, however many times you ask. In the central context, it's `None`.

When you only need the key, `tenancy::key()` returns it without a query.

A handler takes the tenant as an argument with `Current<Tenant>`. A request that belongs to no tenant gets a `404`, so the handler needs no `RequireTenant` in front of it:

```rust
use tenancy::Current;

pub async fn show(tenant: Current<Tenant>) -> laravel::Result<Json<Settings>> {
    tracing::info!(tenant = %tenant.slug, "Showing settings");

    // ...
}
```

## Maintenance mode

To take one tenant down for maintenance, record it on the tenant, and tell the package how to read it:

```rust
impl Tenantable for Tenant {
    fn is_down_for_maintenance(&self) -> bool {
        self.down_since.is_some()
    }
}
```

A tenant that's down answers every request with a `503`. Its queued jobs still run, and so do your commands, so you can migrate it while it's down. Bring it back up by clearing the column.

## Pending tenants

Creating a tenant's database takes a moment, which is a long time on a sign-up form. You can create tenants ahead of time, with their databases built, and hand one to each customer who signs up.

Record which tenants are waiting, and tell the package:

```rust
impl Tenantable for Tenant {
    fn is_pending(&self) -> bool {
        self.pending_since.is_some()
    }
}
```

A pending tenant answers every request with a `404`, as if it didn't exist. `tenants:migrate` still migrates it, so it's up to date when it's claimed. To claim one, give it the customer's key and name, and clear the column.

# Upgrading to 0.12 from 0.11

## Naming a tenant's database

**Impact:** Medium, and only if your tenant model implements `database`.

`Tenantable::database` now names the column that holds the tenant's database name, instead of returning the name. The package needs the name to be data so it can ask your central database whether another tenant already uses it, and refuse a tenant that would share another's database.

**What to search for:** `fn database(&self)`

```rust
// Before
impl Tenantable for Tenant {
    fn database(&self) -> Option<String> {
        self.database_name.clone()
    }
}

// After
use tenancy::Database;

impl Tenantable for Tenant {
    fn database() -> Database<Self> {
        Database::column(Tenant::database_name)
    }
}
```

If you computed the name in Rust instead of reading a column, store it in a column first. If you only added a prefix, set `TENANCY_DATABASE_PREFIX` and drop the method. See [The tenant's database](/guide/tenants#the-tenants-database).

## Tenant databases are checked before they are used

**Impact:** Low for most applications. Read the list to see whether one of the cases is yours.

Before a tenant's connection pool is first used, and once a minute while it stays in use, the package now checks that the tenant's database is its own. A tenant that fails a check gets an error instead of a connection. See [How tenants are kept apart](/guide/isolation).

- **A tenant database with a table named like your central tenants table is refused.** The table is how the package recognizes your central database, or a copy of it. If your tenant migrations create a table with that name (for a `Tenant` model, `tenants`), rename it, or rename your central table.
- **Two tenants with the same key are refused.** Give the key's column a unique index if it has none.
- **Two tenants whose column names the same database are refused, even on different servers.** In 0.11 nothing checked this. Give each tenant a database name of its own.
- **A tenant whose database doesn't exist, or can't be reached, fails when work starts as it.** In 0.11, it failed at its first query, so a `run` that made no queries succeeded.

`TENANCY_CHECK_INTERVAL` sets how many seconds a tenant's open pool goes between checks. The default is `60`. Set it to `0` to check every time work starts as the tenant.

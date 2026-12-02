# Search

Laravel's [search](https://github.com/laravel/rust-framework/blob/0.x/docs/search.md) works out of the box for tenants when using the default `database` driver.

## The database engine

The `database` engine has no external index; it searches by querying the model's table directly. Inside a tenant context, that query runs on the tenant's database or schema and only returns that tenant's rows.

```rust
let projects = Project::search("rocket").get().await?;   // searches acme's projects when inside acme
```

Leave `SEARCH_ENGINE` unset, or set it explicitly to `database`.

## Other engines

Meilisearch, Typesense, and Turbopuffer store records in external indexes outside your database. Laravel Rust names each index after the model using one application-wide `SEARCH_PREFIX`, which means all tenants' records would be written into the same index and searches in one tenant would return other tenants' rows.

::: danger Do not use external search engines for tenant models
Laravel Rust does not yet let a package assign each tenant its own search index. Use the `database` engine for tenant models.
:::

# Search

Laravel's [search](https://github.com/laravel/rust-framework/blob/0.x/docs/search.md) works out of the box for tenants when using the default `database` driver.

## The database engine

The `database` engine has no external index; it searches by querying the model's table directly. Inside a tenant context, that query runs on the tenant's database or schema and only returns that tenant's rows.

```rust
let projects = Project::search("rocket").get().await?;   // searches acme's projects when inside acme
```

Leave `SEARCH_ENGINE` unset, or set it explicitly to `database`.

## Semantic search

With embeddings on a model (`#[model(searchable(..))]` with dimensions), the `database` engine stores each row's embedding in the tenant's table. A write as the tenant embeds the row in the tenant's database, as long as `SEARCH_QUEUE` is off, which is the default.

::: danger Leave `SEARCH_QUEUE` off for tenant models
With `SEARCH_QUEUE=true`, Laravel queues each sync as a job of its own, without `TenantAware`, which a package can't add. The worker reads the row with that key from your central database instead, so the tenant's row never gets its embedding, and a central row with the same key can get one made from its own text. Two tenants' syncs of rows with the same key also replace each other while they wait. `search::sync` and `search:import` queue their syncs the same way when `SEARCH_QUEUE` is on. Workers log a warning when such a job runs, and with [strict mode](/guide/central#strict-mode) it fails instead.
:::

## Other engines

Meilisearch, Typesense, and Turbopuffer store records in external indexes outside your database. Laravel Rust names each index after the model using one application-wide `SEARCH_PREFIX`, which means all tenants' records would be written into the same index and searches in one tenant would return other tenants' rows.

::: danger Do not use external search engines for tenant models
Laravel Rust does not yet let a package assign each tenant its own search index. Use the `database` engine for tenant models.
:::

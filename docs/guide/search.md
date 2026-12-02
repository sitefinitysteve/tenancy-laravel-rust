# Search

Laravel's [search](https://github.com/laravel/rust-framework/blob/0.x/docs/search.md) works for tenants as it is, with the default `database` engine.

## The database engine

The `database` engine has no index of its own. It runs a search as a query of the model's table, so a search inside a tenant reads the tenant's database, and finds the tenant's rows and no others. That holds with a database or a schema for each tenant.

```rust
let projects = Project::search("rocket").get().await?;   // acme's projects, inside acme
```

Keep `SEARCH_ENGINE` unset, or set it to `database`.

## Other engines

Meilisearch, Typesense, and Turbopuffer keep an index of their own, outside your databases. Laravel Rust names an index after the model, with the one `SEARCH_PREFIX` your whole application shares, so every tenant's rows of a model would go into one index, and a search inside one tenant would find another's.

::: danger Don't search tenants' models on these engines
Laravel Rust has no way for a package to give each tenant an index of its own yet. Use the `database` engine for your tenants' models.
:::

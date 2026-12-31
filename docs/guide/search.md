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

### Embedding caches

Laravel's embedding cache keys each entry by the input, provider, and model settings, without the tenant. On a shared cache store, identical inputs from two tenants would share cached hits.

Point `AI_EMBEDDINGS_CACHE_STORE` at a [tenant store](/guide/cache#tenant-stores) instead — `tenant-database` (with Laravel's [central cache tables](/guide/cache#tenant-database)) or `tenant-redis` (with the `redis` feature):

```ini
AI_EMBEDDINGS_CACHE_STORE=tenant-database
```

Because `AI_EMBEDDINGS_CACHE_STORE` selects the store for embeddings alone, your default `CACHE_STORE` can stay shared for unique and debounced job locks. Always run embedding calls inside the tenant's scope.

### Conversation history

If tenants supply their own AI API keys, pass a runtime provider on each call (for example, `.provider(Gemini::with_api_key(api_key))`) rather than registering tenant credentials globally. Keep API keys out of queued job payloads; load them inside the job after `TenantAware` has entered the tenant.

Add `laravel::ai::tables!()` to a tenant migration in `database/migrations/tenant`. It works on SQLite, PostgreSQL, MySQL, and MariaDB.

Laravel Rust 0.7 reads files attached from storage or a local path again when you resume a conversation. Use `Attachment::from_storage(tenancy::storage::path("invoices/42.pdf"))` inside the tenant scope. Keep that file for the life of the conversation and give each revision a new path. Reusing a path can send the replacement file to the model on a later turn.

When storing chat history with `.for_user(...)`, run all reads, writes, resumes, and `ai::prune_conversations(..)` calls inside that tenant's scope: two tenants can share the same user type and numeric ID (`("users", 1)`). With [shared tables](/guide/isolation-modes#shared-tables) (`TENANCY_ISOLATION=rows`), `laravel::ai::tables!()` creates no tenant policies — protect both `agent_conversations` and `agent_conversation_messages` with `tenancy::rows::belongs_to_tenant` (and tenant-scoped keys/indexes) before enabling conversation history, and test resuming and pruning with an ordinary non-superuser PostgreSQL role and matching user IDs across two tenants.

### Streaming replies

Start the prompt and return the streamed response from inside the tenant request. Laravel Rust 0.7.0 keeps the context for tool calls and completion. The integration tests use a fake model and separate tenant records, including concurrent streams and HTTP responses.

**Keep tenant work out of `on_abort`.** It runs where the stream is dropped. If the stream has left its original scope, that callback can see central or another tenant. Use it only for context-independent cleanup. Keep writes in scoped tool calls or the finish handler.

## Other engines

Meilisearch, Typesense, and Turbopuffer store records in external indexes outside your database. Laravel Rust names each index after the model using one application-wide `SEARCH_PREFIX`, which means all tenants' records would be written into the same index and searches in one tenant would return other tenants' rows.

::: danger Do not use external search engines for tenant models
Laravel Rust does not yet let a package assign each tenant its own search index. Use the `database` engine for tenant models.
:::

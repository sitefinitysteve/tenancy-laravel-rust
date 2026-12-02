# Files and URLs

## Files

Every tenant shares your application's disks. Two tenants that store `logo.png` would overwrite each other, so give each tenant a directory with `tenancy::storage::path`:

```rust
use laravel::storage;

storage::put(&tenancy::storage::path("logo.png"), bytes).await?;
```

Inside the `acme` tenant, the path is `tenants/acme/logo.png`. In the central context, it's `logo.png`, unchanged. It works with every disk, since it only changes the path.

::: warning This one is on you
A path without `tenancy::storage::path` is shared between tenants. Laravel has no way for a package to scope a disk for you yet.
:::

### Serving a tenant's files

To show a tenant's files in the browser, such as its logo, route `tenancy::storage::asset` with a wildcard:

```rust
route.get("/tenancy/assets/{*path}", tenancy::storage::asset);
```

Name the wildcard `path`. The route may sit inside a `/{tenant}` prefix for [path identification](/guide/identification#a-path-that-names-the-tenant).

On `acme`'s domain, `/tenancy/assets/logo.png` serves `tenants/acme/logo.png` from your default disk, which is where `tenancy::storage::path("logo.png")` put it. A request on a central domain gets a `404`, and so does a path that tries to leave the tenant's directory, such as `../globex/logo.png`. The response is sent as Laravel sends any stored file, with `nosniff` and a sandboxed content security policy.

Build the path inside the tenant's work. In `acme.run(storage::put(&tenancy::storage::path("logo.png"), bytes))`, the path is worked out before `run` starts, in the central context. Write `acme.run(async { storage::put(&tenancy::storage::path("logo.png"), bytes).await })` instead.

## URLs

Inside a tenant's request, Laravel's URL helpers already build URLs on the tenant's domain, because they start from the request's own host.

A job or a console command has no request, so its URLs start with `APP_URL`, your central domain. To link to a tenant from there, such as in an email, ask the tenant:

```rust
let link = tenant.url("/invoices/42");   // https://acme.example.com/invoices/42
```

The URL uses the scheme and port of `APP_URL`, on the tenant's subdomain of your first central domain. For a tenant with a domain of its own, say which:

```rust
impl Tenantable for Tenant {
    fn domain(&self) -> Option<String> {
        self.domain.clone()
    }
}
```

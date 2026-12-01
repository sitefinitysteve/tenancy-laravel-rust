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

# Files and URLs

## Scoped disks

Open a configured Laravel disk inside the tenant's request or job. Use relative paths. The disk keeps the same directory as `tenancy::storage::path`.

```rust
let files = tenancy::storage::disk("local")?;
files.put("offers/today.txt", "Two for one").await?;
files.copy("offers/today.txt", "archive/offer.txt").await?;
let offers = files.files("offers").await?;
let body = files.get("offers/today.txt").await?;
files.delete("offers/today.txt").await?;
```

`files("")` lists the root. Listings contain tenant-relative names. You can also use `exists`, `write_stream`, `url` and `temporary_url`. The underlying Laravel disk must support the operation. A public URL is public, and anyone with a temporary URL can use it until it expires. Use an authorized download route for private files that need revocation.

### Attachments

Store an upload from a validated form with `put_file`. It picks a random name, adds the extension of the file's content, and returns the name to save in the tenant's database:

```rust
let files = tenancy::storage::disk("documents")?;
let name = files.put_file("contracts", &form.contract).await?; // contracts/7kQ2...x9.pdf

let size = files.size(&name).await?;
let details = files.metadata(&name).await?; // size, content_type and last_modified
let body = files.get_with_limit(&name, 20 * 1024 * 1024).await?;
```

The returned name is relative to the tenant's directory, so use it with a scoped disk, not with `laravel::storage`. Pass an empty directory for the tenant's root.

`put_file_as("contracts", &form.contract, "2026.pdf")` stores the upload under your own name and replaces any file there. Don't pass the upload's `client_name`: the user chooses it, and could overwrite another file of the same tenant.

`get` reads up to 8 MiB. `get_with_limit` takes your own limit in bytes, and a larger file fails with `laravel::storage::TooLarge`. A missing file fails with `laravel::storage::NotFound`.

To see how many files each tenant has, and their bytes, run [`tenants:check --resources --disk documents`](/guide/commands#resource-usage).

Every poll checks the original scope. Opening a disk centrally, carrying it into another tenant, or resuming a suspended operation outside its scope fails. Dropping the future stops polling it. A storage provider may have already accepted an upload. Use a new handle for each piece of work.

Keep the storage root trusted. Don't create links between tenant directories, point other disks into them, or accept untrusted disk names. The wrapper rejects absolute paths, dot segments, backslashes and control characters. It doesn't intercept raw Laravel storage calls.

## Files

All tenants share your application's storage disks. If two tenants both save `logo.png`, one overwrites the other. Give each tenant its own folder with `tenancy::storage::path`:

```rust
use laravel::storage;

storage::put(&tenancy::storage::path("logo.png"), bytes).await?;
```

Inside the `acme` tenant whose primary key is `7`, this resolves to `tenants/acme/7/logo.png`. In the central context, it returns `logo.png` unchanged. Because it only transforms the path string, it works with every disk driver. The primary key is in the path so that a new tenant given a deleted tenant's key never sees the old tenant's files.

To delete a tenant's files, delete `tenancy::storage::path("")` inside that tenant. Don't delete `tenants/acme` as a whole: a later tenant with the same key keeps its files in there too.

::: warning This one is on you
Paths written without `tenancy::storage::path` are shared across tenants. Laravel Rust does not yet provide a hook for a package to scope a disk automatically.

This trap shows up fast with public URLs. Suppose two tenants both upload an avatar for user `1` to Laravel's `public` disk without prefixing the path:

```rust
// Wrong: both acme and globex write to storage/app/public/avatars/1.png
let public = storage::disk("public")?;
public.put("avatars/1.png", bytes).await?;
let url = public.url("avatars/1.png").await?;   // https://example.com/storage/avatars/1.png
```

Both tenants write to the exact same file and generate the exact same URL. When `globex` uploads its avatar, it overwrites `acme`'s file, and `acme`'s users start seeing `globex`'s image. Always prefix every path with `tenancy::storage::path("avatars/1.png")`, or serve tenant files through `tenancy::storage::asset` below.
:::

### Serving a tenant's files

To serve public tenant files in the browser (such as logos or avatars), register `tenancy::storage::asset` with a `{*path}` wildcard:

```rust
route.get("/tenancy/assets/{*path}", tenancy::storage::asset);
```

The wildcard parameter must be named `path`. You can also place this route inside a `/{tenant}` prefix when using [path identification](/guide/identification#a-path-that-names-the-tenant).

Only files inside the tenant's `public/` subfolder are served. On `acme`'s domain, `/tenancy/assets/logo.png` serves `tenants/acme/7/public/logo.png` from your default disk, so store public files at `tenancy::storage::path("public/logo.png")`. Other files in the tenant's directory (such as `tenancy::storage::path("invoices/42.pdf")`) are never served, so nobody can download private files by guessing their paths. Requests on central domains and path traversal attempts (like `../invoices/42.pdf`) return `404`. Responses use Laravel's standard file headers, including `nosniff` and a sandboxed content security policy.

Always compute `tenancy::storage::path` *inside* the `async` block passed to `run`. Writing `acme.run(storage::put(&tenancy::storage::path("logo.png"), bytes))` evaluates `path(...)` before `run` starts (in the caller's context, returning `"logo.png"` with no tenant prefix, or panicking in strict mode). Write `acme.run(async { storage::put(&tenancy::storage::path("logo.png"), bytes).await })` instead.

## URLs

During a tenant HTTP request, Laravel's URL helpers already generate links on the tenant's domain because they use the current request's host.

In jobs, console commands, and `run` blocks, there is no incoming request, so Laravel's URL helpers (`laravel::url::to`, `route`, `signed_route`) fall back to `APP_URL`, your central domain. Laravel doesn't yet let a package change that for the work of one tenant.

To link to the tenant the current work runs as, such as in an email a `TenantAware` job sends, call `tenancy::url::to(..)`:

```rust
let link = tenancy::url::to("/invoices/42").await?;   // https://acme.example.com/invoices/42
```

It reads the tenant from the central database once for each job or request, by its key, and refuses one whose primary key isn't the one the work was started for, so two tenants' jobs that run one after the other on the same worker each link to their own domain, and a later tenant given the same key is never linked to. It takes a path: unlike `laravel::url::to`, a full URL isn't passed through. In the central context it returns `laravel::url::to(..)`'s link. Signed URLs still sign on `APP_URL`, so build a tenant's signed links during a request to its domain.

### Signed URLs for one tenant

A URL signed with `laravel::url::signed_route` works at any tenant that has the route, because the signature only covers the URL. Sign it with `tenancy::url::signed_route` instead, and it works only for the tenant the current work runs as:

```rust
let link = tenancy::url::signed_route(invoices::download, [("invoice", 42)])?;
let link = tenancy::url::temporary_signed_route(invoices::download, 30.minutes(), [("invoice", 42)])?;
```

The URL carries the tenant's primary key in a `_tenant` parameter, inside the signature. A request that brings it to another tenant, or to a later tenant given the same key, gets a `403` as soon as its tenant is identified, so Laravel's own `ValidateSignature` middleware is all the route needs. Both refusal messages (`"this link was signed for a tenant"` and `"this link was signed for another tenant"`) are resolved through Laravel's `lang/` translations:

```rust
route
    .get("/invoices/{invoice}/download", invoices::download)
    .middleware(ValidateSignature);
```

Name the parameters as pairs. A route parameter takes the value of its pair, and the rest go in the query string. Signing in the central context is an error, and so is a parameter of your own called `_tenant`, whether you pass it or a route's path names it (`{_tenant}`).

A tenant's signed link never runs centrally. On a central domain, only a route that identifies its tenant can check that a link is its tenant's: one behind `IdentifyTenantByPath` outside the `api` group, or one in the `api` group when `TENANCY_HEADER` or `TENANCY_ORIGIN` lets it name the tenant. The `api` group asks for that header before it reads the path, so an `api` route needs one of those settings even with `IdentifyTenantByPath`. So `tenancy::url::signed_route` refuses to sign a link on a central domain to any other route. That includes a link signed in a queued job for a tenant on its own domain, which Laravel would build on `APP_URL`: sign those during a request to the tenant's domain. A link like that made some other way, by hand or before 0.19, gets a `403` before its handler runs, even though its signature is good. Laravel doesn't let a package see which route a request will reach until that route runs, so a tenant's link on a central domain is refused whenever a route in neither group, on that host, could answer its path, fallbacks included, even if Laravel would pick the tenant's own route. A fallback doesn't count as a fallback when a route plainly matches the path, but it still counts as a route if its own path pattern could match. Register fallbacks in the `web` group. If you have a catch-all route outside both groups, put it in the `web` group too, or keep tenant-signed routes on paths it can't match. A route's `{tenant}` parameter doesn't count as identifying a tenant: the route must run `IdentifyTenantByPath`. As a last line of defense, the request runs with no database connection until its tenant is identified, and its response is withheld if none is. On a `web` route the session is the exception: it's read and saved on the central connection, as the central host's session always is. The application refuses to boot when `APP_SIGNED_URL_IGNORE` lists `_tenant`, since anyone could then change it.

Off a request, as in a queued job, Laravel builds the URL on `APP_URL`. That's right for tenants identified by path or header, but not for a tenant on its own domain or subdomain: build those links during a request to the tenant.

To link to any tenant, call `tenant.url(...)` (with `use tenancy::prelude::*;`):

```rust
use tenancy::prelude::*;

let link = tenant.url("/invoices/42");   // https://acme.example.com/invoices/42
```

By default, `tenant.url(...)` uses the scheme and port from `APP_URL` with the tenant's subdomain on your first central domain. If a tenant has a custom domain, return it from `domain()` so `tenant.url(...)` uses it instead. The port from `APP_URL` applies to a custom domain too, unless the domain names its own (such as `acme.test:9000`):

```rust
impl Tenantable for Tenant {
    fn domain(&self) -> Option<String> {
        self.domain.clone()
    }
}
```

## Canonical subdomains

For tenants without their own domain, `tenant.url("/home")` uses the first `TENANCY_SUBDOMAIN_ROOTS` host, falling back to the first central host when unset. It keeps the application scheme and port. See [Choosing tenant subdomains](/guide/identification#choosing-tenant-subdomains).

## Signing a link without a request

Use a route with an explicit domain parameter. In tenant work, including a job with `TenantAware`, supply the tenant label before Laravel signs the URL.

```rust
route.domain("{shop}.example.com").group(|route| {
    route.get("/download", download)
        .middleware(laravel::http::middleware::ValidateSignature);
});
```

```rust
let shop = tenancy::key().ok_or_else(|| laravel::abort(404))?;
let link = tenancy::url::signed_route(download, [("shop", shop)])?;
```

Use `temporary_signed_route` with an expiration for expiring links. Laravel Rust 0.7.0 takes the origin of an ordinary route from the current context. A worker has no tenant request. An ordinary hostless route would need a public route signer accepting an explicit origin. Do not replace the host after signing. Existing central routes that identify tenants by path or API header keep their current behavior.

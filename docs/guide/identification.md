# Tenant identification

Tenant identification determines which tenant an incoming request belongs to. The service provider installs the middleware automatically.

## Supported tenant identification methods

| Method | Example | How to enable it |
| --- | --- | --- |
| [Subdomain](#how-a-request-is-identified) | `acme.example.com` | Enabled by default |
| [Custom domain](#a-domain-of-the-tenant-s-own) | `acme.com` | Implement `find_by_domain` on your tenant model |
| [URL path](#a-path-that-names-the-tenant) | `example.com/acme/projects` | Add `IdentifyTenantByPath` to the routes |
| [Request header](#a-header-that-names-the-tenant) | `X-Tenant: acme` | Set `TENANCY_HEADER=X-Tenant` (`api` routes only) |
| [Origin header](#the-page-that-made-the-request) | `Origin: https://acme.com` | Set `TENANCY_ORIGIN=true` (`api` routes only) |

Your application still needs to check that the caller can access the identified tenant.

## How a request is identified

To put your admin at `www.example.com/admin` or `admin.example.com` while tenants use `acme.example.com`, see [Choosing your application structure](/guide/central#choosing-your-application-structure).

Your central domains are the hosts that serve your central application (such as your marketing site, sign-up page, and admin panel). By default, the only central domain is the host from `APP_URL`. Set `TENANCY_CENTRAL_DOMAINS` to list multiple central domains:

```ini
TENANCY_CENTRAL_DOMAINS=example.com,www.example.com
```

With `example.com` configured as a central domain:

| Request host | Runs as |
| --- | --- |
| `example.com` | Central |
| `acme.example.com` (where `acme` is a tenant) | The `acme` tenant |
| `nobody.example.com` (where `nobody` is not a tenant) | Rejected with `404` |
| Any other host | The tenant that owns the domain (if you [store custom domains](#a-domain-of-the-tenant-s-own)), or `404` |

An unknown subdomain never falls through to your central routes.

Central domains always stay central. If both `example.com` and `admin.example.com` are listed in `TENANCY_CENTRAL_DOMAINS`, `admin` is [reserved](#reserved-keys) automatically, so no new tenant can take that key and `admin.example.com` always reaches your central app.

When one central domain is a subdomain of another, a host matches the longest central domain it ends with, regardless of the order you list them. With `example.com` and `app.example.com`, `acme.app.example.com` identifies the `acme` tenant.

Laravel already trusts every subdomain of `APP_URL`, so subdomain tenancy requires no extra [trusted hosts](https://laravel.com/rust/docs/middleware#trusting-hosts) configuration.

## Reserved keys

Some names belong to your platform rather than a customer, such as `www`, `api`, `admin`, and `mail`. The package reserves a built-in list of these keys so no tenant can claim them:

- Platform hosts: `www`, `api`, `app`, `admin`, `console`, `portal`, `dashboard`
- Mail and DNS: `mail`, `email`, `webmail`, `smtp`, `imap`, `pop`, `pop3`, `ftp`, `mx`, `mta-sts`, `ns`, `ns1`, `ns2`, `ns3`, `ns4`, `autodiscover`, `autoconfig`
- Assets and realtime: `cdn`, `static`, `assets`, `media`, `files`, `ws`, `reverb`
- Content and support: `blog`, `docs`, `help`, `support`, `status`
- Accounts and billing: `auth`, `login`, `sso`, `signup`, `register`, `account`, `billing`, `marketing`
- Environments: `dev`, `staging`, `test`

The first label of any central domain that is a subdomain of another central domain is reserved too. With `TENANCY_CENTRAL_DOMAINS=example.com,partners.example.com`, `partners` is reserved automatically.

### Adding and freeing keys

To reserve extra keys for your application, set `TENANCY_RESERVED_KEYS` to a comma-separated list:

```ini
TENANCY_RESERVED_KEYS=shop,partners
```

`TENANCY_RESERVED_KEYS` adds to the built-in list rather than replacing it, so listing a few keys of your own never frees `www` or `admin` by accident.

Every entry must be a valid tenant key (letters, digits, `-`, and `_`, up to 48 characters). If an entry is not a valid key, such as a hostname like `www.example.com`, the application refuses to start.

To free a built-in key, edit `reserved_keys` on `TenancyConfig` in `with_config`:

```rust
Application::configure()
    .with_config(|config, _| {
        config
            .section_mut::<tenancy::TenancyConfig>()
            .reserved_keys
            .retain(|key| key != "app");
    })
```

Call `.clear()` instead of `.retain(..)` to empty the list and reserve no keys from it. Subdomains listed in `TENANCY_CENTRAL_DOMAINS` still stay reserved.

### How reserved keys behave

A request that names a reserved key by subdomain, path, or header returns `404` before any database lookup. Custom domains matched through [`find_by_domain`](#a-domain-of-the-tenant-s-own) are not affected.

Reserved does not mean central. A reserved host that is not listed in `TENANCY_CENTRAL_DOMAINS` returns `404` and never runs your central application. If your app serves `api.example.com`, list it in `TENANCY_CENTRAL_DOMAINS`, which routes that host to your central app and reserves `api`.

`tenant.create_database()` and `tenants:pending-create` refuse a reserved key with an error. To reject reserved keys on a sign-up form before creating the row, use [`TenantKey` or `tenancy::is_reserved`](/guide/tenants#validating-keys-at-sign-up).

### When a tenant's key becomes reserved

A key can become reserved after a tenant has it, such as when you add it to `TENANCY_RESERVED_KEYS` or list a new central domain under another. From then on, requests naming that tenant by subdomain, path, or header return `404`. The tenant stays reachable through `tenant.run(..)`, queued jobs, `tenants:migrate`, and its own custom domain.

`laravel tenants:list` warns about any tenant whose key is reserved, naming each one. Run it after you change the reserved keys or your central domains, then either rename those tenants or free their keys in `with_config`.

## Where identification runs

The provider registers `IdentifyTenant` in your global middleware, so it runs on every request across `web` routes, `api` routes, package routes, and ungrouped routes. No route on a tenant's domain can accidentally run as the [central application](/guide/central).

It runs after Laravel's built-in global middleware (which rejects untrusted hosts before any tenant lookup happens) and before the `web` group (which starts the session). With the database session driver, that ensures tenant sessions are stored in the tenant's own database.

Global middleware you `append` runs after identification, inside the tenant's context. Global middleware you `prepend` runs around identification, in the central context.

## Remembering the tenant

By default, every request looks up its tenant in the central database. To cache lookups in memory for a short window, set `TENANCY_LOOKUP_CACHE` in seconds:

```ini
TENANCY_LOOKUP_CACHE=30
```

Each server process caches the tenants it sees, so changes to a tenant (such as putting it [down for maintenance](/guide/tenants#maintenance-mode), renaming it, or deleting it) can take up to that many seconds to reach every process. Queued jobs always load their tenant fresh from the database. (`TENANCY_CACHE_SECONDS`, its name before 0.11, is still read as a fallback.)

The cache holds up to 10,000 names per process. Each read checks expiry. An insertion sweeps expired entries when a cache lifetime has elapsed since the last sweep or when the cache is full. If every entry is still fresh at capacity, the process clears the cache. An expired entry may stay in memory until cleanup, but a request can't use it.

With provisioning enabled, a cached lookup still goes through [admission](/guide/provisioning). The writer reads the current tenant and its provisioning together on an ordinary request. Identification and checks after a wait can still issue separate queries.

## Custom error pages

Identification failures return typed errors that derive Laravel's `Status`:

- `tenancy::http::TenantNotFound` (`404`): unknown key, reserved key, pending tenant, malformed or conflicting headers, or a route behind `RequireTenant` / `Current<T>` hit centrally.
- `tenancy::http::TenantDownForMaintenance` (`503`): a tenant that is down for maintenance. The provider calls `dont_report::<TenantDownForMaintenance>()` so maintenance responses do not fill your error logs.

Match either type in `with_errors` to render your own error page:

```rust
Application::configure()
    .with_errors(|errors| {
        errors.render(|_: &tenancy::http::TenantNotFound, _request, status| {
            Some((status, view("errors/no-workspace", data! {})).into_response())
        });
    })
```

## Sessions

Sessions stay bound to the tenant they started in, regardless of which session driver you use:

- With `SESSION_DRIVER=database`, each tenant's sessions live in that tenant's own database. Add a `sessions` table to your [tenant migrations](/guide/migrations) and leave `SESSION_CONNECTION` unset (setting it would send every tenant's sessions to one database).
- With `cookie`, `redis`, or other shared drivers, the package records both the originating tenant's key and its primary key inside each session. If a request carries that session to another tenant's domain, to a central domain, or to a new tenant that reused a deleted tenant's key, the session is replaced with a fresh, empty one so a login never carries over.

The provider registers this check in the `web` middleware group automatically.

The session that was replaced is ended, the way Laravel ends a session when its user logs out: its data is deleted from the store, so it can't be used anywhere again. That's normally the visitor's own session from elsewhere, which their browser would lose anyway when the new session's cookie replaces it. With path identification, or a session cookie shared across subdomains, a page on one tenant that links to another tenant's path signs the visitor out of the first.

Read requests continue as a guest with the fresh empty session. State-changing requests like `POST` are refused with Laravel's `TokenMismatch` error, the same `403` response, with an `X-CSRF-Error: token-mismatch` header, that a stale CSRF token gets. They were built for a different session. If you redirect expired Inertia forms back with `errors.render(|_: &TokenMismatch, ..|)`, these requests get the same redirect.

### Sessions on API routes

If you turn on Laravel's `middleware.stateful_api()`, your `api` routes read the browser's session too. The same rules apply there: a session that started at one tenant isn't accepted at another tenant or on a central domain.

On a central domain, Laravel starts that session before the package reads the tenant header or `Origin`. A request that carries a session cookie and also names a tenant, by `TENANCY_HEADER` or by a tenant's `Origin` with `TENANCY_ORIGIN=true`, gets a `403`. Send a bearer token in the `Authorization` header instead, which keeps the request stateless, or call the API on the tenant's own domain.

## Tenant routes and central routes

Identification decides *which* tenant a request belongs to, but it does not hide central pages on tenant subdomains or tenant pages on central domains. Use route middleware to restrict routes to one or the other:

```rust
use tenancy::http::{RequireCentral, RequireTenant};

route.middleware(RequireCentral).group(|route| {
    route.get("/pricing", pricing::show);
});

route.middleware(RequireTenant).group(|route| {
    route.get("/projects", projects::index);
});
```

`RequireTenant` returns `404` in the central context, and `RequireCentral` returns `404` on a tenant's domain. Routes with neither middleware are accessible in both, which is useful for shared pages like a login form; take `Option<Current<Tenant>>` in their handlers to tell whether a request came from a tenant or a central domain.

## Editable public slugs

Give a tenant a public address that can change without renaming its internal key. Add a central migration containing `tenancy::slugs::table!();` and run it before deploying the provider change.

```rust
TenancyServiceProvider::<Tenant>::new()
    .migrations(tenant_migrations())
    .public_slugs("sites")
```

Configure DNS, TLS and the hosts your application accepts for `*.sites.example.com` under your chosen [subdomain roots](#choosing-tenant-subdomains). Reserve this namespace for these addresses. Use a lowercase DNS label of up to 48 characters. Slugs accept letters, digits and interior hyphens. Reserved names are refused.

```rust
// From a central route or command, after authorizing the change.
tenant.set_public_slug("north").await?;
let link = tenant.public_url("/orders").await?;
```

With `example.com` as the first root this builds a link to `north.sites.example.com/orders`. Assigning another slug retires `north` permanently. A competing claim fails and leaves the old address in place. Keep the registry, including retired rows, through backups and restores. Never reuse a primary key.

Public addresses resolve on the central writer even when tenant lookup caching is on. The request checks the address again after waiting for a pool. Requests already admitted keep their original scope. The original key-based host, custom domains and `tenant.url()` still work. Paths, API headers, queue identities and file names keep the internal key. Changing a slug doesn't revoke those routes. Authorize users separately, and keep cookies host-only or [scope sessions](#sessions).

## A domain of the tenant's own

To support custom domains such as `projects.acme.com`, implement `find_by_domain` on your tenant model. How you store domains is up to you; this example uses a `domain` column on `tenants`:

```rust
impl Tenantable for Tenant {
    async fn find_by_domain(domain: &str) -> laravel::Result<Option<Self>> {
        Tenant::query().filter(Tenant::domain.eq(domain)).first().await
    }
}
```

Any request whose host is not a central domain or a subdomain of one is passed to `find_by_domain`. If it returns `None`, the request gets a `404`. Only configured [central domains](/guide/central#where-central-code-runs) run your central application.

::: warning Trust the tenant's domain
Outside `local` and `testing`, Laravel only accepts requests for `APP_URL` and its subdomains, rejecting other hosts with `400` before tenant identification runs. Add each custom domain to your [trusted hosts](https://laravel.com/rust/docs/middleware#trusting-hosts).
:::

### Mixing subdomains and custom domains

You can give some tenants a custom domain while others use only their subdomain. Adding a custom domain keeps the original subdomain working.

With `example.com` as your [tenant subdomain root](#choosing-tenant-subdomains), Acme and Globex can each use either address in their row. Initech needs no custom domain.

| Tenant | Subdomain | Custom domain |
| --- | --- | --- |
| Acme | `acme.example.com` | `www.acmecorp.com` |
| Globex | `globex.example.com` | `portal.globex.com` |
| Initech | `initech.example.com` | None |

For `acme.example.com`, the package looks up the tenant key `acme`. For `www.acmecorp.com`, your `find_by_domain` method returns the same tenant. Both addresses reach Acme’s data. To serve a route on both, use `RequireTenant` without restricting the route to a specific host. Verify ownership before assigning a custom domain and keep each hostname unique across tenants.

To [generate links](/guide/files-and-urls#canonical-subdomains) with the custom domain, return it from `domain()` on the same tenant model. For example, `tenant.url("/projects")` then uses `www.acmecorp.com` for Acme. Return `None` for Initech and its links use `initech.example.com`.

## A header that names the tenant

API clients calling your central domain can specify a tenant in a request header. Configure the header name with `TENANCY_HEADER`:

```ini
TENANCY_HEADER=X-Tenant
```

Requests to `api` routes on a central domain with `X-Tenant: acme` will run as `acme`, and an unknown tenant key returns `404`. When `TENANCY_HEADER` is unset, headers are ignored.

Header identification only applies to `api` routes. On `web` routes, browsers send cookies and sessions automatically, so letting a header pick the tenant would allow a cross-site request to aim an active session at another tenant's data.

::: danger A header is a claim, not proof
Any client can send any header value. Identification only selects the tenant's database; your routes must still verify that the authenticated caller is allowed to access that tenant.
:::

## The page that made the request

A frontend hosted on a tenant's domain (such as a single-page app at `acme.com`) can call an API on your central domain without sending a custom tenant header. Browsers send the page's origin in the `Origin` header, and the package can identify the tenant from it:

```ini
TENANCY_ORIGIN=true
```

With this enabled, an `api` request to your central domain from `https://acme.com` runs as the tenant that owns `acme.com`. The origin's host is matched the same way a request host is: either as a subdomain of a central domain or through [`find_by_domain`](#a-domain-of-the-tenant-s-own).

| `Origin` header | Runs as |
| --- | --- |
| `https://acme.example.com` (where `acme` is a tenant) | The `acme` tenant |
| `https://acme.com` (owned by a tenant) | That tenant |
| An unknown host | Rejected with `404` |
| A malformed value (such as one with a path or username) | Rejected with `404` |
| A central domain, `null`, or missing `Origin` | Central |

If `TENANCY_HEADER` is also enabled, a request may send both headers. When both name a tenant, they must match; otherwise the request returns `404`, preventing a page on one tenant's domain from targeting another tenant via the header. Like `TENANCY_HEADER`, `Origin` identification only applies to `api` routes, never `web` routes.

Only enable `TENANCY_ORIGIN` if your central API is meant to serve tenant frontends. When enabled, any origin that is not a central domain or a known tenant returns `404` (even with a valid tenant header), including third-party sites, mobile webview origins like `capacitor://localhost`, and local dev servers like `http://localhost:5173`. Add your own frontend hosts to `TENANCY_CENTRAL_DOMAINS` or assign them to the tenants they belong to.

Responses include `Vary: Origin` (and your `TENANCY_HEADER` if configured) so CDNs and caches keep separate copies per tenant instead of serving one tenant's response to another.

::: danger An origin is a claim, not proof
Browsers cannot spoof `Origin`, but non-browser HTTP clients can send any `Origin` header they like. As with `TENANCY_HEADER`, your routes must still authorize the caller for that tenant.
:::

## A path that names the tenant

To identify tenants from a URL path segment (such as `/acme/projects`), attach `IdentifyTenantByPath` to those routes:

```rust
use tenancy::http::IdentifyTenantByPath;

route.prefix("/{tenant}").middleware(IdentifyTenantByPath).group(|route| {
    route.get("/projects", projects::index);
});
```

The middleware reads the `{tenant}` route parameter and returns `404` if no matching tenant exists. Handlers inside the group still receive `tenant` as a route parameter.

You can put a fixed segment before `{tenant}` to keep tenant URLs separate from central routes. For the same projects route, choose the prefix that fits your application.

| Route prefix | URL for `acme` |
| --- | --- |
| `/{tenant}` | `/acme/projects` |
| `/t/{tenant}` | `/t/acme/projects` |
| `/tenant/{tenant}` | `/tenant/acme/projects` |

If you use `/{tenant}`, [reserve keys](#reserved-keys) that would conflict with your central routes.

Place `IdentifyTenantByPath` ahead of any other route middleware such as `Authenticate`. Middleware that runs before it runs in the central context.

If a request arrives on one tenant's domain with a path naming a different tenant, it returns `404`.

::: warning Middleware in the `web` group runs before the tenant is known
The `web` middleware group runs before route middleware, so with path identification it runs in the central context. A `web` middleware that loads the authenticated user (such as an Inertia middleware sharing the user) will load the central user, and Laravel caches that user for the rest of the request. If each tenant has its own users, load the user inside your handlers instead, or use subdomain identification.
:::

### A path that isn't the key

By default, the path holds the tenant's key. To keep a key that never changes, such as a ULID in lowercase, and show a slug that can, implement `find_by_path` on your tenant model:

```rust
impl Tenantable for Tenant {
    async fn find_by_path(segment: &str) -> laravel::Result<Option<Self>> {
        Tenant::query().filter(Tenant::slug.eq(segment)).first().await
    }
}
```

The route parameter is still called `{tenant}`, and the tenant's key no longer works in its path. Give the column a unique index. A slug follows the same rules as a key: lowercase letters, digits, `-`, and `_`, at most 48 characters, and not [reserved](#reserved-keys). Anything else gets a `404` without a lookup, so [check slugs](/guide/tenants#validating-keys-at-sign-up) with the `TenantKey` rule before you save them.

Subdomains and the tenant header still use the key. With `TENANCY_LOOKUP_CACHE`, an old slug can keep reaching its tenant for that many seconds, so wait at least that long before you give it to another tenant.

### Sessions with path identification

Because every tenant shares your central domain in path mode, they share the same cookie and central session. A user who signs in at `/acme` stays signed in at `/globex`.

That is what you want if users are central and belong to multiple tenants. If each tenant has its own `users` table, it is a security bug: user `1` at `/globex` is a different person. Add `ScopeSessions` right after `IdentifyTenantByPath` so a session started under one tenant's path is replaced with a fresh, empty session on any other tenant's path:

```rust
use tenancy::http::{IdentifyTenantByPath, ScopeSessions};

route.prefix("/{tenant}").middleware((IdentifyTenantByPath, ScopeSessions)).group(|route| {
    route.get("/projects", projects::index);
});
```

When a user changes their password, Laravel ends their other sessions, by user ID. With path identification and the `database` session driver, every tenant's sessions share your central `sessions` table, so a password change at `/acme` also ends the sessions of user `1` at `/globex`. It signs those users out, and reveals nothing. Laravel doesn't let a package scope that yet.

Scoped sessions are also rejected on any route whose `{tenant}` parameter does not match the session's tenant, and on any route behind `RequireCentral`. Make sure your central routes use `RequireCentral` when scoping sessions this way: otherwise, a central route that happens to have a `{tenant}` parameter (such as `route.resource("tenants", ..)`) would accept a session belonging to that tenant.

## Choosing tenant subdomains

With `TENANCY_CENTRAL_DOMAINS=example.com,admin.example.com,shops.example.com`, set `TENANCY_SUBDOMAIN_ROOTS=shops.example.com` to accept `acme.shops.example.com` without also issuing subdomains under the other hosts. List central hosts without ports, canonical first. Exact central hosts still win and custom domains still use your lookup. Leave the setting unset to use every central host.

## Flashing after logout

On a web route, call this after either logout method succeeds and before flashing anything.

```rust
auth.logout_current_device().await?;
tenancy::http::reset_session()?;
session.flash("status", "Signed out");
```

The reset invalidates the session again and stamps only the verified request owner. It works on tenant hosts, centrally and under paths using `ScopeSessions`. A nested run for another tenant cannot reset the request's session.

## Returning a result from a central callback

When your callback runs on a central host, its session cannot stand in for the browser's tenant session. To pass back a small result, add a central migration.

```rust
pub async fn migrate(tx: &mut laravel::db::Transaction<'_>) -> laravel::Result<()> {
    tenancy::handoff::migrate(tx).await
}
```

1. On a scoped tenant web route, call `let reference = tenancy::handoff::begin(&session, "connect").await?;`. Keep this opaque value in your provider state. A new start for the same purpose replaces the browser marker.
2. In a central callback, validate the provider state and response first. Call `tenancy::handoff::complete(&reference, "connect", result).await?`. Only the first completion succeeds. Send the browser to a tenant route you chose from trusted data.
3. In that tenant's original session, call `tenancy::handoff::take::<MyResult>(&session, &reference, "connect").await?`. Only the request that deletes the completed row gets the value. Decide separately whether the result permits a login.

Use a fixed purpose per result type. Work outside central transactions. The encrypted result expires five minutes after the start. The next start cleans expired rows. A wrong browser, changed session ID, tenant or purpose cannot claim the row. A claim stays spent if decoding fails or the request stops after deletion. Start again if delivery is uncertain. Keep references, state and payloads out of logs.

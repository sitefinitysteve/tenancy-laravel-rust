# Tenant identification

Identification is how the package decides which tenant an incoming request belongs to. The service provider installs the middleware automatically and identifies tenants by subdomain out of the box. You can also identify tenants by custom domain, API request header, `Origin` header, or URL path.

## How a request is identified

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
| Any other host | The tenant that owns the domain (if you [store custom domains](#a-domain-of-the-tenants-own)), or `404` |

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

A request that names a reserved key by subdomain, path, or header returns `404` before any database lookup. Custom domains matched through [`find_by_domain`](#a-domain-of-the-tenants-own) are not affected.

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

With this enabled, an `api` request to your central domain from `https://acme.com` runs as the tenant that owns `acme.com`. The origin's host is matched the same way a request host is: either as a subdomain of a central domain or through [`find_by_domain`](#a-domain-of-the-tenants-own).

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

Place `IdentifyTenantByPath` ahead of any other route middleware such as `Authenticate`. Middleware that runs before it runs in the central context.

If a request arrives on one tenant's domain with a path naming a different tenant, it returns `404`.

::: warning Middleware in the `web` group runs before the tenant is known
The `web` middleware group runs before route middleware, so with path identification it runs in the central context. A `web` middleware that loads the authenticated user (such as an Inertia middleware sharing the user) will load the central user, and Laravel caches that user for the rest of the request. If each tenant has its own users, load the user inside your handlers instead, or use subdomain identification.
:::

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

# Tenant identification

Identification is deciding which tenant a request belongs to. The package installs the middleware for you, and identifies a tenant by its subdomain. A tenant may also have a domain of its own, and API clients may name the tenant in a header or by the page they're called from.

## How a request is identified

Your central domains are the hosts that serve your central application: your marketing site, your sign-up page, your admin. By default there's one, the host of `APP_URL`. Set `TENANCY_CENTRAL_DOMAINS` to name them yourself:

```ini
TENANCY_CENTRAL_DOMAINS=example.com,www.example.com
```

With `example.com` as a central domain:

| Request to | Runs as |
| --- | --- |
| `example.com` | Central |
| `acme.example.com`, and `acme` is a tenant | The tenant `acme` |
| `nobody.example.com`, and `nobody` isn't a tenant | Nothing. The response is a `404` |
| Any other host | The tenant that owns the domain, if you [store tenants' domains](#a-domain-of-the-tenants-own). Otherwise nothing. The response is a `404` |

The third row is the important one. A subdomain that isn't a tenant never falls through to your central routes.

A central domain is always central. With both `example.com` and `admin.example.com` as central domains, a tenant whose key is `admin` doesn't take over `admin.example.com`. Reserve such names when you let people choose their own key, since that tenant couldn't be reached by its subdomain.

Laravel already trusts every subdomain of `APP_URL`, so subdomain tenancy needs no [trusted hosts](https://laravel.com/rust/docs/middleware#trusting-hosts) configuration.

## Where identification runs

The provider adds `IdentifyTenant` to your global middleware, so it runs on every request: the routes in your `web` and `api` groups, a package's routes, and routes in no group. No route on a tenant's domain runs as the [central application](/guide/central).

It runs after Laravel's own global middleware, which reject a host you don't trust before anything is looked up for it, and ahead of the `web` group, which starts the session. With the database session driver, a tenant's session belongs in the tenant's database.

Global middleware you append yourself run after it, as the request's tenant. Ones you `prepend` run around it, in the central context.

## Remembering the tenant

Each request looks its tenant up in your central database. To skip that query for a while, set how many seconds a tenant is remembered:

```ini
TENANCY_CACHE_SECONDS=30
```

Each process remembers the tenants its requests named, so a change to a tenant, such as taking it [down for maintenance](/guide/tenants#maintenance-mode), renaming it, or deleting it, takes up to that long to reach every process. Queued jobs always look their tenant up afresh.

## Sessions

A session belongs to the tenant it began in. That holds whichever session driver you use:

- With `SESSION_DRIVER=database`, a tenant's sessions are rows in the tenant's own database. Add a `sessions` table to your [tenant migrations](/guide/migrations), and leave `SESSION_CONNECTION` unset, or every tenant's sessions go to one database.
- With the `cookie`, `redis`, and other drivers, every tenant's sessions are kept together. The package remembers in each session which tenant it began in. A request that brings a session to another tenant's domain, or to your central domain, gets a new, empty session instead, so a login at one tenant is never a login at another.

The provider installs that check in the `web` group. There's nothing to add.

A request that only reads goes on with the new, empty session, as a guest. A request that changes something, such as a `POST`, is refused with a `419`, the way a request with a stale forgery token is: it was written for the session it came with.

## Tenant routes and central routes

Identification alone doesn't stop a tenant's subdomain from serving your central pages, or your central domain from serving a tenant's. Say which is which with route middleware:

```rust
use tenancy::http::{RequireCentral, RequireTenant};

route.middleware(RequireCentral).group(|route| {
    route.get("/pricing", pricing::show);
});

route.middleware(RequireTenant).group(|route| {
    route.get("/projects", projects::index);
});
```

`RequireTenant` answers `404` in the central context, and `RequireCentral` answers `404` on a tenant's subdomain. A route with neither is served in both, which suits a page such as a login form that looks the same everywhere.

## A domain of the tenant's own

To let a tenant use its own domain, such as `projects.acme.com`, tell the package how to find the tenant that owns a domain. How you store domains is up to you. This keeps one in a column on the tenant:

```rust
impl Tenantable for Tenant {
    async fn find_by_domain(domain: &str) -> laravel::Result<Option<Self>> {
        Tenant::query().filter(Tenant::domain.eq(domain)).first().await
    }
}
```

A request to a host that isn't a central domain, or a subdomain of one, is matched with it. When it returns `None`, the host is nobody's, and the request gets a `404`. Only a [central domain](/guide/central#where-central-code-runs) runs your central application.

::: warning Trust the tenant's domain
Outside `local` and `testing`, Laravel only answers requests for `APP_URL` and its subdomains, and rejects any other host with a `400` before the request gets this far. Add each tenant's domain to your [trusted hosts](https://laravel.com/rust/docs/middleware#trusting-hosts).
:::

## A header that names the tenant

An API client that calls your central domain can name its tenant in a request header. Choose the header with `TENANCY_HEADER`:

```ini
TENANCY_HEADER=X-Tenant
```

A request to an `api` route on a central domain with `X-Tenant: acme` then runs as `acme`, and a request that names a tenant that doesn't exist gets a `404`. Without the setting, headers never identify a tenant.

The header is read on your `api` routes only. On a `web` route, a browser sends its cookies and session along, and a header that chose the tenant there would let any page that can set one choose whose data that session acts on.

::: danger A header is a claim, not proof
Anyone can send any header. Identifying the tenant only chooses the database. Your routes still have to check that the caller is allowed to act for that tenant, such as by authenticating a token that belongs to it.
:::

## The page that made the request

A frontend served from a tenant's domain, such as a single-page app at `acme.com`, can call an API on your central domain without naming the tenant at all. The browser sends the page's address in the `Origin` header, and the package can identify the tenant from it:

```ini
TENANCY_ORIGIN=true
```

A request to an `api` route on a central domain from a page at `https://acme.com` then runs as the tenant that owns `acme.com`. The origin's host is matched the way a request's host is: a tenant's subdomain of a central domain, or a [domain of its own](#a-domain-of-the-tenants-own).

| `Origin` | Runs as |
| --- | --- |
| `https://acme.example.com`, and `acme` is a tenant | The tenant `acme` |
| `https://acme.com`, and a tenant owns it | That tenant |
| A host that's nobody's | Nothing. The response is a `404` |
| Anything a browser wouldn't send, such as a path or a user name | Nothing. The response is a `404` |
| A central domain, `null`, or no `Origin` | Central |

With `TENANCY_HEADER` set too, a request may carry both. When both name a tenant, they must name the same one. Otherwise the response is a `404`, so a page on one tenant's domain can't act for another by setting the header. Like the header, the origin is read on your `api` routes only, and never on a `web` route.

Turn it on only when your central API exists to serve tenants' frontends. With it on, any origin that isn't a central domain or a tenant's gets a `404`, even with a valid header: a page on someone else's site, a mobile app's `capacitor://localhost`, and a dev server such as `http://localhost:5173`. Add the hosts your own frontends run on to `TENANCY_CENTRAL_DOMAINS`, or give them to the tenants they belong to.

Each response then carries `Vary: Origin`, and `Vary` with your `TENANCY_HEADER` too, so a cache or CDN in front of your API keeps a copy for each tenant instead of serving one tenant's response to another.

::: danger An origin is a claim, not proof
A browser can't lie about the page it's on, but any other client can send any `Origin`. As with the header, your routes still have to check that the caller may act for the tenant.
:::

## A path that names the tenant

To carry the tenant in the path, as in `/acme/projects`, add `IdentifyTenantByPath` to those routes yourself:

```rust
use tenancy::http::IdentifyTenantByPath;

route.prefix("/{tenant}").middleware(IdentifyTenantByPath).group(|route| {
    route.get("/projects", projects::index);
});
```

The tenant is the route's `{tenant}` parameter, and a path that names no tenant gets a `404`. Handlers in the group receive `tenant` as a route parameter.

Put `IdentifyTenantByPath` ahead of any other middleware on those routes, such as `Authenticate`. Middleware that run before it run in the central context.

A request to one tenant's domain for a path that names another tenant gets a `404`.

::: warning Middleware in the `web` group run before the tenant is known
The `web` group runs before route middleware, so with path identification it runs in the central context. A `web` middleware that reads the signed-in user, as an Inertia middleware that shares it does, reads the central user, and Laravel remembers that user for the rest of the request. When each tenant has users of its own, read the user in your handlers instead, or identify tenants by subdomain.
:::

### Sessions with path identification

Every tenant shares your central domain this way, so they share its cookie and its session, which is kept in the central database. A user who signs in at `/acme` is still signed in at `/globex`.

That's right when your users are central and belong to several tenants. When each tenant has users of its own, it's wrong: user `1` at `/globex` is someone else. Add `ScopeSessions` after the middleware that identifies the tenant, and a session that began under another tenant's path is replaced with a new, empty one:

```rust
use tenancy::http::{IdentifyTenantByPath, ScopeSessions};

route.prefix("/{tenant}").middleware((IdentifyTenantByPath, ScopeSessions)).group(|route| {
    route.get("/projects", projects::index);
});
```

Such a session is also refused on every route whose `{tenant}` parameter isn't its tenant, and on every route behind `RequireCentral`. Put your central routes behind `RequireCentral` when you scope sessions this way. A central route without it, whose own parameter happens to be called `{tenant}`, as `route.resource("tenants", ..)` makes it, would take the session of the tenant it names.

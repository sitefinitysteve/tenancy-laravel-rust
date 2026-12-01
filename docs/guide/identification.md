# Tenant identification

Identification is deciding which tenant a request belongs to. The package installs the middleware for you, and identifies a tenant by its subdomain. A tenant may also have a domain of its own, and API clients may name the tenant in a header.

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
| Any other host | The tenant that owns the domain, if you [store tenants' domains](#a-domain-of-the-tenants-own). Otherwise central |

The third row is the important one. A subdomain that isn't a tenant never falls through to your central routes.

Laravel already trusts every subdomain of `APP_URL`, so subdomain tenancy needs no [trusted hosts](https://laravel.com/rust/docs/middleware#trusting-hosts) configuration.

## Where identification runs

The provider adds `IdentifyTenant` to the front of the `web` and `api` middleware groups. It has to be first: the `web` group starts the session, and with the database session driver, a tenant's session belongs in the tenant's database.

::: warning Sessions and the database driver
With `SESSION_DRIVER=database`, a tenant's requests read and write the `sessions` table in the tenant's database, so add a `sessions` table to your [tenant migrations](/guide/migrations). Leave `SESSION_CONNECTION` unset, or every tenant's sessions go to one database.
:::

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

A request to a host that isn't a central domain, or a subdomain of one, is matched with it. When it returns `None`, the request runs in the central context.

::: warning Trust the tenant's domain
Outside `local` and `testing`, Laravel only answers requests for `APP_URL` and its subdomains, and rejects any other host with a `400` before the request gets this far. Add each tenant's domain to your [trusted hosts](https://laravel.com/rust/docs/middleware#trusting-hosts).
:::

## A header that names the tenant

An API client that calls your central domain can name its tenant in a request header. Choose the header with `TENANCY_HEADER`:

```ini
TENANCY_HEADER=X-Tenant
```

A request to a central domain with `X-Tenant: acme` then runs as `acme`, and a request that names a tenant that doesn't exist gets a `404`. Without the setting, headers never identify a tenant.

::: danger A header is a claim, not proof
Anyone can send any header. Identifying the tenant only chooses the database. Your routes still have to check that the caller is allowed to act for that tenant, such as by authenticating a token that belongs to it.
:::

## A path that names the tenant

To carry the tenant in the path, as in `/acme/projects`, add `IdentifyTenantByPath` to those routes yourself:

```rust
use tenancy::http::IdentifyTenantByPath;

route.prefix("/{tenant}").middleware(IdentifyTenantByPath).group(|route| {
    route.get("/projects", projects::index);
});
```

The tenant is the first segment of the path, and a path that names no tenant gets a `404`. Handlers in the group receive `tenant` as their first route parameter.

Every tenant shares your central domain this way, so they share its cookies. The session starts before route middleware runs, so it's kept in the central database, not the tenant's.

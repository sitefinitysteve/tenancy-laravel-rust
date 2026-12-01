# Tenant identification

Identification is deciding which tenant a request belongs to. The package does it by subdomain, and installs the middleware for you.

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
| Any other host | Central |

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

## Not yet supported

Identifying a tenant by a custom domain of its own, by a path segment, or by a request header isn't implemented yet.

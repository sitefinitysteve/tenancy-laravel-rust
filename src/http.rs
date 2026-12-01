//! The middleware that decide which tenant a request belongs to.

use laravel::http::{Middleware, Next, Request, Response};

use crate::scope;
use crate::tenancy::Tenancy;

/// Identifies the request's tenant, and runs the rest of the request as that tenant.
///
/// The provider adds this to the front of the `web` and `api` groups, ahead of the session, so you
/// don't add it yourself. With `example.com` as a central domain:
///
/// - A request to `acme.example.com` runs as the tenant whose key is `acme`. A subdomain that isn't
///   a tenant gets a `404`, and never reaches a central route.
/// - A request to any other host runs as the tenant that
///   [`find_by_domain`](crate::Tenantable::find_by_domain) returns for it, if you've implemented it.
/// - A request to a central domain that carries the header named by `TENANCY_HEADER` runs as the
///   tenant whose key is the header's value, and gets a `404` when there's no such tenant.
/// - Any other request runs in the central context.
#[derive(Debug, Clone, Copy)]
pub struct IdentifyTenant;

impl Middleware for IdentifyTenant {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let tenancy = Tenancy::resolve().await;
        let host = request.host().to_ascii_lowercase();

        let tenant = if let Some(key) = tenancy.subdomain(&host) {
            Some(
                (tenancy.catalog.find)(key)
                    .await?
                    .ok_or_else(|| laravel::abort(404))?,
            )
        } else if !tenancy.central_domains().contains(&host) {
            (tenancy.catalog.find_by_domain)(host).await?
        } else if let Some(key) = tenancy
            .config
            .header
            .as_deref()
            .and_then(|header| request.header(header))
        {
            Some(
                (tenancy.catalog.find)(key.to_owned())
                    .await?
                    .ok_or_else(|| laravel::abort(404))?,
            )
        } else {
            None
        };
        let Some(tenant) = tenant else {
            return Ok(next.run(request).await);
        };

        Ok(scope::bind(tenancy.bind_entry(&tenant), next.run(request)).await)
    }
}

/// Lets a request through only when it belongs to a tenant, and answers `404` otherwise.
///
/// ```ignore
/// use tenancy::http::RequireTenant;
///
/// route.middleware(RequireTenant).group(|route| {
///     route.get("/projects", projects::index);
/// });
/// ```
#[derive(Debug, Clone, Copy)]
pub struct RequireTenant;

impl Middleware for RequireTenant {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        laravel::abort_unless(scope::current().is_some(), 404)?;

        Ok(next.run(request).await)
    }
}

/// Lets a request through only in the central context, and answers `404` on a tenant's domain.
///
/// ```ignore
/// use tenancy::http::RequireCentral;
///
/// route.middleware(RequireCentral).group(|route| {
///     route.get("/pricing", pricing::show);
/// });
/// ```
#[derive(Debug, Clone, Copy)]
pub struct RequireCentral;

impl Middleware for RequireCentral {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        laravel::abort_unless(scope::current().is_none(), 404)?;

        Ok(next.run(request).await)
    }
}

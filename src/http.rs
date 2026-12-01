//! The middleware that decide which tenant a request belongs to.

use laravel::http::{Middleware, Next, Request, Response};

use crate::scope;
use crate::tenancy::Tenancy;

/// Identifies the request's tenant from its host, and runs the rest of the request as that tenant.
///
/// The provider adds this to the front of the `web` and `api` groups, ahead of the session, so you
/// don't add it yourself. A request to `acme.example.com`, where `example.com` is one of your
/// central domains, runs as the tenant whose key is `acme`. A request to a central domain runs in
/// the central context. A request to a subdomain that isn't a tenant gets a `404`, and never
/// reaches a central route.
#[derive(Debug, Clone, Copy)]
pub struct IdentifyTenant;

impl Middleware for IdentifyTenant {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let tenancy = Tenancy::resolve().await;
        let Some(key) = tenancy.subdomain(&request.host()) else {
            return Ok(next.run(request).await);
        };
        let Some(tenant) = (tenancy.catalog.find)(key).await? else {
            return Err(laravel::abort(404));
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

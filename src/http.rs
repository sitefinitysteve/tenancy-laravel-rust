//! The middleware that decide which tenant a request belongs to.

use std::ops::Deref;

use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::http::{Middleware, Next, Request, Response};

use crate::scope;
use crate::tenancy::Tenancy;
use crate::tenant::Tenantable;

/// The request's tenant, as a handler argument.
///
/// ```ignore
/// use tenancy::Current;
///
/// pub async fn show(tenant: Current<Tenant>) -> laravel::Result<Json<Settings>> {
///     tracing::info!(tenant = %tenant.slug, "Showing settings");
///     // ...
/// }
/// ```
///
/// A request that belongs to no tenant gets a `404`, so a handler that takes this needs no
/// [`RequireTenant`] in front of it.
#[derive(Debug, Clone)]
pub struct Current<T>(pub T);

impl<T> Deref for Current<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Tenantable, S: Send + Sync> FromRequestParts<S> for Current<T> {
    type Rejection = laravel::Error;

    async fn from_request_parts(_parts: &mut Parts, _state: &S) -> laravel::Result<Self> {
        T::current()
            .await?
            .map(Self)
            .ok_or_else(|| laravel::abort(404))
    }
}

/// Identifies the request's tenant, and runs the rest of the request as that tenant.
///
/// The provider adds this to your global middleware, so it runs on every request, whichever
/// group its route is in, and ahead of the session. You don't add it yourself. With `example.com`
/// as a central domain:
///
/// - A request to `acme.example.com` runs as the tenant whose key is `acme`. A subdomain that isn't
///   a tenant gets a `404`, and never reaches a central route.
/// - A request to any other host runs as the tenant that
///   [`find_by_domain`](crate::Tenantable::find_by_domain) returns for it, if you've implemented it.
/// - A request to an `api` route on a central domain that carries the header named by
///   `TENANCY_HEADER` runs as the tenant whose key is the header's value, and gets a `404` when
///   there's no such tenant. A header never names the tenant on a `web` route, where a browser's
///   cookies and session come along with it.
/// - Any other request runs in the central context.
#[derive(Debug, Clone, Copy)]
pub struct IdentifyTenant {
    by: By,
}

/// What a request's tenant is identified by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    Host,
    Header,
}

impl IdentifyTenant {
    /// For every request: the tenant its host names.
    pub(crate) const BY_HOST: Self = Self { by: By::Host };

    /// For the `api` group: the tenant a header names, on a central domain.
    pub(crate) const BY_HEADER: Self = Self { by: By::Header };
}

impl Middleware for IdentifyTenant {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let tenancy = Tenancy::resolve().await;
        // `acme.example.com.` is the same host as `acme.example.com`.
        let host = request.host().trim_end_matches('.').to_ascii_lowercase();
        // A central domain is central even when it's also a subdomain of another central domain,
        // so no tenant can take it over by having its first label as a key.
        let central = tenancy.central_domains().contains(&host);

        let tenant = match self.by {
            By::Header => {
                let header = tenancy.config.header.as_deref().filter(|_| central);

                match header.and_then(|header| request.header(header)) {
                    Some(key) => Some(tenancy.find_or_404(key).await?),
                    None => None,
                }
            }
            By::Host if central => None,
            By::Host => match tenancy.subdomain(&host) {
                Some(key) => Some(tenancy.find_or_404(&key).await?),
                None => tenancy.find_by_domain(&host).await?,
            },
        };

        match tenant {
            Some(tenant) => scope::bind(tenancy.bound(&tenant).await?, next, request).await,
            // Where central has a connection of its own, only a request to a central domain is
            // put on it. Any other host that names no tenant stays on the default connection.
            None if self.by == By::Host && central && scope::central_is_named() => {
                Ok(scope::bind_central(next, request).await)
            }
            None => Ok(next.run(request).await),
        }
    }
}

/// Identifies the request's tenant from the `{tenant}` parameter of its route, as in
/// `/acme/projects`.
///
/// Unlike [`IdentifyTenant`], this one is yours to add, to the routes that carry the tenant in
/// their path:
///
/// ```ignore
/// use tenancy::http::IdentifyTenantByPath;
///
/// route.prefix("/{tenant}").middleware(IdentifyTenantByPath).group(|route| {
///     route.get("/projects", projects::index);
/// });
/// ```
///
/// A path that names no tenant gets a `404`. Every tenant shares your central domain this way, so
/// they share its cookies, and the session, which starts before route middleware runs, is kept in
/// the central database.
#[derive(Debug, Clone, Copy)]
pub struct IdentifyTenantByPath;

impl Middleware for IdentifyTenantByPath {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let tenancy = Tenancy::resolve().await;
        let key = request
            .current_route()
            .and_then(|route| route.param("tenant").map(str::to_owned))
            .ok_or_else(|| laravel::abort(404))?;
        let tenant = tenancy.find_or_404(&key).await?;

        scope::bind(tenancy.bound(&tenant).await?, next, request).await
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
        // A session kept under a tenant's path, with [`ScopeSessions`], has no business here,
        // whatever the route's parameters are called.
        if let Ok(session) = request.session()
            && session.exists(PATH_OWNER)
        {
            replace_session(&request)?;
        }

        Ok(next.run(request).await)
    }
}

/// The session value that names the tenant whose domain the session began on.
const HOST_OWNER: &str = "_tenant";

/// The session value that names the tenant whose path the session began under.
const PATH_OWNER: &str = "_tenant_path";

/// Replaces the request's session, which began somewhere else, with a new, empty one.
///
/// A request that only reads goes on as a guest. One that changes something was written for the
/// session it came with, forgery token and all, so it's refused, the way a request with a stale
/// token is.
fn replace_session(request: &Request) -> laravel::Result<()> {
    request.session()?.invalidate()?;
    let reads = matches!(request.method().as_str(), "GET" | "HEAD" | "OPTIONS");

    laravel::abort_unless(reads, 419)
}

/// Starts a new, empty session when the request's session belongs to another tenant than `owner`
/// names, and names the current tenant there.
fn scope_session(request: &Request, owner: &str) -> laravel::Result<()> {
    let Ok(session) = request.session() else {
        return Ok(());
    };
    let tenant = scope::key();
    if session.get::<String>(owner) != tenant {
        // A session that holds only what every new session has keeps nothing from anyone. A
        // sign-in is kept under `_auth`, so it counts as something.
        let held = session
            .all()
            .keys()
            .any(|key| !matches!(key.as_str(), "_token" | "_flash" | "_previous"));
        if held {
            replace_session(request)?;
        }
        if let Some(tenant) = &tenant {
            session.put(owner, tenant);
        }
    }

    Ok(())
}

/// Keeps a session on the domain of the tenant it began on.
///
/// A session store such as Redis, or the session cookie itself, holds every tenant's sessions
/// together. Without a check, a session that began at one tenant, with its login, would be
/// honoured at another tenant, or at your central domain, by anyone who sends its cookie there.
///
/// The provider adds this to the `web` group, after the session starts and before the request
/// forgery check, so one tenant's forgery token isn't accepted at another either.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ScopeSessionsToDomain;

impl Middleware for ScopeSessionsToDomain {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        scope_session(&request, HOST_OWNER)?;

        // A session kept under one tenant's path, with [`ScopeSessions`], belongs to the routes
        // under that path and nowhere else. This runs before the path's tenant is identified, so
        // it goes by the route's `{tenant}` parameter, which is what identifies it.
        if let Ok(session) = request.session()
            && let Some(owner) = session.get::<String>(PATH_OWNER)
        {
            let named = request
                .current_route()
                .and_then(|route| route.param("tenant").map(str::to_owned));
            if named.as_deref() != Some(owner.as_str()) {
                replace_session(&request)?;
            }
        }

        Ok(next.run(request).await)
    }
}

/// Keeps a session in the tenant whose path it began under.
///
/// Sessions are already kept apart for tenants that have a domain or subdomain each, so this is
/// for routes identified with [`IdentifyTenantByPath`]. Those tenants share one domain, one
/// cookie, and so one session: a user who signs in at `/acme` is still signed in at `/globex`.
/// That's what you want when your users are central and belong to several tenants. When each
/// tenant has users of its own, it isn't, because user `1` is someone else there. Add this after
/// the middleware that identifies the tenant, and a session that began under another tenant's path
/// is replaced with a new, empty one:
///
/// ```ignore
/// use tenancy::http::{IdentifyTenantByPath, ScopeSessions};
///
/// route.prefix("/{tenant}").middleware((IdentifyTenantByPath, ScopeSessions)).group(|route| {
///     // ...
/// });
/// ```
#[derive(Debug, Clone, Copy)]
pub struct ScopeSessions;

impl Middleware for ScopeSessions {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        // A session that began on this tenant's own domain is this tenant's already.
        let on_own_domain = request
            .session()
            .is_ok_and(|session| session.get::<String>(HOST_OWNER) == scope::key());
        if !on_own_domain {
            scope_session(&request, PATH_OWNER)?;
        }

        Ok(next.run(request).await)
    }
}

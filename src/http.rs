//! The middleware that decide which tenant a request belongs to.

use std::any::type_name;
use std::ops::Deref;

use laravel::axum::extract::{FromRequestParts, OptionalFromRequestParts};
use laravel::axum::http::HeaderMap;
use laravel::axum::http::header::{HeaderValue, VARY};
use laravel::axum::http::request::Parts;
use laravel::http::{Middleware, Next, Request, Response};
use laravel::rate_limit::Limit;
use laravel::routing::RouteInfo;
use laravel::session::Session;

use crate::scope::{self, Bound};
use crate::tenancy::Tenancy;
use crate::tenant::{Entry, TenantOperations as _, Tenantable};

/// The error for a request that names no tenant there is, or one that isn't taking requests yet.
/// It responds with a `404 Not Found`.
///
/// An unknown key, a [reserved](crate::is_reserved) one, a pending tenant, and a header that names
/// two tenants all get this same error, so a response never says which it was. Render your own
/// page for it in `with_errors`:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # use laravel::{view,view::data};
/// # async fn example(errors: &mut laravel::errors::Errors) -> laravel::Result<()> {
/// errors.render(|_: &tenancy::http::TenantNotFound, _request, status| {
///     Some((status, view("errors/no-workspace", data! {})).into_response())
/// });
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error, laravel::errors::Status)]
#[error("Not Found")]
#[status(404)]
pub struct TenantNotFound;

/// The error for a request to a tenant that's down for maintenance. It responds with a
/// `503 Service Unavailable`, and isn't reported, since a tenant is put down on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error, laravel::errors::Status)]
#[error("Service Unavailable")]
#[status(503)]
pub struct TenantDownForMaintenance;

/// The request's tenant, as a handler argument.
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
/// # impl Tenantable for Tenant {}
/// # #[laravel::model::model]
/// # pub struct Project { pub id: i64, pub name: String }
/// # type Settings = String;
/// use tenancy::http::Current;
///
/// pub async fn show(tenant: Current<Tenant>) -> laravel::Result<Json<Settings>> {
///     tracing::info!(tenant = %tenant.slug, "Showing settings");
///     Ok(Json("configured".to_owned()))
/// }
/// # fn main() {}
/// ```
///
/// A request that belongs to no tenant gets a `404`, so a handler that takes this needs no
/// [`RequireTenant`] in front of it. On a route that serves both your central domains and your
/// tenants, take `Option<Current<Tenant>>`: it's `None` in the central context.
///
/// It serializes as the tenant itself, so it can go straight into a view's or a page's props.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(transparent)]
pub struct Current<T>(pub T);

impl<T> Current<T> {
    /// Returns the tenant.
    #[must_use]
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> Deref for Current<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> AsRef<T> for Current<T> {
    fn as_ref(&self) -> &T {
        &self.0
    }
}

impl<T: Tenantable, S: Send + Sync> FromRequestParts<S> for Current<T> {
    type Rejection = laravel::Error;

    async fn from_request_parts(_parts: &mut Parts, _state: &S) -> laravel::Result<Self> {
        T::current()
            .await?
            .map(Self)
            .ok_or_else(|| laravel::Error::from(TenantNotFound))
    }
}

impl<T: Tenantable, S: Send + Sync> OptionalFromRequestParts<S> for Current<T> {
    type Rejection = laravel::Error;

    // `None` only in the central context. A tenant that can't be read is still an error, never
    // taken for no tenant at all.
    async fn from_request_parts(_parts: &mut Parts, _state: &S) -> laravel::Result<Option<Self>> {
        Ok(T::current().await?.map(Self))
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
///   [`find_by_domain`](crate::Tenantable::find_by_domain) returns for it, and gets a `404` when
///   no tenant owns the host. Only a central domain runs the central application.
/// - A request to an `api` route on a central domain that carries the header named by
///   `TENANCY_HEADER` runs as the tenant whose key is the header's value, and gets a `404` when
///   there's no such tenant. A header never names the tenant on a `web` route, where a browser's
///   cookies and session come along with it.
/// - With `TENANCY_ORIGIN=true`, a request to an `api` route on a central domain without that
///   header runs as the tenant whose host is in its `Origin` header, matched as a request's host
///   is. An origin that's nobody's gets a `404`, and a central one runs centrally. A request
///   whose header and origin name different tenants gets a `404`. On a `web` route, the
///   `Origin` header names nobody.
/// - A request to a central domain runs in the central context.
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

        // What an `api` request on a central domain is identified by, besides its host.
        let mut vary = Vec::new();
        if self.by == By::Header && central {
            vary.extend(tenancy.config.header.as_deref());
            vary.extend(tenancy.config.origin.then_some("Origin"));
        }
        let vary = vary.join(", ");

        let responded = async {
            let mut public_slug = crate::slugs::from_host(&tenancy, &host);
            let tenant = match self.by {
                // On a tenant's own host, the host has already named the tenant.
                By::Header if !central => None,
                By::Header => {
                    let header = tenancy.config.header.as_deref();
                    let named = match header {
                        Some(header) => single(request.headers(), header)?,
                        None => None,
                    };
                    let origin = if tenancy.config.origin {
                        single(request.headers(), "origin")?
                    } else {
                        None
                    };
                    let origin = match origin {
                        Some(origin) => origin_host(origin)?
                            .filter(|origin| !tenancy.central_domains().contains(origin)),
                        None => None,
                    };

                    // With `stateful_api()`, `StartSession` ran in the central context ahead of
                    // this middleware. A header or origin must not bind that central session to a
                    // tenant, or let the request fall back to central.
                    if request.session().is_ok() && (named.is_some() || origin.is_some()) {
                        return Err(laravel::abort(403));
                    }

                    public_slug = origin
                        .as_deref()
                        .and_then(|host| crate::slugs::from_host(&tenancy, host));
                    match (named, origin) {
                        // When both name a tenant, they must name the same one. A page on one
                        // tenant's domain doesn't get to act for another by setting a header.
                        (Some(key), Some(origin)) => {
                            let tenant = tenancy.find_or_404(key).await?;
                            if !tenancy.find_by_host(&origin).await?.same_target(&tenant) {
                                return Err(laravel::Error::from(TenantNotFound));
                            }

                            Some(tenant)
                        }
                        (Some(key), None) => Some(tenancy.find_or_404(key).await?),
                        (None, Some(origin)) => Some(tenancy.find_by_host(&origin).await?),
                        (None, None) => None,
                    }
                }
                By::Host if central => None,
                By::Host => Some(tenancy.find_by_host(&host).await?),
            };

            match tenant {
                Some(tenant) => {
                    let bound = tenancy.bound(&tenant).await?;
                    if let Some(slug) = public_slug {
                        // A claim can be retired or the tenant moved while waiting for a pool.
                        let latest = crate::slugs::resolve(&tenancy, &slug).await?;
                        if !latest.same_target(&tenant) {
                            return Err(TenantNotFound.into());
                        }
                        scope::central_read(crate::provisioning::admit(&tenancy, &latest))
                            .await??;
                    }
                    scope::bind(bound, next, request).await
                }
                // With `TENANCY_STRICT`, nothing is central unless it's put there, and a request
                // to a central domain is.
                // An `api` request on a central domain that names no tenant runs centrally, so a
                // tenant's signed URL can't be brought there: whatever it was signed for, it was
                // signed for a tenant.
                None if self.by == By::Header
                    && central
                    && !crate::url::tenants_named(request.uri().query()).is_empty() =>
                {
                    Err(signed_for_a_tenant())
                }
                // A tenant's signed URL on a central domain is for a tenant identified by its
                // path, further in. Until then it runs on no connection, so a route that never
                // identifies one reads nothing central with its queries. On a `web` route the
                // session is read centrally first, and a route without a `{tenant}` is refused
                // before its handler runs; a route in neither group has no such check, so this is
                // what keeps its handler off central data. If no tenant was identified by the time
                // the response is ready, the response isn't given out either.
                None if central && !crate::url::tenants_named(request.uri().query()).is_empty() => {
                    if reaches_unidentified_route(&request) {
                        return Err(signed_for_a_tenant());
                    }
                    let response = scope::bind_nowhere(next, request).await;
                    if !scope::ever_bound() {
                        return Err(signed_for_a_tenant());
                    }

                    Ok(response)
                }
                None if self.by == By::Host && scope::strict() => {
                    Ok(scope::bind_central(next, request).await)
                }
                None => Ok(next.run(request).await),
            }
        }
        .await;

        // A response that a header or origin chose the tenant for says so in `Vary`, a `404` or a
        // `503` as much as a `200`, so a cache in front of the application never gives one
        // tenant's response, or its error, to a request from another.
        if vary.is_empty() {
            return responded;
        }
        match responded {
            Ok(mut response) => {
                if let Ok(value) = HeaderValue::from_str(&vary) {
                    response.headers_mut().append(VARY, value);
                }

                Ok(response)
            }
            Err(error) => Err(error.with_header(VARY, vary)),
        }
    }
}

/// The refusal for a tenant's signed URL brought where no tenant is identified.
fn signed_for_a_tenant() -> laravel::Error {
    laravel::abort_with(
        403,
        laravel::lang::get!("this link was signed for a tenant"),
    )
}

/// Whether `route`'s middleware identify a tenant on a central domain: by its path, or, in the
/// `api` group, by a header or `Origin` when `by_header` says one is turned on. At run time an
/// `api` route that can't tell refuses the link itself, before its handler.
pub(crate) fn identifies_tenant(route: &RouteInfo, by_header: bool) -> bool {
    // The `api` group asks for a header first, and refuses a tenant's link without one, so its
    // routes identify a tenant only by header, whatever else they do.
    if runs(route, type_name::<IdentifyTenant>()) {
        return by_header;
    }

    runs(route, type_name::<IdentifyTenantByPath>())
}

/// Whether `route` runs the middleware named `name`. Laravel lists each middleware of a tuple
/// apart, by its full type name.
fn runs(route: &RouteInfo, name: &str) -> bool {
    route.middleware.iter().any(|middleware| middleware == name)
}

/// Whether `route` answers `method`.
fn answers(route: &RouteInfo, method: &str) -> bool {
    route
        .methods
        .iter()
        .any(|answered| answered == "ANY" || answered.eq_ignore_ascii_case(method))
}

/// Whether a request could reach a route in neither group that doesn't identify a tenant: one
/// on a domain that matches the request's host, or on any host, whose path could match the
/// request's, or a fallback whose prefix could.
///
/// Global middleware run before Laravel picks the route, and Laravel doesn't say which it will
/// pick, so this doesn't try to: any such route that could answer the request refuses it, even
/// when Laravel would pick another route. A route in a group is checked by its group once it's
/// picked.
fn reaches_unidentified_route(request: &Request) -> bool {
    let method = request.method().as_str().to_owned();
    // Laravel's own host, as given, is what proves a route surely matches. Whether a route could
    // answer errs toward a match, so there the host is read as the package reads it.
    let given = request.host().to_owned();
    let host = given.trim_end_matches('.').to_ascii_lowercase();
    let path = request.uri().path().to_owned();

    crate::framework::with_routes(|routes| {
        let on_host = |route: &&RouteInfo| {
            route
                .domain
                .as_deref()
                .is_none_or(|domain| could_match_host(domain, &host))
        };
        // Laravel runs a fallback only when no route matches the path, for any method.
        let matched = routes
            .iter()
            .filter(on_host)
            .any(|route| !is_fallback(route) && surely_matches(route, &given, &path));

        // The routes Laravel lists don't say which are fallbacks, so one that might be is checked
        // both as a route and as a fallback.
        routes.iter().filter(on_host).any(|route| {
            !runs(route, type_name::<ReadSessionsCentrally>())
                && !identifies_tenant(route, true)
                && (could_answer(route, &method, &path)
                    || (is_fallback(route) && !matched && could_fall_back(route, &path)))
        })
    })
    // Without the routes to look at, there's no telling what could answer.
    .unwrap_or(true)
}

/// Whether `route` might be a fallback, which answers the paths under its prefix that no route
/// does, for any method.
fn is_fallback(route: &RouteInfo) -> bool {
    route.uri.ends_with("{fallback}")
}

/// Whether the fallback `route`'s prefix could start the path `path`: the root fallback's starts
/// every path.
fn could_fall_back(route: &RouteInfo, path: &str) -> bool {
    route
        .uri
        .strip_suffix("{fallback}")
        .is_some_and(|prefix| could_start(prefix, path))
}

/// Whether `route` matches `host` and `path` for certain, for a route written plainly: static
/// segments, and parameters that are whole segments, on any host or a plain domain. A route
/// written any other way isn't certain to match.
fn surely_matches(route: &RouteInfo, host: &str, path: &str) -> bool {
    let plain = |text: &str| {
        !text.is_empty()
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
    };
    let parameter = |text: &str| {
        text.strip_prefix('{')
            .and_then(|text| text.strip_suffix('}'))
            .is_some_and(|name| !name.is_empty() && !name.contains(['{', '}', '*', '?']))
    };

    let on_host = route.domain.as_deref().is_none_or(|domain| {
        let labels: Vec<&str> = domain.split('.').collect();
        let values: Vec<&str> = host.split('.').collect();
        labels.len() == values.len()
            && labels.iter().zip(&values).all(|(label, value)| {
                (parameter(label) && plain(value) && !value.contains(['.', '~']))
                    || (plain(label) && label.eq_ignore_ascii_case(value))
            })
    });
    let (Some(pattern), Some(path)) = (route.uri.strip_prefix('/'), path.strip_prefix('/')) else {
        return false;
    };
    let pattern: Vec<&str> = pattern.split('/').collect();
    let path: Vec<&str> = path.split('/').collect();

    on_host
        && pattern.len() == path.len()
        && pattern.iter().zip(&path).all(|(part, segment)| {
            (parameter(part) && !segment.is_empty()) || (plain(part) && part == segment)
        })
}

/// Whether the route could answer `method` and `path`: it answers the method, as Laravel lists
/// them, with `HEAD` for a `GET` route and `ANY` for every method, and its path pattern could
/// match.
fn could_answer(route: &RouteInfo, method: &str, path: &str) -> bool {
    answers(route, method) && could_match(&route.uri, path)
}

/// Whether `host` could match the route domain `domain`, such as `{account}.example.com`. A label
/// with a parameter in it matches any label.
fn could_match_host(domain: &str, host: &str) -> bool {
    let domain: Vec<&str> = domain.split('.').collect();
    let host: Vec<&str> = host.split('.').collect();

    domain.len() == host.len()
        && domain
            .iter()
            .zip(&host)
            .all(|(label, value)| label.contains('{') || label.eq_ignore_ascii_case(value))
}

/// The segments of a path or route pattern, after its leading `/`. Empty segments are kept: Laravel
/// can match a parameter to one, as in `//report` for `/{name}/report`.
fn segments(path: &str) -> Vec<&str> {
    path.strip_prefix('/').unwrap_or(path).split('/').collect()
}

/// Whether a segment of a route pattern could match the path segment `segment`. A segment with a
/// parameter in it, such as `{id}` or `invoice-{id}`, matches any segment, and so does one that
/// Laravel would percent-encode, which is compared encoded.
fn could_match_segment(pattern: &str, segment: &str) -> bool {
    let plain = pattern
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte));

    !plain || pattern == segment
}

/// Whether the path `path` could match the route pattern `pattern`. It errs toward a match: a
/// `{*rest}` matches whatever follows, a `{name?}` may be left out, and so may any segment after
/// it, and a path matches with or without a trailing `/`.
fn could_match(pattern: &str, path: &str) -> bool {
    matches_segments(pattern, path)
        || path
            .strip_suffix('/')
            .is_some_and(|path| matches_segments(pattern, path))
}

/// Whether the segments of `path` could match those of `pattern`, for [`could_match`].
fn matches_segments(pattern: &str, path: &str) -> bool {
    let pattern = segments(pattern);
    let path = segments(path);

    for (at, part) in pattern.iter().enumerate() {
        if part.contains("{*") {
            return true;
        }
        if part.contains("?}") {
            return path.len() >= at;
        }
        match path.get(at) {
            Some(segment) if could_match_segment(part, segment) => {}
            _ => return false,
        }
    }

    pattern.len() == path.len()
}

/// Whether the fallback prefix `prefix` could start the path `path`: the root fallback starts
/// every path.
fn could_start(prefix: &str, path: &str) -> bool {
    let prefix = segments(prefix.trim_end_matches('/'));
    let prefix = if prefix == [""] { Vec::new() } else { prefix };
    let path = segments(path);

    prefix.len() <= path.len()
        && prefix
            .iter()
            .zip(&path)
            .all(|(part, segment)| part.contains("{*") || could_match_segment(part, segment))
}

/// Whether the route the request matched identifies its tenant by path. A route can have a
/// `{tenant}` parameter without the middleware that identifies it, so its middleware are what's
/// checked.
fn identifies_by_path(request: &Request) -> bool {
    let Some(current) = request.current_route() else {
        return false;
    };
    let method = request.method().as_str().to_owned();

    crate::framework::with_routes(|routes| {
        let mut matched = routes
            .iter()
            .filter(|route| {
                route.uri == current.uri()
                    && route.handler == current.handler()
                    && route.domain.as_deref() == current.domain()
                    && answers(route, &method)
            })
            .peekable();

        matched.peek().is_some()
            && matched.all(|route| runs(route, type_name::<IdentifyTenantByPath>()))
    })
    .unwrap_or(false)
}

/// The one value of the request's header `name`, or `None` when it doesn't send one.
///
/// # Errors
///
/// Returns a `404` for a header sent more than once, or with bytes that aren't plain text. Either
/// could be read as naming more than one tenant, so neither is guessed at.
fn single<'r>(headers: &'r HeaderMap, name: &str) -> laravel::Result<Option<&'r str>> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(laravel::Error::from(TenantNotFound));
    }

    value
        .to_str()
        .map(Some)
        .map_err(|_| laravel::Error::from(TenantNotFound))
}

/// The host of an `Origin` header such as `https://acme.com:8443`, or `None` for the `null` a
/// browser sends from a page that has no origin of its own.
///
/// # Errors
///
/// Returns a `404` for anything else that isn't an origin: a scheme, a host, and perhaps a port,
/// and nothing more. Browsers never send one, so it isn't guessed at.
fn origin_host(origin: &str) -> laravel::Result<Option<String>> {
    if origin == "null" {
        return Ok(None);
    }
    let malformed = || laravel::Error::from(TenantNotFound);
    let (scheme, authority) = origin.split_once("://").ok_or_else(malformed)?;
    let scheme_ok = scheme
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte));
    if scheme.is_empty() || !scheme_ok || authority.contains(['@', '/', '?', '#', '\\']) {
        return Err(malformed());
    }
    // A port, when there is one, is digits. `host_of` would take `acme.com:` for `acme.com`.
    if authority.ends_with(':') {
        return Err(malformed());
    }
    let host = crate::tenancy::host_of(authority).trim_end_matches('.');
    if host.is_empty() || (host.contains(':') && !host.starts_with('[')) {
        return Err(malformed());
    }

    Ok(Some(host.to_ascii_lowercase()))
}

/// Identifies the request's tenant from the `{tenant}` parameter of its route, as in
/// `/acme/projects`.
///
/// Unlike [`IdentifyTenant`], this one is yours to add, to the routes that carry the tenant in
/// their path:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # mod projects { pub async fn index() -> String { String::new() } }
/// # async fn example(route: &mut Router) -> laravel::Result<()> {
/// use tenancy::http::IdentifyTenantByPath;
///
/// route.prefix("/{tenant}").middleware(IdentifyTenantByPath).group(|route| {
///     route.get("/projects", projects::index);
/// });
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
///
/// The parameter is the tenant's key, unless you implement
/// [`find_by_path`](crate::Tenantable::find_by_path) to look it up another way.
///
/// A path that names no tenant gets a `404`. Every tenant shares your central domain this way, so
/// they share its cookies, and the session, which starts before route middleware runs, is kept in
/// the central database.
#[derive(Debug, Clone, Copy)]
pub struct IdentifyTenantByPath;

impl Middleware for IdentifyTenantByPath {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let tenancy = Tenancy::resolve().await;
        let tenant = match request.extension::<PathTenant>() {
            Some(PathTenant(tenant)) => tenant.clone(),
            None => {
                let segment =
                    path_segment(&request).ok_or_else(|| laravel::Error::from(TenantNotFound))?;

                tenancy.find_by_path(&segment).await?
            }
        };

        scope::bind(tenancy.bound(&tenant).await?, next, request).await
    }
}

/// The `{tenant}` parameter of the request's route.
fn path_segment(request: &Request) -> Option<String> {
    request
        .current_route()
        .and_then(|route| route.param("tenant").map(str::to_owned))
}

/// The tenant the request's path names, kept on a request whose session had to be checked against
/// it, so [`IdentifyTenantByPath`] doesn't look it up again.
#[derive(Clone)]
struct PathTenant(Entry);

/// Lets a request through only when it belongs to a tenant, and answers `404` otherwise.
///
/// ```no_run
/// # use laravel::prelude::*;
/// # mod projects { pub async fn index() -> String { String::new() } }
/// # async fn example(route: &mut Router) -> laravel::Result<()> {
/// use tenancy::http::RequireTenant;
///
/// route.middleware(RequireTenant).group(|route| {
///     route.get("/projects", projects::index);
/// });
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
#[derive(Debug, Clone, Copy)]
pub struct RequireTenant;

impl Middleware for RequireTenant {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        if scope::current().is_none() {
            return Err(TenantNotFound.into());
        }

        Ok(next.run(request).await)
    }
}

/// Lets a request through only in the central context, and answers `404` on a tenant's domain.
///
/// ```no_run
/// # use laravel::prelude::*;
/// # mod pricing { pub async fn show() -> String { String::new() } }
/// # async fn example(route: &mut Router) -> laravel::Result<()> {
/// use tenancy::http::RequireCentral;
///
/// route.middleware(RequireCentral).group(|route| {
///     route.get("/pricing", pricing::show);
/// });
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
#[derive(Debug, Clone, Copy)]
pub struct RequireCentral;

impl Middleware for RequireCentral {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        laravel::abort_unless(scope::current().is_none(), 404)?;
        // A session kept under a tenant's path, with [`ScopeSessions`], has no business here,
        // whatever the route's parameters are called.
        if let Ok(session) = request.session()
            && session.exists(PATH_OWNER.key)
        {
            replace_session(&request)?;
        }

        Ok(next.run(request).await)
    }
}

/// The session values that name the tenant a session began with: its key, and its primary key.
#[derive(Clone, Copy)]
struct Owner {
    key: &'static str,
    id: &'static str,
}

/// The session values that name the tenant whose domain the session began on.
const HOST_OWNER: Owner = Owner {
    key: "_tenant",
    id: "_tenant_id",
};

/// The session values that say a session began on `key`'s domain, for tests that seed one.
pub(crate) fn began_at(key: &str, id: &str) -> serde_json::Value {
    serde_json::json!({ HOST_OWNER.key: key, HOST_OWNER.id: id })
}

/// The session values that name the tenant whose path the session began under.
const PATH_OWNER: Owner = Owner {
    key: "_tenant_path",
    id: "_tenant_path_id",
};

/// Whether `session` began with `tenant`, as `owner` records it, or began in the central context
/// when `tenant` is `None`.
///
/// A key can be given to a new tenant once its first owner is deleted, so the primary key is
/// compared too: a session that began at the deleted tenant isn't the new one's. A session that
/// names a key without a primary key, as one from before the package recorded them does, can't be
/// told from a deleted tenant's, so it isn't the tenant's either.
fn began_with(session: &Session, owner: Owner, tenant: Option<&Bound>) -> bool {
    let key = session.get::<String>(owner.key);
    let Some(tenant) = tenant else {
        return key.is_none();
    };

    key.as_deref() == Some(tenant.key.as_str())
        && session
            .get::<String>(owner.id)
            .is_some_and(|id| crate::scope::same_id(&id, &tenant.id, tenant.ulid))
}

/// Replaces the request's session, which began somewhere else, with a new, empty one.
///
/// A request that only reads goes on as a guest. One that changes something was written for the
/// session it came with, forgery token and all, so it's refused, the way a request with a stale
/// token is.
fn replace_session(request: &Request) -> laravel::Result<()> {
    request.session()?.invalidate()?;
    let reads = matches!(request.method().as_str(), "GET" | "HEAD" | "OPTIONS");

    if reads {
        return Ok(());
    }

    Err(laravel::http::middleware::TokenMismatch.into())
}

/// Starts a new, empty session when the request's session belongs to another tenant than `owner`
/// names, and names the current tenant there.
fn scope_session(request: &Request, owner: Owner) -> laravel::Result<()> {
    let Ok(session) = request.session() else {
        return Ok(());
    };
    let tenant = scope::current();
    if !began_with(session, owner, tenant.as_deref()) {
        // A session that holds only what every new session has keeps nothing from anyone. A
        // sign-in is kept under `_auth`, so it counts as something.
        let held = session
            .all()
            .keys()
            .any(|key| !matches!(key.as_str(), "_token" | "_flash" | "_previous"));
        if held {
            replace_session(request)?;
        }
    }
    if let Some(tenant) = &tenant
        && session.get::<String>(owner.id).as_deref() != Some(tenant.id.as_str())
    {
        session.put(owner.key, &tenant.key);
        session.put(owner.id, &tenant.id);
    }

    Ok(())
}

tokio::task_local! {
    static REQUEST_SESSION: (Session, Owner, Option<(String, String)>);
}

// Keep the session and identity together. A nested run must never stamp this browser's
// session with the tenant that the nested work happens to run as.
async fn scoped_request(request: Request, next: Next, owner: Owner) -> Response {
    let Ok(session) = request.session().cloned() else {
        return next.run(request).await;
    };
    let identity = scope::current().map(|bound| (bound.key.clone(), bound.id.clone()));
    REQUEST_SESSION
        .scope((session, owner, identity), next.run(request))
        .await
}

/// Refuse a tenant login with a guard from an enclosing request.
pub(crate) fn verify_session(given: &Session) -> laravel::Result<()> {
    let identity = scope::current().map(|bound| (bound.key.clone(), bound.id.clone()));
    if REQUEST_SESSION
        .try_with(|(session, _, owner)| *owner == identity && given.id() == session.id())
        .unwrap_or(false)
    {
        return Ok(());
    }
    Err(laravel::abort(403))
}

/// Invalidates the current web session and records only its verified tenant, if any.
/// Call after a successful logout and before flashing data for the redirect.
///
/// # Errors
///
/// Fails outside a scoped web request, in work for another tenant, or if invalidation fails.
pub fn reset_session() -> laravel::Result<()> {
    REQUEST_SESSION
        .try_with(|(session, owner, identity)| {
            let current = scope::current().map(|bound| (bound.key.clone(), bound.id.clone()));
            if &current != identity {
                return Err(laravel::Error::msg(
                    "the current work does not own this request's session",
                ));
            }
            session.invalidate()?;
            if let Some((key, id)) = identity {
                session.put(owner.key, key);
                session.put(owner.id, id);
            }
            Ok(())
        })
        .map_err(|_| laravel::Error::msg("reset_session needs a scoped web request"))?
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
    async fn handle(&self, mut request: Request, next: Next) -> laravel::Result<Response> {
        // A tenant's signed URL on a central domain only works on a route that identifies its
        // tenant by path. On any other route it would run centrally, so it's refused before its
        // handler runs.
        let signed_here = scope::current().is_none()
            && !crate::url::tenants_named(request.uri().query()).is_empty();
        if signed_here && !identifies_by_path(&request) {
            return Err(signed_for_a_tenant());
        }
        scope_session(&request, HOST_OWNER)?;

        // A session kept under one tenant's path, with [`ScopeSessions`], belongs to the routes
        // under that path and nowhere else. This runs before the path's tenant is identified, so
        // the tenant is looked up here when the route identifies it. Its path needn't be its key.
        // On any other route, it goes by the `{tenant}` parameter.
        if let Ok(session) = request.session().cloned()
            && let Some(owner) = session.get::<String>(PATH_OWNER.key)
        {
            let own = match path_segment(&request) {
                Some(segment) if identifies_by_path(&request) => {
                    let tenant = Tenancy::resolve().await.find_by_path(&segment).await?;
                    let own = tenant.key == owner
                        && session
                            .get::<String>(PATH_OWNER.id)
                            .is_some_and(|id| scope::same_id(&id, &tenant.id, tenant.ulid));
                    request.extensions_mut().insert(PathTenant(tenant));

                    own
                }
                segment => segment.as_deref() == Some(owner.as_str()),
            };
            if !own {
                replace_session(&request)?;
            }
        }

        // The session is read, so the rest goes back on no connection until the path's tenant is
        // identified, as `IdentifyTenant` started it.
        if signed_here {
            return Ok(scope::bind_nowhere(next, request).await);
        }

        Ok(scoped_request(request, next, HOST_OWNER).await)
    }
}

/// Puts a tenant's signed URL that came to a central domain back on the central connection for
/// the `web` group, which reads its session there. [`IdentifyTenant`] runs the request on no
/// connection, and [`ScopeSessionsToDomain`] takes it off the central one again once the session
/// is read.
///
/// The provider puts this first in the `web` group. Group middleware run once the route is
/// matched, so nothing in the group runs for a route outside it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReadSessionsCentrally;

impl Middleware for ReadSessionsCentrally {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        if scope::nowhere()
            && scope::current().is_none()
            && !crate::url::tenants_named(request.uri().query()).is_empty()
        {
            return Ok(scope::bind_central(next, request).await);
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
/// ```no_run
/// # use laravel::prelude::*;
/// # async fn example(route: &mut Router) -> laravel::Result<()> {
/// use tenancy::http::{IdentifyTenantByPath, ScopeSessions};
///
/// route.prefix("/{tenant}").middleware((IdentifyTenantByPath, ScopeSessions)).group(|route| {
///     // ...
/// });
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
#[derive(Debug, Clone, Copy)]
pub struct ScopeSessions;

impl Middleware for ScopeSessions {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        // A session that began on this tenant's own domain is this tenant's already.
        let tenant = scope::current();
        let on_own_domain = tenant.is_some()
            && request
                .session()
                .is_ok_and(|session| began_with(session, HOST_OWNER, tenant.as_deref()));
        if !on_own_domain {
            scope_session(&request, PATH_OWNER)?;
            return Ok(scoped_request(request, next, PATH_OWNER).await);
        }

        Ok(next.run(request).await)
    }
}

/// Laravel's [`Throttle`](laravel::http::middleware::Throttle), with a count for each tenant.
///
/// Laravel counts a client's requests under the signed-in user's ID, or the client's address.
/// On a cache every tenant shares, the user with ID `1` at one tenant and the user with ID `1` at
/// another would share a count. This one counts each tenant's apart, and is otherwise the same:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # mod messages { pub async fn store() -> String { String::new() } }
/// # async fn example(route: &mut Router) -> laravel::Result<()> {
/// use tenancy::http::Throttle;
///
/// route.post("/messages", messages::store).middleware(Throttle::per_minute(60));
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
///
/// In the central context it counts as Laravel's does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Throttle {
    limit: Limit,
    more: Vec<Limit>,
    bucket: Option<String>,
    key: ThrottleKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ThrottleKey {
    Client,
    Global,
    Custom(String),
}

impl Throttle {
    /// Allows `limit` requests from each client.
    #[must_use]
    pub fn new(limit: Limit) -> Self {
        Self {
            limit,
            more: Vec::new(),
            bucket: None,
            key: ThrottleKey::Client,
        }
    }

    /// Allows `max` requests a second from each client.
    #[must_use]
    #[track_caller]
    pub fn per_second(max: u32) -> Self {
        Self::new(Limit::per_second(max))
    }

    /// Allows `max` requests a minute from each client.
    #[must_use]
    #[track_caller]
    pub fn per_minute(max: u32) -> Self {
        Self::new(Limit::per_minute(max))
    }

    /// Allows `max` requests an hour from each client.
    #[must_use]
    #[track_caller]
    pub fn per_hour(max: u32) -> Self {
        Self::new(Limit::per_hour(max))
    }

    /// Allows `max` requests a day from each client.
    #[must_use]
    #[track_caller]
    pub fn per_day(max: u32) -> Self {
        Self::new(Limit::per_day(max))
    }

    /// Allows `max` requests within `span`, such as `5.minutes()`, from each client.
    ///
    /// # Panics
    ///
    /// Panics when `max` is zero, or `span` is shorter than a millisecond.
    #[must_use]
    #[track_caller]
    pub fn per(max: u32, span: impl Into<laravel::time::ZonedDateTimeArithmetic>) -> Self {
        Self::new(Limit::per(max, span))
    }

    /// Adds a second limit, such as a daily one beside one for each minute.
    #[must_use]
    pub fn and(mut self, limit: Limit) -> Self {
        self.more.push(limit);
        self
    }

    /// Counts requests in this bucket, separately from throttles that use another bucket or none.
    #[must_use]
    pub fn bucket(mut self, bucket: impl Into<String>) -> Self {
        self.bucket = Some(bucket.into());
        self
    }

    /// Counts requests under `key`, instead of under each client.
    #[must_use]
    pub fn by(mut self, key: impl Into<String>) -> Self {
        self.key = ThrottleKey::Custom(key.into());
        self
    }

    /// Counts every client's requests together.
    #[must_use]
    pub fn global(mut self) -> Self {
        self.key = ThrottleKey::Global;
        self
    }

    /// Laravel's throttle for these limits, counting in the current tenant's own bucket.
    fn for_current_tenant(&self) -> laravel::http::middleware::Throttle {
        let mut throttle = self.more.iter().copied().fold(
            laravel::http::middleware::Throttle::new(self.limit),
            laravel::http::middleware::Throttle::and,
        );

        // Laravel names a throttle's counts after its bucket, or after its limits when it has
        // none. A tenant's counts take the tenant's name as well, so the bucket is always given.
        if let Some(tenant) = scope::current() {
            let bucket = self.bucket.clone().unwrap_or_else(|| {
                // Sorted, so the same limits given in another order count together.
                let mut limits: Vec<_> = std::iter::once(&self.limit)
                    .chain(&self.more)
                    .map(fingerprint)
                    .collect();
                limits.sort();

                limits.join(":")
            });
            // The primary key keeps a later tenant given the same key from inheriting the counts.
            throttle = throttle.bucket(format!("tenant:{}:{}:{bucket}", tenant.key, tenant.id));
        } else if let Some(bucket) = &self.bucket {
            throttle = throttle.bucket(bucket.clone());
        }

        match &self.key {
            ThrottleKey::Client => throttle,
            ThrottleKey::Global => throttle.global(),
            ThrottleKey::Custom(key) => throttle.by(key.clone()),
        }
    }
}

/// A name for `limit` that's the same in every process and build, and differs for different
/// limits. Laravel keeps a limit's count and span to itself, so the name is a digest of what its
/// `Hash` writes.
fn fingerprint(limit: &Limit) -> String {
    use std::hash::{Hash as _, Hasher};

    use sha2::{Digest as _, Sha256};

    /// Feeds what's hashed into SHA-256, with numbers in one byte order on every machine.
    struct Stable(Sha256);

    impl Hasher for Stable {
        fn write(&mut self, bytes: &[u8]) {
            self.0.update(bytes);
        }

        fn write_u8(&mut self, number: u8) {
            self.0.update([number]);
        }

        fn write_u16(&mut self, number: u16) {
            self.0.update(number.to_le_bytes());
        }

        fn write_u32(&mut self, number: u32) {
            self.0.update(number.to_le_bytes());
        }

        fn write_u64(&mut self, number: u64) {
            self.0.update(number.to_le_bytes());
        }

        fn write_u128(&mut self, number: u128) {
            self.0.update(number.to_le_bytes());
        }

        fn write_usize(&mut self, number: usize) {
            self.0.update((number as u64).to_le_bytes());
        }

        fn finish(&self) -> u64 {
            unreachable!("only the digest is read")
        }
    }

    let mut hasher = Stable(Sha256::new());
    limit.hash(&mut hasher);

    hasher.0.finalize()[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Middleware for Throttle {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        // The same rule as the other names built from the primary key: one with a separator in it
        // could share a bucket with another tenant's.
        if let Some(tenant) = scope::current()
            && !scope::nameable(&tenant.id)
        {
            return Err(laravel::Error::msg(format!(
                "`tenancy::http::Throttle` can't count requests for the tenant `{}`: its primary key \
                 has to be made of ASCII letters, digits, `-`, and `_`, at most 64 of them",
                tenant.key
            )));
        }

        self.for_current_tenant().handle(request, next).await
    }
}

#[cfg(test)]
mod tests {
    use laravel::axum::http::HeaderMap;
    use laravel::axum::http::header::HeaderValue;

    use laravel::rate_limit::Limit;

    use super::{fingerprint, single};

    #[test]
    fn a_header_that_could_name_two_tenants_names_none() {
        let mut headers = HeaderMap::new();
        assert_eq!(single(&headers, "x-tenant").ok(), Some(None));

        headers.append("x-tenant", HeaderValue::from_static("acme"));
        assert_eq!(single(&headers, "x-tenant").ok(), Some(Some("acme")));

        // Sent twice.
        headers.append("x-tenant", HeaderValue::from_static("globex"));
        assert!(single(&headers, "x-tenant").is_err());

        // Not plain text.
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-tenant",
            HeaderValue::from_bytes(b"acm\xe9").expect("a header value"),
        );
        assert!(single(&headers, "x-tenant").is_err());
    }

    #[test]
    fn a_limit_has_one_name_everywhere() {
        // The same in every process and build, so servers count together.
        assert_eq!(fingerprint(&Limit::per_minute(60)), "a434a7c88267bbe7");

        // Other limits count apart.
        let names = [
            Limit::per_minute(60),
            Limit::per_minute(61),
            Limit::per_second(60),
            Limit::per_hour(60),
        ]
        .map(|limit| fingerprint(&limit));
        let distinct: std::collections::BTreeSet<_> = names.iter().collect();
        assert_eq!(distinct.len(), names.len());
    }
}

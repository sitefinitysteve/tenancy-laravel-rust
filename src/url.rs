//! Links to the current tenant, from any work that runs as it.
//!
//! During a request to a tenant's domain, Laravel's URL helpers already build links on that
//! domain. In a queued job, a scheduled task, or a `run` block there's no request, and Laravel
//! builds links on `APP_URL`, your central domain. [`to`] builds them on the domain of the tenant
//! the work runs as, wherever it runs.

use std::any::type_name;

use laravel::Result;

use crate::config::TenancyConfig;
use crate::scope;
use crate::tenancy::{Tenancy, central_domains, host_of};

/// The absolute URL of `path` on the domain of the tenant the current work runs as, as
/// [`TenantOperations::url`](crate::TenantOperations::url) builds it, or on the central domain
/// in the central context:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # async fn example() -> laravel::Result<()> {
/// // In a `TenantAware` job, for whichever tenant dispatched it.
/// let link = tenancy::url::to("/invoices/42").await?; // https://acme.example.com/invoices/42
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
///
/// Unlike `laravel::url::to`, it's async and can fail: the tenant is read from the central
/// database, by its key, once for each request or job, and a tenant whose primary key isn't the
/// one the work was started for is refused, so a later tenant given the same key is never the
/// one linked to. It takes a path: a full URL isn't passed through as `laravel::url::to` does.
///
/// # Errors
///
/// Returns an error when the tenant can't be read, or no longer exists.
///
/// # Panics
///
/// Panics outside the application, such as in a task spawned with `tokio::spawn`, where there's
/// no telling which tenant the work belongs to, and with `TENANCY_STRICT` in work that's neither
/// a tenant's nor central.
pub async fn to(path: &str) -> Result<String> {
    if scope::bound_in("tenancy::url::to()").is_none() {
        return Ok(laravel::url::to(path));
    }
    let tenancy = Tenancy::resolve().await;

    (tenancy.catalog.url)(path.to_owned())
        .await?
        .ok_or_else(|| {
            laravel::Error::msg("the tenant this work runs as no longer exists, so it has no URL")
        })
}

/// The query parameter a tenant's signed URL names its tenant in, by primary key.
pub(crate) const TENANT: &str = "_tenant";

/// A signed URL to the route `handler` handles, as `laravel::url::signed_route` builds it, that
/// only the tenant the current work runs as can use:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # mod invoices { pub async fn download() -> String {String::new()} }
/// # async fn example() -> laravel::Result<()> {
/// let link = tenancy::url::signed_route(invoices::download, [("invoice", 42)])?;
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
///
/// The URL carries the tenant's primary key in a `_tenant` parameter, inside the signature. A
/// request that brings it to another tenant, or to a later tenant given the same key, is refused
/// with a `403` when its tenant is identified, so Laravel's own `ValidateSignature` middleware is
/// all the route needs.
///
/// Name the parameters, as pairs: a route parameter takes its value from the pair of its name, and
/// the rest go in the query string. Pass a model's route key, not the model.
///
/// Outside a request, as in a queued job, Laravel builds the URL on `APP_URL`, as it does every
/// URL. On a central domain like that, the route must identify its tenant, by its path with
/// [`IdentifyTenantByPath`](crate::http::IdentifyTenantByPath) or by a header in the `api` group,
/// or there'd be no telling which tenant the link was for, and it isn't made. A tenant on its own
/// domain or subdomain signs its links during a request there.
///
/// # Errors
///
/// Returns an error in the central context, for a parameter named `_tenant`, for a link on a
/// central domain to a route that doesn't identify its tenant, and wherever
/// `laravel::url::signed_route` does.
///
/// # Panics
///
/// Panics outside the application.
pub fn signed_route<H, T, K, V>(
    handler: H,
    parameters: impl IntoIterator<Item = (K, V)>,
) -> Result<String>
where
    H: laravel::routing::RouteHandler<T>,
    K: AsRef<str>,
    V: laravel::url::RouteParam,
{
    let (parameters, id) = tenant_parameters("tenancy::url::signed_route()", parameters)?;
    let url = carries_tenant(laravel::url::signed_route(handler, parameters)?, &id)?;

    checked_where_brought(url, type_name::<H>())
}

/// A signed URL, as [`signed_route`] builds it, that stops working at `expiration`, as
/// `laravel::url::temporary_signed_route` builds it.
///
/// # Errors
///
/// Returns an error where [`signed_route`] does.
///
/// # Panics
///
/// Panics outside the application.
pub fn temporary_signed_route<H, T, K, V>(
    handler: H,
    expiration: impl Into<laravel::time::Moment>,
    parameters: impl IntoIterator<Item = (K, V)>,
) -> Result<String>
where
    H: laravel::routing::RouteHandler<T>,
    K: AsRef<str>,
    V: laravel::url::RouteParam,
{
    let (parameters, id) = tenant_parameters("tenancy::url::temporary_signed_route()", parameters)?;

    let url = carries_tenant(
        laravel::url::temporary_signed_route(handler, expiration, parameters)?,
        &id,
    )?;

    checked_where_brought(url, type_name::<H>())
}

/// `url`, once it's checked that a request bringing it will have its tenant identified. On a
/// central domain only a route that identifies a tenant by its path, or by a header in the `api`
/// group, can check that the link is its tenant's. A link to any other route there would be
/// refused when used, so it isn't made: its handler might otherwise run before the refusal.
fn checked_where_brought(url: String, handler: &str) -> Result<String> {
    let config = laravel::config();
    let config = config.section::<TenancyConfig>();
    let central = central_domains(config);
    // An `api` route identifies a tenant only by a header or `Origin`, when one is turned on.
    let by_header = config.header.is_some() || config.origin;
    let host = host_of(&url).trim_end_matches('.').to_ascii_lowercase();
    if !central.contains(&host) {
        return Ok(url);
    }

    let identified = crate::framework::with_routes(|routes| {
        let mut handled = routes
            .iter()
            .filter(|route| route.handler == handler)
            .peekable();

        handled.peek().is_some()
            && handled.all(|route| crate::http::identifies_tenant(route, by_header))
    })
    .unwrap_or(false);
    if !identified {
        return Err(laravel::Error::msg(format!(
            "this link would be on a central domain, where `{handler}`'s route can't tell which \
             tenant it was signed for: identify the tenant on that route with \
             `IdentifyTenantByPath`, or put it in the `api` group with `TENANCY_HEADER` or \
             `TENANCY_ORIGIN` set, or sign the link during a request to the tenant's own domain"
        )));
    }

    Ok(url)
}

/// `url`, once it's checked to name the tenant `id` in its query string, and no other. A route
/// with a `{_tenant}` parameter of its own would take the value into its path, and the URL would
/// then work wherever it was brought.
fn carries_tenant(url: String, id: &str) -> Result<String> {
    let query = url.split_once('?').map(|(_, query)| query);
    let query = query.map(|query| query.split_once('#').map_or(query, |(query, _)| query));
    if tenants_named(query) != [id] {
        return Err(laravel::Error::msg(format!(
            "`{TENANT}` is the tenant's own in its signed URLs: give the route's parameter another name"
        )));
    }

    Ok(url)
}

/// `parameters` as text, with the current tenant's primary key added.
fn tenant_parameters<K, V>(
    helper: &str,
    parameters: impl IntoIterator<Item = (K, V)>,
) -> Result<(Vec<(String, String)>, String)>
where
    K: AsRef<str>,
    V: laravel::url::RouteParam,
{
    let Some(bound) = scope::bound_in(helper) else {
        return Err(laravel::Error::msg(format!(
            "`{helper}` signs a URL for the tenant the current work runs as, and this work runs \
             centrally: use `laravel::url::signed_route`"
        )));
    };
    let mut named = Vec::new();
    for (name, value) in parameters {
        let name = name.as_ref();
        if name == TENANT {
            return Err(laravel::Error::msg(format!(
                "`{TENANT}` is the tenant's own in its signed URLs: give the parameter another name"
            )));
        }
        named.push((name.to_owned(), value.to_route_param()));
    }
    named.push((TENANT.to_owned(), bound.id.clone()));

    Ok((named, bound.id.clone()))
}

/// The `_tenant` values of a request's query string, decoded. A request that names a tenant in
/// one some other way, with the name encoded, counts as naming it too.
pub(crate) fn tenants_named(query: Option<&str>) -> Vec<String> {
    let Some(query) = query else {
        return Vec::new();
    };

    query
        .split('&')
        .filter_map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(name) == TENANT).then(|| decode(value))
        })
        .collect()
}

/// `text` with its `%XX` escapes and `+`s decoded, as a query string's are.
fn decode(text: &str) -> String {
    fn hex(byte: u8) -> Option<u8> {
        char::from(byte)
            .to_digit(16)
            .and_then(|digit| u8::try_from(digit).ok())
    }

    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let escaped = match bytes.get(at..at + 3) {
            Some([b'%', high, low]) => hex(*high).zip(hex(*low)),
            _ => None,
        };
        if let Some((high, low)) = escaped {
            decoded.push(high * 16 + low);
            at += 3;
            continue;
        }
        decoded.push(if bytes[at] == b'+' { b' ' } else { bytes[at] });
        at += 1;
    }

    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
mod tests {
    use super::tenants_named;

    #[test]
    fn a_tenant_named_in_a_query_string_is_found_however_its_written() {
        assert_eq!(tenants_named(None), Vec::<String>::new());
        assert_eq!(tenants_named(Some("page=2")), Vec::<String>::new());
        assert_eq!(tenants_named(Some("_tenant=7&signature=x")), ["7"]);
        assert_eq!(tenants_named(Some("%5Ftenant=7")), ["7"]);
        assert_eq!(tenants_named(Some("_tenant=7&_tenant=8")), ["7", "8"]);
        assert_eq!(tenants_named(Some("_tenant")), [""]);
        assert_eq!(tenants_named(Some("_tenant=%37")), ["7"]);
        assert_eq!(tenants_named(Some("x=%")), Vec::<String>::new());
        assert_eq!(tenants_named(Some("_tenant=%é7")), ["%é7"]);
    }
}

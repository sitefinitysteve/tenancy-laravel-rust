//! Links to the current tenant, from any work that runs as it.
//!
//! During a request to a tenant's domain, Laravel's URL helpers already build links on that
//! domain. In a queued job, a scheduled task, or a `run` block there's no request, and Laravel
//! builds links on `APP_URL`, your central domain. [`to`] builds them on the domain of the tenant
//! the work runs as, wherever it runs.

use laravel::Result;

use crate::scope;
use crate::tenancy::Tenancy;

/// The absolute URL of `path` on the domain of the tenant the current work runs as, as
/// [`TenantOperations::url`](crate::TenantOperations::url) builds it, or on the central domain
/// in the central context:
///
/// ```ignore
/// // In a `TenantAware` job, for whichever tenant dispatched it.
/// let link = tenancy::url::to("/invoices/42").await?; // https://acme.example.com/invoices/42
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

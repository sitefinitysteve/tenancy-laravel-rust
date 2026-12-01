//! Running queued jobs as the tenant that dispatched them.

use laravel::queue::{Attempt, Middleware, Next};

use crate::scope;
use crate::tenancy::Tenancy;

/// Runs a job as the tenant that dispatched it.
///
/// A job dispatched from a tenant's request already carries that tenant's key. This middleware is
/// what puts the job back on the tenant's database when a worker picks it up, so add it to every
/// job that touches tenant data:
///
/// ```ignore
/// use laravel::queue::job;
/// use tenancy::queue::TenantAware;
///
/// #[job]
/// impl ExportProjects {
///     fn middleware(&self) -> TenantAware {
///         TenantAware
///     }
///
///     async fn handle(self) -> laravel::Result<()> {
///         let projects = Project::query().get().await?;
///         // ...
///     }
/// }
/// ```
///
/// The tenant is looked up again on every attempt, so a job for a tenant that has since been
/// deleted fails instead of running. A job dispatched from the central context runs there.
///
/// Give a tenant's job the IDs of the models it needs, and load them in `handle`. Laravel reloads
/// a job's model fields before any middleware runs, which is before the job is on the tenant's
/// database.
#[derive(Debug, Clone, Copy)]
pub struct TenantAware;

impl Middleware for TenantAware {
    async fn handle(self, _attempt: &Attempt, next: Next) -> laravel::Result<()> {
        let Some(key) = laravel::context::get_hidden::<String>(scope::HIDDEN) else {
            return next.run().await;
        };
        let tenancy = Tenancy::resolve().await;
        let Some(tenant) = (tenancy.catalog.find)(key.clone()).await? else {
            return Err(laravel::abort_with(
                500,
                format!("the tenant `{key}` that dispatched this job no longer exists"),
            ));
        };

        scope::enter(tenancy.bind_entry(&tenant), next.run()).await
    }
}

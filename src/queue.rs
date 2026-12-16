//! Running queued jobs as the tenant that dispatched them.

use laravel::event::{Event, listener};
use laravel::queue::events::{JobOutcome, JobProcessed};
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

/// Runs `future` as the tenant that dispatched the current job, or started the current
/// workflow run.
///
/// Laravel calls a job's `failed` hook without the job's middleware, so the hook starts in the
/// central context. Wrap what it does for the tenant:
///
/// ```ignore
/// async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
///     tenancy::queue::as_tenant(async {
///         Export::find_or_fail(self.export_id).await?.mark_failed().await
///     })
///     .await
/// }
/// ```
///
/// A workflow's steps start in the central context too, since a workflow takes no middleware.
/// Wrap each step's work:
///
/// ```ignore
/// run.step("count projects", tenancy::queue::as_tenant(async {
///     Project::query().count().await
/// }))
/// .await?;
/// ```
///
/// # Errors
///
/// Returns an error when the tenant no longer exists, or its key now belongs to a later tenant,
/// and otherwise whatever `future` returns.
pub async fn as_tenant<T>(future: impl Future<Output = laravel::Result<T>>) -> laravel::Result<T> {
    let Some(key) = laravel::context::get_hidden::<String>(scope::HIDDEN) else {
        // Dispatched from the central context, so it's central work, and says so: where
        // central has a connection of its own, that's the connection it runs on.
        return scope::central(future).await;
    };
    let tenancy = Tenancy::resolve().await;
    let Some(tenant) = (tenancy.catalog.find)(key.clone()).await? else {
        return Err(laravel::Error::msg(format!(
            "the tenant `{key}` that dispatched this job or started this workflow run no longer exists"
        )));
    };

    // The key may belong to another tenant by now, when the one that dispatched this job was
    // deleted and its key given away. The primary key tells them apart, so a job without one
    // can't be told apart either, and runs as no one.
    let dispatcher = laravel::context::get_hidden::<String>(scope::HIDDEN_ID);
    let Some(dispatcher) = dispatcher else {
        return Err(laravel::Error::msg(format!(
            "this job or workflow run names the tenant `{key}` without its primary key, so it can't \
                 be told from a later tenant with that key, and doesn't run"
        )));
    };
    if !scope::same_id(&dispatcher, &tenant.id, tenant.ulid) {
        return Err(laravel::Error::msg(format!(
            "the tenant `{key}` that dispatched this job or started this workflow run no longer exists: \
                 another tenant has its key now"
        )));
    }

    scope::enter(tenancy.bound(&tenant).await?, future).await
}

impl Middleware for TenantAware {
    async fn handle(self, attempt: &Attempt, next: Next) -> laravel::Result<()> {
        let output = as_tenant(next.run()).await;
        // Noted once the tenant's work is done, so the jobs it dispatched don't carry the note.
        // It names the job, because the next job of a chain starts with this job's values.
        laravel::context::add_hidden(RAN, attempt.name());

        output
    }
}

/// The hidden context value that names the job that ran as its tenant.
const RAN: &str = "tenancy.ran";

/// Warns about a job that a tenant dispatched and that then ran in the central context, which is
/// what a job without [`TenantAware`] does. A job that's meant to do central work is dispatched
/// inside `tenancy::central`, and carries no tenant, or is listed in `TENANCY_CENTRAL_JOBS`.
#[listener]
pub(crate) async fn warn_about_tenant_jobs_run_centrally(event: Event<JobProcessed>) {
    let Some(tenant) = laravel::context::get_hidden::<String>(scope::HIDDEN) else {
        return;
    };
    // The job that advances a workflow run is Laravel's own, and takes no middleware. Its steps
    // run in a context of their own, where `as_tenant` binds them, so whether they ran as
    // the tenant can't be told from here.
    if event.job.name == crate::framework::WORKFLOW_ADVANCE {
        return;
    }
    // A job the application says runs centrally on purpose, such as Laravel's mail delivery.
    let config = laravel::config();
    let central = &config.section::<crate::TenancyConfig>().central_jobs;
    if central.iter().any(|job| job.trim() == event.job.name) {
        return;
    }
    // A job the worker set aside without running, such as a debounced one, did nothing anywhere.
    let ran = matches!(
        event.outcome,
        JobOutcome::Succeeded | JobOutcome::Failed | JobOutcome::Retrying | JobOutcome::Released
    );
    if ran
        && laravel::context::get_hidden::<String>(RAN).as_deref() != Some(event.job.name.as_str())
    {
        tracing::warn!(
            job = %event.job.name,
            %tenant,
            "a job dispatched by a tenant ran in the central context: add the `TenantAware` middleware \
             to the job, or dispatch it inside `tenancy::central` when it's meant to do central work",
        );
    }
}

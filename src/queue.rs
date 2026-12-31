//! Running queued jobs as the tenant that dispatched them.

use laravel::event::{Event, listener};
use laravel::queue::events::{JobOutcome, JobProcessed};
use laravel::queue::{Attempt, Middleware, Next};

use laravel::time::ToSpan as _;

use crate::scope::{self, Bound};
use crate::tenancy::Tenancy;
use crate::tenant::Entry;

/// Runs a job as the tenant that dispatched it.
///
/// A job dispatched from a tenant's request already carries that tenant's key. This middleware is
/// what puts the job back on the tenant's database when a worker picks it up, so add it to every
/// job that touches tenant data:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # #[laravel::model::model]
/// # pub struct Project { pub id: i64, pub name: String }
/// # #[derive(laravel::queue::Queueable)]
/// # pub struct ExportProjects;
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
///         Ok(())
///     }
/// }
/// # fn main() {}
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
/// ```no_run
/// # use laravel::prelude::*;
/// # #[laravel::model::model]
/// # pub struct Project { pub id: i64, pub name: String }
/// # type Export = Project;
/// # impl Project { async fn mark_failed(self) -> laravel::Result<()> {Ok(())} }
/// # struct ExportJob { export_id: i64 }
/// # impl ExportJob {
/// async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
///     tenancy::queue::as_tenant(async {
///         Export::find_or_fail(self.export_id).await?.mark_failed().await
///     })
///     .await
/// }
/// # }
/// # fn main() {}
/// ```
///
/// A workflow's steps start in the central context too, since a workflow takes no middleware.
/// Wrap each step's work:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # #[laravel::model::model]
/// # pub struct Project { pub id: i64, pub name: String }
/// # async fn example(run: &laravel::workflow::Run) -> laravel::Result<()> {
/// run.step("count projects", tenancy::queue::as_tenant(async {
///     Project::query().count().await
/// }))
/// .await?;
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
///
/// # Errors
///
/// Returns an error when the tenant no longer exists, or its key now belongs to a later tenant,
/// and otherwise whatever `future` returns.
pub async fn as_tenant<T>(future: impl Future<Output = laravel::Result<T>>) -> laravel::Result<T> {
    let tenancy = Tenancy::resolve().await;
    let Some(tenant) = carried_tenant(&tenancy).await? else {
        // Dispatched from the central context, so it's central work, and says so: where
        // central has a connection of its own, that's the connection it runs on.
        return scope::central(future).await;
    };
    let (bound, _) = bound_carried(&tenancy, &tenant).await?;

    scope::enter(bound, future).await
}

/// Binds the carried `tenant`, then reads it again, and returns the binding with the tenant as
/// it is now. Binding can wait for room under `TENANCY_MAX_OPEN_TENANTS`, and meanwhile the tenant
/// may have been deleted, given another key, moved, or closed: the job then fails rather than
/// running against a database that's no longer that tenant's.
async fn bound_carried(tenancy: &Tenancy, tenant: &Entry) -> laravel::Result<(Bound, Entry)> {
    let bound = tenancy.bound(tenant).await?;
    let latest = carried_tenant(tenancy).await?.ok_or_else(|| {
        laravel::Error::msg(format!(
            "the tenant `{}` that dispatched this job no longer carries over to it",
            tenant.key
        ))
    })?;
    let same = tenant.same_target(&latest);
    if !same {
        return Err(laravel::Error::msg(format!(
            "the tenant `{}` that dispatched this job changed while the job waited to start, so \
             it didn't run",
            tenant.key
        )));
    }
    // Let in again as it is now, as an event's entry is: not torn down, and with provisioning,
    // ready.
    Box::pin(crate::lifecycle::admit(tenancy, &latest)).await?;
    Box::pin(scope::central_read(crate::provisioning::admit(
        tenancy, &latest,
    )))
    .await??;

    Ok((bound, latest))
}

/// The tenant that dispatched the current job or started the current workflow run, read again
/// from the central database's writer, or `None` for work dispatched from the central context.
///
/// # Errors
///
/// Returns an error when the tenant no longer exists, or its key now belongs to a later tenant.
async fn carried_tenant(tenancy: &Tenancy) -> laravel::Result<Option<Entry>> {
    // Half a tenant, or one that isn't text, isn't central work: it's refused.
    let Some((key, dispatcher)) = scope::carried()? else {
        return Ok(None);
    };
    // From the writer: a job can run a moment after its tenant was saved, before a replica has
    // it.
    let Some(tenant) = (tenancy.catalog.keyed)(key.clone())
        .await?
        .into_iter()
        .next()
    else {
        return Err(laravel::Error::msg(format!(
            "the tenant `{key}` that dispatched this job or started this workflow run no longer exists"
        )));
    };

    // The key may belong to another tenant by now, when the one that dispatched this job was
    // deleted and its key given away. The primary key tells them apart.
    if !scope::same_id(&dispatcher, &tenant.id, tenant.ulid) {
        return Err(laravel::Error::msg(format!(
            "the tenant `{key}` that dispatched this job or started this workflow run no longer exists: \
                 another tenant has its key now"
        )));
    }

    Ok(Some(tenant))
}

/// Like [`as_tenant`], but refuses a job or workflow dispatched centrally.
pub async fn require_tenant<T>(
    future: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    if scope::carried()?.is_none() {
        return Err(missing_tenant());
    }
    as_tenant(future).await
}

fn missing_tenant() -> laravel::Error {
    laravel::Error::msg("this job requires a tenant, but was dispatched centrally")
}

/// Middleware for work that can only run as a tenant.
#[derive(Debug, Clone, Copy)]
pub struct RequiredTenant;

impl RequiredTenant {
    /// Releases the job while its tenant is down for maintenance.
    #[must_use]
    pub fn wait_for_maintenance(self) -> impl Middleware {
        Required(WaitForMaintenance)
    }
}

struct Required<M>(M);

impl<M: Middleware> Middleware for Required<M> {
    async fn handle(self, attempt: &Attempt, next: Next) -> laravel::Result<()> {
        match scope::carried() {
            Ok(Some(_)) => return self.0.handle(attempt, next).await,
            Ok(None) => attempt.fail(missing_tenant()),
            Err(error) => attempt.fail(error),
        }
        Ok(())
    }
}

impl Middleware for RequiredTenant {
    async fn handle(self, attempt: &Attempt, next: Next) -> laravel::Result<()> {
        Required(TenantAware).handle(attempt, next).await
    }
}

impl TenantAware {
    /// Permanently fails a centrally dispatched job before its handler runs.
    #[must_use]
    pub fn required(self) -> RequiredTenant {
        RequiredTenant
    }

    /// Runs the job as the tenant that dispatched it, like [`TenantAware`], but puts it back on
    /// its queue while that tenant is down for maintenance, to try again a minute later:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # #[laravel::model::model]
    /// # pub struct Project { pub id: i64, pub name: String }
    /// # use laravel::queue::job;
    /// # use tenancy::queue::TenantAware;
    /// # #[derive(laravel::queue::Queueable)]
    /// # pub struct IndexProjects;
    /// #[job(retry_for = 1.hours())]
    /// impl IndexProjects {
    ///     fn middleware(&self) -> impl laravel::queue::IntoMiddleware {
    ///         TenantAware.wait_for_maintenance()
    ///     }
    ///
    ///     async fn handle(self) -> laravel::Result<()> {
    ///         Ok(())
    ///     }
    /// }
    /// # fn main() {}
    /// ```
    ///
    /// Each wait is an attempt, so give the job tries or `retry_for` to outlast your longest
    /// maintenance: a job that runs out fails without running, as any other does. A job already
    /// running when the tenant goes down carries on. Without
    /// [`maintenance_mode`](crate::TenancyServiceProvider::maintenance_mode) it's the same as
    /// [`TenantAware`], and so is a job dispatched from the central context.
    ///
    /// The tenant is checked first, as [`TenantAware`] checks it: a job whose tenant was deleted,
    /// or whose key belongs to a later tenant, fails rather than waiting. On the `sync`
    /// connection, which can't put a job back, a job for a tenant that's down fails.
    #[must_use]
    pub fn wait_for_maintenance(self) -> impl Middleware {
        WaitForMaintenance
    }
}

/// [`TenantAware::wait_for_maintenance`].
#[derive(Debug, Clone, Copy)]
struct WaitForMaintenance;

impl Middleware for WaitForMaintenance {
    async fn handle(self, attempt: &Attempt, next: Next) -> laravel::Result<()> {
        let tenancy = Tenancy::resolve().await;
        if tenancy.catalog.maintain.is_none() {
            return TenantAware.handle(attempt, next).await;
        }
        let output = async {
            let Some(tenant) = carried_tenant(&tenancy).await? else {
                // Dispatched centrally: central work, as under `TenantAware`.
                return scope::central(next.run()).await;
            };
            // Bound first when it's up, and read again once bound: it may have gone down while
            // the job waited for room.
            let (bound, tenant) = if tenant.down {
                (None, tenant)
            } else {
                let (bound, latest) = bound_carried(&tenancy, &tenant).await?;
                (Some(bound), latest)
            };
            if let (Some(bound), false) = (bound, tenant.down) {
                scope::enter(bound, next.run()).await
            } else {
                // Only a tenant that may run would wait: one that's mid-rename, or not ready,
                // fails as it would under `TenantAware`.
                crate::tenant::refuse_mid_rename(&tenant)?;
                // A tenant torn down while down fails the job rather than put it back to wait.
                Box::pin(crate::lifecycle::admit(&tenancy, &tenant)).await?;
                // In the caller's central transaction when there is one, as binding reads it: a
                // job on the `sync` connection runs inside its caller's work.
                Box::pin(scope::central_read(crate::provisioning::admit(
                    &tenancy, &tenant,
                )))
                .await??;
                if runs_now(attempt.connection()) {
                    return Err(laravel::Error::msg(format!(
                        "the tenant `{}` is down for maintenance, and a job on the `{}` connection \
                         can't be put back to wait for it",
                        tenant.key,
                        attempt.connection()
                    )));
                }
                attempt.release(60.seconds());

                Ok(())
            }
        }
        .await;
        // Noted for the same reason as `TenantAware`'s, whether the job ran, was put back or was
        // refused: none of them ran it centrally without the middleware.
        laravel::context::add_hidden(RAN, attempt.name());

        output
    }
}

/// Whether the queue connection runs jobs as they're dispatched, so it can't put one back.
pub(crate) fn runs_now(connection: &str) -> bool {
    connection == "sync"
        || matches!(
            laravel::config().queue.connections.get(connection),
            Some(laravel::config::queue::ConnectionConfig::Sync)
        )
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

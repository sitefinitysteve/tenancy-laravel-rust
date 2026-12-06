//! Laravel Rust's durable workflows, kept to the tenant that starts them.
//!
//! Every tenant's runs wait in the same central store, and a run ID or a token from one tenant
//! would find another tenant's run there. These helpers tag a tenant's runs and tokens, and find
//! only the current tenant's:
//!
//! ```ignore
//! // A tenant's request: start the run, tagged with the tenant.
//! let run_id = tenancy::workflow::start(ApproveExpense { expense_id }).await?;
//!
//! // In the workflow: wait for a token only this tenant's requests resume.
//! let decision = run.wait_for(tenancy::workflow::token(format!("expenses.{expense_id}"))).await?;
//!
//! // A tenant's request: find the run, which is `None` for another tenant's.
//! let run = tenancy::workflow::find(run_id).await?.or_abort(404)?;
//! ```

use laravel::Result;
use laravel::context::Context;
use laravel::workflow::{PendingStart, RunId, RunInfo, Workflow};

use crate::scope;

/// The run attribute that holds the key of the tenant that started it.
const TENANT: &str = "tenant";

/// The run attribute that holds the primary key of the tenant that started it, which no later
/// tenant has, even one given the same key.
const TENANT_ID: &str = "tenant_id";

/// Starts a run of `workflow`, tagged with the current tenant, so [`find`] and [`waiting_for`]
/// find it for that tenant and for no other. In the central context the run isn't tagged.
///
/// Chain the rest of the start as usual:
///
/// ```ignore
/// tenancy::workflow::start(OnboardUser { user_id })
///     .on_queue("workflows")
///     .await?;
/// ```
///
/// # Panics
///
/// Panics outside the application, where there's no tenant or central context to tell which
/// tenant starts it.
#[track_caller]
pub fn start<W: Workflow>(workflow: W) -> PendingStart<W> {
    let pending = workflow.start();

    match owner("tenancy::workflow::start") {
        Some((key, id)) => pending.attribute(TENANT, key).attribute(TENANT_ID, id),
        None => pending,
    }
}

/// Returns `name` as the current tenant's token: `tenant:{key}:{id}:{name}`. In the central
/// context, it returns `name` unchanged.
///
/// Inside a run the tenant started, it's the same tenant's token, though the run's steps start
/// in the central context. Use it for the tokens a run waits for, the tokens you resume, and the
/// keys of `unique` starts, so that one tenant can't resume or block another's run:
///
/// ```ignore
/// let decision: Decision = run
///     .wait_for(tenancy::workflow::token(format!("expenses.{}", self.expense_id)))
///     .await?;
/// ```
///
/// # Panics
///
/// Panics outside the application, and when the tenant's primary key has anything but ASCII
/// letters, digits, `-`, and `_` in it, as [`cache::key`](crate::cache::key) does.
#[must_use]
#[track_caller]
pub fn token(name: impl AsRef<str>) -> String {
    let name = name.as_ref();

    match owner("tenancy::workflow::token") {
        Some((key, id)) => {
            // A separator in the primary key could give two tenants with the key the same token.
            scope::assert_nameable("tenancy::workflow::token", &key, &id);
            format!("tenant:{key}:{id}:{name}")
        }
        None => {
            scope::assert_somewhere("tenancy::workflow::token");
            name.to_owned()
        }
    }
}

/// Finds the run `id`, when it belongs to the current tenant: one it started with [`start`]. In
/// the central context, it finds only runs no tenant started.
///
/// # Errors
///
/// Returns an error when the workflow store fails.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn find(id: RunId) -> impl Future<Output = Result<Option<RunInfo>>> + Send + 'static {
    let owner = owner("tenancy::workflow::find");
    let found = laravel::workflow::find(id);

    async move { Ok(found.await?.filter(|run| belongs(run, owner.as_ref()))) }
}

/// Finds the run that's waiting for `token` now, when it belongs to the current tenant. Pass the
/// same [`token`] the run waits for.
///
/// # Errors
///
/// Returns an error when the workflow store fails.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn waiting_for(
    token: impl AsRef<str>,
) -> impl Future<Output = Result<Option<RunInfo>>> + Send + 'static {
    let owner = owner("tenancy::workflow::waiting_for");
    let found = laravel::workflow::waiting_for(token);

    async move { Ok(found.await?.filter(|run| belongs(run, owner.as_ref()))) }
}

/// The key and primary key of the tenant the current work belongs to: the tenant it runs as, or
/// the tenant that dispatched the job or started the run it's part of.
#[track_caller]
fn owner(helper: &str) -> Option<(String, String)> {
    if Context::current().is_none() {
        panic!(
            "`{helper}` can only be used inside the application: while it handles a request or runs a command, \
             in `Application::scope`, or in a task spawned with `laravel::task::spawn`"
        );
    }
    if let Some(bound) = scope::current() {
        return Some((bound.key.clone(), bound.id.clone()));
    }

    // A run's steps, and a job without `TenantAware`, start outside the tenant, but carry it.
    let key = laravel::context::get_hidden::<String>(scope::HIDDEN)?;
    // Work that names a tenant without its primary key can't be told from an earlier tenant with
    // the key, and isn't central either, so it gets no answer at all.
    let Some(id) = laravel::context::get_hidden::<String>(scope::HIDDEN_ID) else {
        panic!(
            "`{helper}` ran in work that names the tenant `{key}` without its primary key, as a \
             forged or damaged job would: it can't tell which tenant that is"
        );
    };

    Some((key, id))
}

/// Whether `run` was started by `owner`, or by no tenant when there's no owner.
fn belongs(run: &RunInfo, owner: Option<&(String, String)>) -> bool {
    let attributes = run.attributes();

    match owner {
        Some((key, id)) => {
            attributes.get(TENANT) == Some(key) && attributes.get(TENANT_ID) == Some(id)
        }
        None => !attributes.contains_key(TENANT) && !attributes.contains_key(TENANT_ID),
    }
}

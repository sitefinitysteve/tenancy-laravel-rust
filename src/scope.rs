//! The tenant a piece of work runs as.
//!
//! Every request, command, and job runs in a Laravel context. A context is bound to at most one
//! tenant, once, and never changes. Running as another tenant, or as central, starts a new context
//! instead of changing the current one, so work that's already running can't see the switch.

use std::sync::{Arc, OnceLock};

use laravel::context::Context;
use laravel::db;

use crate::framework;

/// The context value that names the tenant in logs and travels with queued jobs.
pub(crate) const VALUE: &str = "tenant";

/// The hidden context value a queued job reads its tenant from. Unlike [`VALUE`], which is there
/// to be read in logs, nothing else has a reason to write this one.
pub(crate) const HIDDEN: &str = "tenancy.tenant";

/// The tenant a context is bound to, and the database connection its queries use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Bound {
    pub key: String,
    pub connection: String,
}

#[derive(Default)]
struct Slot(OnceLock<Arc<Bound>>);

#[track_caller]
fn context(helper: &str) -> Context {
    Context::current().unwrap_or_else(|| {
        panic!(
            "`{helper}` can only be used inside the application: while it handles a request or runs a command, \
             in `Application::scope`, or in a task spawned with `laravel::task::spawn`"
        )
    })
}

pub(crate) fn current() -> Option<Arc<Bound>> {
    let context = Context::current()?;

    framework::local::<Slot>(&context).0.get().cloned()
}

/// Returns the key of the tenant the current work runs as, or `None` in the central context.
///
/// ```ignore
/// if let Some(tenant) = tenancy::key() {
///     tracing::info!(%tenant, "Exporting projects");
/// }
/// ```
#[must_use]
pub fn key() -> Option<String> {
    current().map(|bound| bound.key.clone())
}

/// Binds the current context to `bound` for the rest of its life, then runs `future` on the
/// tenant's connection.
///
/// A request is identified this way: its context already belongs to it alone, and holds its
/// session and cookies, which a new context wouldn't.
///
/// # Panics
///
/// Panics when the context is already bound to another tenant.
pub(crate) async fn bind<F: Future>(bound: Bound, future: F) -> F::Output {
    let context = context("tenancy");
    let slot = framework::local::<Slot>(&context);
    let held = slot.0.get_or_init(|| Arc::new(bound.clone()));
    assert!(
        **held == bound,
        "this request already runs as the tenant `{}`, so it can't also run as `{}`",
        held.key,
        bound.key,
    );

    laravel::context::add(VALUE, &bound.key);
    laravel::context::add_hidden(HIDDEN, &bound.key);

    db::using_connection(bound.connection, future).await
}

/// Runs `future` as the tenant `bound`, in a context of its own.
///
/// The new context starts with the caller's context values, so its log lines stay correlated, and
/// with none of its `once` results, request, or database transaction.
pub(crate) async fn enter<F: Future>(bound: Bound, future: F) -> F::Output {
    let context = context("Tenantable::run()");
    if current().is_some_and(|current| *current == bound) {
        return future.await;
    }

    let fresh = framework::fresh(&context);
    let (mut logged, mut hidden) = framework::values(&context);
    logged.insert(VALUE.to_owned(), bound.key.clone().into());
    hidden.insert(HIDDEN.to_owned(), bound.key.clone().into());
    framework::restore_values(&fresh, logged, hidden);

    let connection = bound.connection.clone();
    let _ = framework::local::<Slot>(&fresh).0.set(Arc::new(bound));

    fresh.scope(db::using_connection(connection, future)).await
}

/// Runs `future` in the central context: on the application's default connection, as no tenant.
///
/// Inside a tenant's request or job, this is how you reach the central database:
///
/// ```ignore
/// let plans = tenancy::central(async { Plan::query().get().await }).await?;
/// ```
///
/// The future runs in a context of its own, as [`Tenantable::run`](crate::Tenantable::run)
/// describes. In the central context already, it runs as it is.
///
/// # Panics
///
/// Panics outside the application.
pub async fn central<F: Future>(future: F) -> F::Output {
    let context = context("tenancy::central()");
    if current().is_none() {
        return future.await;
    }

    let fresh = framework::fresh(&context);
    let (mut logged, mut hidden) = framework::values(&context);
    logged.remove(VALUE);
    hidden.remove(HIDDEN);
    framework::restore_values(&fresh, logged, hidden);

    fresh.scope(future).await
}

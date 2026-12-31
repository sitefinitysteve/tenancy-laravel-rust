//! Laravel Rust's durable workflows, kept to the tenant that starts them.
//!
//! Every tenant's runs wait in the same central store, and a run ID or a token from one tenant
//! would find another tenant's run there. These helpers tag each run with the tenant that starts
//! it, or as central, and find only the current tenant's:
//!
//! ```no_run
//! # use laravel::prelude::*;
//! # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/workflow.rs"));
//! # async fn example(expense_id: i64, run: &laravel::workflow::Run) -> laravel::Result<()> {
//! // A tenant's request: start the run, tagged with the tenant.
//! let run_id = tenancy::workflow::start(ApproveExpense { expense_id }).await?;
//!
//! // In the workflow: wait for a token only this tenant's requests resume.
//! let decision: bool = run.wait_for(tenancy::workflow::token(format!("expenses.{expense_id}"))).await?;
//!
//! // A tenant's request: find the run, which is `None` for another tenant's.
//! let run = tenancy::workflow::find(run_id).await?.or_abort(404)?;
//! # Ok(())
//! # }
//! # fn main() {}
//! ```

use std::future::IntoFuture;
use std::panic::Location;
use std::pin::Pin;
use std::task::{Context as Task, Poll};

use laravel::Result;
use laravel::context::Context;
use laravel::time::Moment;
use laravel::workflow::{RunId, RunInfo, Started, Workflow};

use crate::scope;

/// The run attribute that says who owns the run: `tenant:{key}:{id}`, or `central`, followed by
/// a signature under `APP_KEY`. It's the package's own, and what [`find`] and [`waiting_for`] go
/// by. One attribute rather than two, so a run's owner is never half there.
///
/// Laravel lets a workflow change its run's attributes as it goes, so the attribute alone would
/// let a workflow that writes it by mistake hand its run to another tenant. The signature covers
/// the owner and the workflow's name, so only the package writes one that counts.
const OWNER: &str = "tenancy.owner";

/// The run attribute that names the tenant's key, for `workflow:list --attribute tenant=acme`.
/// Only a label: nothing goes by it, so a workflow that changes it changes nothing.
const LABEL: &str = "tenant";

/// What [`OWNER`] holds for a central run.
const CENTRAL: &str = "central";

/// The tenant work belongs to: its key and primary key, or `None` for central.
type Owner = Option<(String, String)>;

/// Starts a run of `workflow` that belongs to the current tenant, or to central in the central
/// context, so [`find`] and [`waiting_for`] find it there and nowhere else.
///
/// Chain the rest of the start as you would on `Workflow::start`:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # #[derive(laravel::queue::Queueable)]
/// # pub struct OnboardUser {
/// #     pub user_id: i64,
/// # }
/// # #[laravel::workflow::workflow(name = "approve-expense")]
/// # impl OnboardUser {
/// #     async fn handle(self, run: &laravel::workflow::Run) -> laravel::Result<()> {
/// #         Ok(())
/// #     }
/// # }
/// # async fn example(user_id: i64) -> laravel::Result<()> {
/// tenancy::workflow::start(OnboardUser { user_id })
///     .on_queue("workflows")
///     .await?;
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
///
/// Await the start as the tenant that built it, or centrally for a central start. A start built
/// as one tenant returns an error if another tenant, or central work, awaits it, at whatever point
/// it's moved, since the run's steps would otherwise run as whoever awaited it.
///
/// # Panics
///
/// Panics outside the application, where there's no tenant or central context to tell which
/// tenant starts it, and in work that names half a tenant, as a forged or damaged job does.
#[track_caller]
pub fn start<W: Workflow>(workflow: W) -> PendingStart<W> {
    PendingStart {
        owner: owner("tenancy::workflow::start"),
        inner: workflow.start(),
        reserved: None,
        caller: Location::caller(),
    }
}

/// A run that hasn't been saved yet, built by [`start`] for the current tenant.
///
/// It has the methods of Laravel's `PendingStart`, and is awaited the same way. Awaiting returns
/// the run's `RunId`, or a `Started` after [`unique`](Self::unique).
///
/// # Errors
///
/// Awaiting returns an error when the work that awaits it isn't the work's tenant that built it,
/// or `tenant` or `tenancy.owner` was named in [`attribute`](Self::attribute), and otherwise
/// wherever Laravel's start does.
#[derive(Debug)]
#[must_use = "a run starts only when its start is awaited"]
pub struct PendingStart<W, S = RunId> {
    inner: laravel::workflow::PendingStart<W, S>,
    /// The tenant the start was built for.
    owner: Owner,
    /// A run attribute the caller tried to set that the package keeps for itself.
    reserved: Option<String>,
    caller: &'static Location<'static>,
}

impl<W: Workflow> PendingStart<W> {
    /// Start the run only if no unfinished run holds `key`. The key is the tenant's own, as
    /// [`token`] makes it, so one tenant's key never blocks or returns another tenant's run:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/workflow.rs"));
    /// # async fn example(expense_id: i64) -> laravel::Result<()> {
    /// let started = tenancy::workflow::start(ApproveExpense { expense_id })
    ///     .unique(format!("expenses.{expense_id}"))
    ///     .await?;
    /// let run_id = started.id();
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    pub fn unique(self, key: impl Into<String>) -> PendingStart<W, Started> {
        let key = scoped(self.owner.as_ref(), key.into());

        PendingStart {
            inner: self.inner.unique(key),
            owner: self.owner,
            reserved: self.reserved,
            caller: self.caller,
        }
    }
}

impl<W: Workflow, S> PendingStart<W, S> {
    /// Send the run's jobs to this queue connection instead of the default connection.
    pub fn on_connection(mut self, connection: impl Into<String>) -> Self {
        self.inner = self.inner.on_connection(connection);
        self
    }

    /// Send the run's jobs to this queue instead of the queue the workflow or connection chooses.
    pub fn on_queue(mut self, queue: impl Into<String>) -> Self {
        self.inner = self.inner.on_queue(queue);
        self
    }

    /// Start the run later, after a span such as `1.hours()`, or at a `Timestamp`.
    pub fn delay(mut self, delay: impl Into<Moment>) -> Self {
        self.inner = self.inner.delay(delay);
        self
    }

    /// Label the run. `tenant` and `tenancy.owner` are the package's own, and naming either
    /// makes the start fail when it's awaited.
    pub fn attribute(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let name = name.into();
        if name == OWNER || name == LABEL {
            self.reserved.get_or_insert(name);
            return self;
        }
        self.inner = self.inner.attribute(name, value);
        self
    }

    /// Make the run own `token` from its start. The token is the tenant's own, as [`token`]
    /// makes it, so wait for it with [`token`] too.
    pub fn claim(mut self, token: impl AsRef<str>) -> Self {
        let token = scoped(self.owner.as_ref(), token.as_ref().to_owned());
        self.inner = self.inner.claim(token);
        self
    }

    /// Delete the run's data when it completes, fails, or is cancelled.
    pub fn purge_when_finished(mut self) -> Self {
        self.inner = self.inner.purge_when_finished();
        self
    }

    /// Laravel's start, tagged with its owner, once it's checked that the work awaiting it is
    /// the owner's, and carries the owner in the context values Laravel saves for its steps.
    fn checked(self) -> Result<laravel::workflow::PendingStart<W, S>> {
        if let Some(name) = self.reserved {
            return Err(laravel::Error::msg(format!(
                "the run attribute `{name}` is one `tenancy::workflow::start` sets itself: give \
                 yours another name"
            )));
        }
        same_starter(&self.owner, self.caller)?;
        let tag = tag(self.owner.as_ref(), W::NAME)?;

        Ok(match self.owner {
            Some((key, _)) => self.inner.attribute(OWNER, tag).attribute(LABEL, key),
            None => self.inner.attribute(OWNER, tag),
        })
    }

    /// Laravel's start, awaited only while the work polling it is the work that built it.
    fn guarded<T: Send + 'static>(
        self,
        send: impl FnOnce(
            laravel::workflow::PendingStart<W, S>,
        ) -> Pin<Box<dyn Future<Output = Result<T>> + Send>>
        + Send
        + 'static,
    ) -> Pin<Box<dyn Future<Output = Result<T>> + Send>>
    where
        S: Send + 'static,
    {
        let owner = self.owner.clone();
        let caller = self.caller;
        let starter = self.owner.clone();

        // Checked on every poll, not only the first: a start moved to another tenant's work
        // while Laravel saves it would otherwise hand that tenant the first one's run ID.
        Box::pin(Guarded {
            owner,
            caller,
            check: same_starter,
            inner: Box::pin(async move {
                // A run's owner may only be carried, with no binding to have checked it.
                if let Some((key, id)) = &starter {
                    crate::lifecycle::admit_owner(key, id).await?;
                }
                send(self.checked()?).await
            }),
        })
    }
}

impl<W: Workflow> IntoFuture for PendingStart<W> {
    type Output = Result<RunId>;
    type IntoFuture = Pin<Box<dyn Future<Output = Result<RunId>> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        self.guarded(|start| Box::pin(start.into_future()))
    }
}

impl<W: Workflow> IntoFuture for PendingStart<W, Started> {
    type Output = Result<Started>;
    type IntoFuture = Pin<Box<dyn Future<Output = Result<Started>> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        let owner = self.owner.clone();

        self.guarded(move |start| {
            Box::pin(async move {
                let started = start.await?;
                // Laravel hands back whichever unfinished run holds the key, without asking whose
                // it is. A run started before 0.19, or with Laravel's own start, can hold a key
                // that's now a tenant's, so the run is only returned to its owner.
                if let Started::Existing(id) = started {
                    let run = laravel::workflow::find(id).await?;
                    if !run.is_some_and(|run| belongs(&run, owner.as_ref())) {
                        return Err(laravel::Error::msg(
                            "an unfinished workflow run that isn't this tenant's, or central's, \
                             holds this unique key, so no run was started: let runs started \
                             before 0.19 finish, or cancel them",
                        ));
                    }
                }

                Ok(started)
            })
        })
    }
}

/// A future awaited only while the work polling it belongs to `owner`. Every poll is checked, so
/// a future moved to other work partway through returns an error there, and nothing it found.
struct Guarded<T> {
    owner: Owner,
    caller: &'static Location<'static>,
    check: fn(&Owner, &'static Location<'static>) -> Result<()>,
    inner: Pin<Box<dyn Future<Output = Result<T>> + Send>>,
}

impl<T> Future for Guarded<T> {
    type Output = Result<T>;

    fn poll(mut self: Pin<&mut Self>, task: &mut Task<'_>) -> Poll<Result<T>> {
        // Checked before the inner future runs, in the poll that also takes its result.
        if let Err(error) = (self.check)(&self.owner, self.caller) {
            return Poll::Ready(Err(error));
        }

        self.inner.as_mut().poll(task)
    }
}

/// Returns `name` as the current tenant's token: `tenant:{key}:{id}:{name}`. In the central
/// context, it returns `central:{name}`, so no central token is ever the text of a tenant's.
///
/// Inside a run the tenant started, it's the same tenant's token, though the run's steps start
/// in the central context. Use it for the tokens a run waits for and the tokens you resume, so
/// that one tenant can't resume another's run. [`PendingStart::unique`] and
/// [`PendingStart::claim`] apply it themselves:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/workflow.rs"));
/// # type Decision = bool;
/// # impl ApproveExpense { async fn decide(self, run: &laravel::workflow::Run) -> laravel::Result<()> {
/// let decision: Decision = run
///     .wait_for(tenancy::workflow::token(format!("expenses.{}", self.expense_id)))
///     .await?;
/// # Ok(())
/// # } }
/// # fn main() {}
/// ```
///
/// # Panics
///
/// Panics outside the application, in work that names half a tenant, and when the tenant's
/// primary key has anything but ASCII letters, digits, `-`, and `_` in it, as
/// [`cache::key`](crate::cache::key) does.
#[must_use]
#[track_caller]
pub fn token(name: impl AsRef<str>) -> String {
    let owner = owner("tenancy::workflow::token");

    format!(
        "{}{}",
        prefix("tenancy::workflow::token", owner.as_ref()),
        name.as_ref()
    )
}

/// `name` as `owner`'s token, unless it's that already.
fn scoped(owner: Option<&(String, String)>, name: String) -> String {
    let prefix = prefix("tenancy::workflow::start", owner);
    if name.starts_with(&prefix) {
        name
    } else {
        format!("{prefix}{name}")
    }
}

/// What goes in front of `owner`'s tokens and keys: `tenant:{key}:{id}:`, or `central:`.
///
/// Central names have a prefix of their own too. Unchanged, a central key could be the text of a
/// tenant's, and the store would hand one the other's run. `central:` and `tenant:` differ in
/// their first letter, so they stay apart even where the store compares text without regard to
/// case or accents, as MySQL does by default. The primary key goes in as [`scope::name_id`]
/// writes it, for the same reason.
fn prefix(helper: &str, owner: Option<&(String, String)>) -> String {
    match owner {
        Some((key, id)) => {
            // A separator in the primary key could give two tenants with the key the same token.
            scope::assert_nameable(helper, key, id);
            format!("tenant:{key}:{}:", scope::name_id(id))
        }
        None => "central:".to_owned(),
    }
}

/// Finds the run `id`, when it belongs to the current tenant: one it started with [`start`]. In
/// the central context, it finds only runs started with [`start`] centrally.
///
/// A run started with Laravel's own `Workflow::start`, or before 0.19, carries no owner, and no
/// one finds it here.
///
/// # Errors
///
/// Returns an error when the workflow store fails, and when the work that awaits the lookup isn't
/// the work that built it.
///
/// # Panics
///
/// Panics outside the application, and in work that names half a tenant.
#[track_caller]
pub fn find(id: RunId) -> impl Future<Output = Result<Option<RunInfo>>> + Send + 'static {
    let caller = Location::caller();
    let owner = owner("tenancy::workflow::find");
    let found = laravel::workflow::find(id);

    looked_up(owner, caller, found)
}

/// Finds the run that's waiting for `token` now, when it belongs to the current tenant. Pass the
/// same [`token`] the run waits for.
///
/// # Errors
///
/// Returns an error when the workflow store fails, and when the work that awaits the lookup isn't
/// the work that built it.
///
/// # Panics
///
/// Panics outside the application, and in work that names half a tenant.
#[track_caller]
pub fn waiting_for(
    token: impl AsRef<str>,
) -> impl Future<Output = Result<Option<RunInfo>>> + Send + 'static {
    let caller = Location::caller();
    let owner = owner("tenancy::workflow::waiting_for");
    let found = laravel::workflow::waiting_for(token);

    looked_up(owner, caller, found)
}

/// Laravel's lookup, awaited only while the work polling it is `owner`'s, and keeping the run
/// only when it's `owner`'s. A lookup moved to other work while the store is read returns an
/// error there.
fn looked_up(
    owner: Owner,
    caller: &'static Location<'static>,
    found: impl Future<Output = Result<Option<RunInfo>>> + Send + 'static,
) -> impl Future<Output = Result<Option<RunInfo>>> + Send + 'static {
    let kept = owner.clone();

    Guarded {
        owner,
        caller,
        check: same_owner,
        inner: Box::pin(async move { Ok(found.await?.filter(|run| belongs(run, kept.as_ref()))) }),
    }
}

/// Refuses a lookup built for `owner` and awaited by other work, which would be given the first
/// owner's run.
fn same_owner(owner: &Owner, caller: &'static Location<'static>) -> Result<()> {
    if try_owner_at(caller)? != *owner {
        return Err(laravel::Error::msg(
            "a workflow lookup was awaited by other work than the tenant or central work that \
             built it: await it as the tenant that built it, or centrally",
        ));
    }

    Ok(())
}

/// Refuses a start built for `owner` and awaited by other work. The context Laravel saves for
/// the run's steps must carry the owner too, or the steps would run as someone else.
fn same_starter(owner: &Owner, caller: &'static Location<'static>) -> Result<()> {
    if try_owner_at(caller)? != *owner || scope::carried()? != *owner {
        return Err(laravel::Error::msg(
            "a workflow start was awaited by other work than the tenant or central work that \
             built it: await it as the tenant that built it, or centrally",
        ));
    }

    Ok(())
}

/// The tenant the current work belongs to: the tenant it runs as, or the tenant that dispatched
/// the job or started the run it's part of.
#[track_caller]
fn owner(helper: &str) -> Owner {
    let caller = Location::caller();
    if Context::current().is_none() {
        panic!(
            "`{helper}` can only be used inside the application: while it handles a request or runs a command, \
             in `Application::scope`, or in a task spawned with `laravel::task::spawn` (called at {caller})"
        );
    }

    let owner = try_owner_at(caller)
        .unwrap_or_else(|error| panic!("`{helper}`: {error} (called at {caller})"));
    // With `TENANCY_STRICT`, work that's neither a tenant's nor central has no runs of its own.
    if owner.is_none() {
        scope::assert_somewhere(helper);
    }

    owner
}

/// The tenant the current work belongs to, or an error for work that names half a tenant.
fn try_owner_at(caller: &'static Location<'static>) -> Result<Owner> {
    if Context::current().is_none() {
        return Err(laravel::Error::msg(format!(
            "a workflow helper ran outside the application (called at {caller})"
        )));
    }
    if let Some(bound) = scope::current() {
        return Ok(Some((bound.key.clone(), bound.id.clone())));
    }

    // A run's steps, and a job without `TenantAware`, start outside the tenant, but carry it.
    let carried = scope::carried()?;
    // With `TENANCY_STRICT`, work that's neither a tenant's nor central isn't central either.
    if carried.is_none() && scope::nowhere() {
        return Err(laravel::Error::msg(
            "a workflow helper was awaited in work that's neither a tenant's nor central: with \
             `TENANCY_STRICT`, await it as a tenant, or inside `tenancy::central(..)`",
        ));
    }

    Ok(carried)
}

/// Whether `run` belongs to `owner`, or to central when there's no owner. A run whose owner is
/// missing, or isn't signed for its workflow, belongs to no one, never to central.
fn belongs(run: &RunInfo, owner: Option<&(String, String)>) -> bool {
    run.attributes()
        .get(OWNER)
        .is_some_and(|recorded| tag(owner, run.workflow()).is_ok_and(|tag| *recorded == tag))
}

/// What [`OWNER`] holds for `owner`'s runs of `workflow`: the owner, then its signature.
fn tag(owner: Option<&(String, String)>, workflow: &str) -> Result<String> {
    let who = match owner {
        Some((key, id)) => format!("tenant:{key}:{id}"),
        None => CENTRAL.to_owned(),
    };
    let signature = crate::tenancy::signature(
        || "`tenancy::workflow` signs the owner of each run with `APP_KEY`: set it".to_owned(),
        b"tenancy.workflow.owner",
        &[&who, workflow],
    )?;

    Ok(format!("{who}:{signature}"))
}

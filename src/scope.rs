//! The tenant a piece of work runs as.
//!
//! Every request, command, and job runs in a Laravel context. A context is bound to at most one
//! tenant, once, and never changes. Running as another tenant, or as central, starts a new context
//! instead of changing the current one, so work that's already running can't see the switch.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use laravel::context::Context;
use laravel::db;
use laravel::http::{Next, Request, Response};

use crate::framework;

/// The context value that names the tenant in logs and travels with queued jobs.
pub(crate) const VALUE: &str = "tenant";

/// The hidden context value a queued job reads its tenant from. Unlike [`VALUE`], which is there
/// to be read in logs, nothing else has a reason to write this one.
pub(crate) const HIDDEN: &str = "tenancy.tenant";

/// The hidden context value that holds the tenant's primary key. A key can be given to a new
/// tenant once its first owner is deleted. A primary key can't, so a queued job checks this to
/// tell the tenant that dispatched it from a later one with the same key.
pub(crate) const HIDDEN_ID: &str = "tenancy.tenant_id";

/// The tenant the current work carries in its hidden context values, which a queued job or a
/// workflow run takes with it: its key and primary key, or `None` when it carries neither.
///
/// # Errors
///
/// Returns an error when the work carries only one of the two, or either isn't text, as only a
/// forged or damaged job does. Such work can't be told which tenant it is, and isn't central
/// either.
pub(crate) fn carried() -> laravel::Result<Option<(String, String)>> {
    let Some(context) = Context::current() else {
        return Ok(None);
    };
    let values = framework::values(&context);
    let hidden = values.hidden();
    match (hidden.get(HIDDEN), hidden.get(HIDDEN_ID)) {
        (None, None) => Ok(None),
        (Some(serde_json::Value::String(key)), Some(serde_json::Value::String(id))) => {
            Ok(Some((key.clone(), id.clone())))
        }
        _ => Err(laravel::Error::msg(
            "this work names a tenant without both its key and its primary key as text, as a \
             forged or damaged job would, so it can't be told which tenant it is, and doesn't run",
        )),
    }
}

/// The tenant a context is bound to, and the database connection its queries use.
#[derive(Debug, Clone)]
pub(crate) struct Bound {
    pub key: String,
    /// The tenant's primary key, which no later tenant has, even one given the same key.
    pub id: String,
    /// Whether the tenant model's primary key is a ULID, whose text names it in either case.
    pub ulid: bool,
    pub connection: String,
    /// Held for as long as any work is bound to the tenant, so its connection stays open.
    pub _lease: Arc<Lease>,
}

impl PartialEq for Bound {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key && self.id == other.id && self.connection == other.connection
    }
}

/// A count of the work that's using a tenant's connection, which falls when the work is done:
/// when its context, and every task that shares the context, has finished.
#[derive(Debug)]
pub(crate) struct Lease(Arc<AtomicUsize>);

impl Lease {
    pub(crate) fn of(count: &Arc<AtomicUsize>) -> Arc<Self> {
        count.fetch_add(1, Ordering::SeqCst);

        Arc::new(Self(Arc::clone(count)))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // The last of a tenant's work is done, so its pool may be closed to make room.
        if self.0.fetch_sub(1, Ordering::SeqCst) == 1 {
            FREED.notify_waiters();
        }
    }
}

/// Woken whenever room may have been made for a tenant's pool: a pool's last work finished, a
/// pool was closed, or work gave up the room it was holding. Shared by every application in the
/// process, so a wake may be for another's room: whoever wakes looks again.
static FREED: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub(crate) fn freed() -> &'static tokio::sync::Notify {
    &FREED
}

tokio::task_local! {
    /// Set for as long as a task runs work that's bound to a tenant, including work it runs
    /// inside `tenancy::central`, whose context no longer shows the tenant.
    static WORKING: ();
}

/// Whether the current work holds a tenant's pool already: it runs as a tenant, or inside work
/// that does. Such work never waits for room, since the room it would wait for may be its own.
pub(crate) fn holds_tenant() -> bool {
    WORKING.try_with(|()| ()).is_ok()
        || Context::current()
            .is_some_and(|context| held(&context).is_some() || holding(&context).is_some())
}

/// Whether the current work is bound to the tenant `key`, or runs inside work that is, as
/// `tenancy::central` does inside the tenant's request.
pub(crate) fn runs_as(key: &str) -> bool {
    Context::current().is_some_and(|context| {
        held(&context)
            .or_else(|| holding(&context))
            .is_some_and(|bound| bound.key == key)
    })
}

/// Set on the context `central` makes for work that holds a tenant's pool: the binding that
/// holds it. Tasks spawned with `laravel::task::spawn` carry the context but not the task-local
/// `WORKING`, so this is how they know. Kept as the binding itself, so the pool stays held for
/// as long as anything that's exempt from waiting for room could still run, even a task that
/// outlives the work that started it.
#[derive(Default)]
struct Holding(OnceLock<Arc<Bound>>);

fn holding(context: &Context) -> Option<Arc<Bound>> {
    framework::local::<Holding>(context).0.get().cloned()
}

/// Set on the context `central` makes inside work that carries a tenant without binding it, as
/// a job without `TenantAware` dispatched by a tenant does, or a workflow's step before
/// `as_tenant`. The central work leaves the carried tenant behind, but it's that tenant's work
/// all the same, so what only central work may do stays refused there.
#[derive(Default)]
struct Carrying(OnceLock<()>);

fn carrying(context: &Context) -> bool {
    framework::local::<Carrying>(context).0.get().is_some()
}

/// Whether the current work is a tenant's: bound to one, carrying one, or central work inside
/// either, through `tenancy::central`.
///
/// # Errors
///
/// Returns an error when the work carries a damaged tenant identity.
pub(crate) fn in_tenant_work() -> laravel::Result<bool> {
    Ok(holds_tenant()
        || carried()?.is_some()
        || Context::current().is_some_and(|context| carrying(&context)))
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

/// The tenant the context is bound to, whichever connection the work is on right now.
fn held(context: &Context) -> Option<Arc<Bound>> {
    framework::local::<Slot>(context).0.get().cloned()
}

/// The name the default connection is given when `TENANCY_STRICT` is on. No connection has it,
/// so a query that's neither a tenant's nor central fails, and Laravel's error for a connection
/// that isn't defined quotes the name, which says what to do.
pub(crate) const NOWHERE: &str = "nowhere: run this as a tenant, or inside tenancy::central(..)";

/// The name of the connection the central application's data is on.
pub(crate) fn central_connection() -> String {
    laravel::config().database.default.clone()
}

/// Whether work has to say where it runs, with `TENANCY_STRICT`.
pub(crate) fn strict() -> bool {
    laravel::config().section::<crate::TenancyConfig>().strict
}

/// Whether queries with no connection of their own go to the central database right now.
fn on_central() -> bool {
    db::manager().default_connection_name() == central_connection()
}

/// Whether queries with no connection of their own go nowhere right now.
pub(crate) fn nowhere() -> bool {
    db::manager().default_connection_name() == NOWHERE
}

/// The tenant the current work runs as.
///
/// A request's context is shared with the code around the middleware that identifies its tenant:
/// the global middleware, once the rest of the request returns to them. That code is back on the
/// central database, so it's central work, whichever tenant its context is bound to.
pub(crate) fn current() -> Option<Arc<Bound>> {
    let context = Context::current()?;

    held(&context).filter(|_| !on_central() && !nowhere())
}

/// The tenant the current work is bound to, even while it runs on another connection.
pub(crate) fn held_tenant() -> Option<Arc<Bound>> {
    held(&Context::current()?)
}

/// Whether the current request, or other work, has been bound to a tenant at any point, even
/// when the code asking runs around that binding, back on the central database.
pub(crate) fn ever_bound() -> bool {
    Context::current().is_some_and(|context| held(&context).is_some())
}

/// Returns the key of the tenant the current work runs as, or `None` in the central context.
///
/// ```no_run
/// # use laravel::prelude::*;
/// # async fn example() -> laravel::Result<()> {
/// if let Some(tenant) = tenancy::key() {
///     tracing::info!(%tenant, "Exporting projects");
/// }
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
#[must_use]
pub fn key() -> Option<String> {
    current().map(|bound| bound.key.clone())
}

/// The primary key captured when this work entered its tenant, or `None` centrally.
/// This does not query the database or check whether the tenant still exists.
#[must_use]
pub fn id() -> Option<String> {
    current().map(|bound| bound.id.clone())
}

/// Builds the future on first poll, so the factory sees the connection of the enclosing scope.
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
/// # impl Tenantable for Tenant {}
/// # use laravel::db;
/// # async fn example(tenant: Tenant) -> laravel::Result<()> {
/// tenant.try_run(tenancy::defer(|| db::transaction(async |tx| { Ok(()) }))).await??;
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
pub async fn defer<F: Future>(factory: impl FnOnce() -> F) -> F::Output {
    factory().await
}

/// The current tenant's key and primary key, for a helper that would return the wrong name
/// without a context.
///
/// Names carry the primary key as well as the key, so a tenant given a deleted tenant's key
/// doesn't inherit what's left under the old tenant's names: its cache entries, files, Redis keys,
/// channel subscriptions, and throttle counts.
/// The tenant the current work runs as, or `None` in the central context, for a helper that
/// builds no name from it.
///
/// # Panics
///
/// Panics outside the application, and with `TENANCY_STRICT` in work that's neither a tenant's
/// nor central.
#[track_caller]
pub(crate) fn bound_in(helper: &str) -> Option<Arc<Bound>> {
    let context = context(helper);
    assert_somewhere(helper);

    held(&context).filter(|_| !on_central())
}

#[track_caller]
pub(crate) fn tenant_in(helper: &str) -> Option<(String, String)> {
    let context = context(helper);
    assert_somewhere(helper);

    let bound = held(&context).filter(|_| !on_central())?;
    assert_nameable(helper, &bound.key, &bound.id);

    Some((bound.key.clone(), name_id(&bound.id)))
}

/// Whose entry a tenant cache store reads or writes for the current work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Owner {
    Central,
    /// A tenant's key and primary key, as the primary key is written in a name.
    Tenant {
        key: String,
        id: String,
    },
}

/// Whose entry a tenant cache store reads or writes for the current work, asked again on every
/// operation.
///
/// Work bound to a tenant is that tenant's only while it's on the tenant's connection: the code
/// around a request's identification shares its context but runs on the central connection, and
/// so is neither. Work bound to no tenant is central only when it's clean: on the central
/// connection, carrying no tenant a job or workflow step would run as.
///
/// # Errors
///
/// Returns an error outside the application; in work that carries a tenant but isn't bound to it
/// yet, such as a queued job before `TenantAware` runs; in work that names half a tenant; with
/// `TENANCY_STRICT` in work that's neither a tenant's nor central; and in work on another
/// connection than its own. None of them can be told whose entries they'd read, and none is
/// central.
pub(crate) fn owner() -> laravel::Result<Owner> {
    let Some(context) = Context::current() else {
        return Err(laravel::Error::msg(
            "a tenant cache store was used outside the application, where there's no telling \
             which tenant the work belongs to: use it while a request, command or job runs, or \
             in a task spawned with `laravel::task::spawn`",
        ));
    };
    let carried = carried()?;
    let default = db::manager().default_connection_name();
    if let Some(bound) = held(&context) {
        if default != bound.connection {
            return Err(laravel::Error::msg(
                "a tenant cache store was used by work bound to a tenant but no longer on its \
                 connection, such as a global middleware after the request's tenant was \
                 identified: run that work inside `tenancy::central(..)`, or as the tenant",
            ));
        }
        let carries_another = carried
            .as_ref()
            .is_some_and(|(key, id)| *key != bound.key || !same_id(id, &bound.id, bound.ulid));
        if !crate::tenancy::is_key(&bound.key) || !nameable(&bound.id) || carries_another {
            return Err(laravel::Error::msg(
                "a tenant cache store can't name this work's tenant: its key or primary key can't \
                 go in a name, or the work carries another tenant",
            ));
        }

        return Ok(Owner::Tenant {
            key: bound.key.clone(),
            id: name_id(&bound.id),
        });
    }
    if carried.is_some() {
        return Err(laravel::Error::msg(
            "a tenant cache store was used by work that carries a tenant but doesn't run as it \
             yet, such as a queued job before its `TenantAware` middleware: use the cache inside \
             the job's handler, or in `tenancy::central(..)` for central entries",
        ));
    }
    if default == NOWHERE {
        return Err(laravel::Error::msg(
            "a tenant cache store was used in work that's neither a tenant's nor central: with \
             `TENANCY_STRICT`, use it as a tenant, or inside `tenancy::central(..)`",
        ));
    }
    if default != central_connection() {
        return Err(laravel::Error::msg(
            "a tenant cache store was used by work on a connection that's neither the central one \
             nor a tenant's: use it inside `tenancy::central(..)` for central entries",
        ));
    }

    Ok(Owner::Central)
}

/// A primary key as it goes in a name. Some stores compare names without regard to case, such as
/// MySQL with its default collation and the file systems macOS and Windows use by default, so two
/// keys that differ only in case, `AbC` and `abc`, would share every name there. Lowercase letters,
/// digits, `-`, and `_` stay as they are, and each capital becomes `=` and the letter in
/// lowercase: `AbC` is named `=ab=c`. Integers, UUIDs and Laravel Rust's ULIDs have no capitals,
/// so their names don't change.
pub(crate) fn name_id(id: &str) -> String {
    let mut named = String::with_capacity(id.len());
    for character in id.chars() {
        if character.is_ascii_uppercase() {
            named.push('=');
            named.push(character.to_ascii_lowercase());
        } else {
            named.push(character);
        }
    }

    named
}

/// Panics when work that's neither a tenant's nor central asks for a name, with
/// `TENANCY_STRICT`: the name unchanged would be the one every tenant shares.
#[track_caller]
pub(crate) fn assert_somewhere(helper: &str) {
    assert!(
        !nowhere(),
        "`{helper}` ran nowhere: with `TENANCY_STRICT`, run it as a tenant, or inside `tenancy::central(..)`"
    );
}

/// Panics when a tenant's primary key can't go in a name.
#[track_caller]
pub(crate) fn assert_nameable(helper: &str, key: &str, id: &str) {
    assert!(
        nameable(id),
        "`{helper}` can't name the tenant `{key}`: its primary key `{}` has to be made of ASCII \
         letters, digits, `-`, and `_`, at most 64 of them, to go in a name",
        id.escape_debug(),
    );
}

/// Whether a primary key can go in a name as it is: an integer, a UUID, or a ULID can. A key with
/// a separator in it, such as `/`, `:`, `.`, or `@`, could make two tenants' names the same, or
/// climb out of a tenant's directory, so it's refused rather than escaped.
pub(crate) fn nameable(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Whether a primary key read back from where it was recorded (a database's record of whose it
/// is, a job, a session, a token) is `id`, the tenant's primary key now.
///
/// A ULID is the same ULID in either case. Laravel Rust 0.3 wrote them in uppercase and 0.4
/// writes them in lowercase, and reads either as the same key, so one recorded before an
/// upgrade still names its tenant. That holds only when `ulid` says the tenant model's key is a
/// `laravel::str::Ulid`: a text key that merely looks like one is another tenant's in another
/// case. Every other key has to match exactly.
pub(crate) fn same_id(recorded: &str, id: &str, ulid: bool) -> bool {
    recorded == id
        || (ulid && is_ulid(recorded) && is_ulid(id) && recorded.eq_ignore_ascii_case(id))
}

/// An index for one command's snapshot. A recorded ID has no type information, so
/// keep exact and ULID lookups separate. Only the current tenant can opt into folding.
/// Keep the first match, just like a linear search with `same_id`.
pub(crate) struct IdIndex<'a> {
    exact: std::collections::HashMap<&'a str, usize>,
    ulids: std::collections::HashMap<String, usize>,
}

impl<'a> IdIndex<'a> {
    pub(crate) fn recorded(ids: impl Iterator<Item = &'a str>) -> Self {
        Self::current(ids.map(|id| (id, true)))
    }

    pub(crate) fn current(ids: impl Iterator<Item = (&'a str, bool)>) -> Self {
        let mut index = Self {
            exact: std::collections::HashMap::new(),
            ulids: std::collections::HashMap::new(),
        };
        for (position, (id, ulid)) in ids.enumerate() {
            index.exact.entry(id).or_insert(position);
            if ulid && is_ulid(id) {
                index
                    .ulids
                    .entry(id.to_ascii_lowercase())
                    .or_insert(position);
            }
        }
        index
    }

    pub(crate) fn first(&self, id: &str, ulid: bool) -> Option<usize> {
        if ulid && !self.ulids.is_empty() && is_ulid(id) {
            self.ulids.get(&id.to_ascii_lowercase()).copied()
        } else {
            self.exact.get(id).copied()
        }
    }

    pub(crate) fn contains_recorded(&self, recorded: &str) -> bool {
        self.exact.contains_key(recorded)
            || (!self.ulids.is_empty()
                && is_ulid(recorded)
                && self.ulids.contains_key(&recorded.to_ascii_lowercase()))
    }
}

/// Whether `text` is a ULID, in either case: 26 characters of Crockford's base 32, the first no
/// higher than `7`.
pub(crate) fn is_ulid(text: &str) -> bool {
    text.len() == 26
        && text.starts_with(|first: char| ('0'..='7').contains(&first))
        && text.bytes().all(|byte| {
            matches!(
                byte.to_ascii_uppercase(),
                b'0'..=b'9' | b'A'..=b'H' | b'J' | b'K' | b'M' | b'N' | b'P'..=b'T' | b'V'..=b'Z'
            )
        })
}

/// Binds the request's context to `bound` for the rest of its life, then runs the rest of the
/// request on the tenant's connection.
///
/// A request is identified this way: its context already belongs to it alone, and holds its
/// session and cookies, which a new context wouldn't.
///
///
/// # Errors
///
/// Returns a `404` when the request already runs as another tenant, as when a tenant's domain is
/// asked for a path that names a different tenant.
pub(crate) async fn bind(bound: Bound, next: Next, request: Request) -> laravel::Result<Response> {
    // A tenant's signed URL names its tenant by primary key. Brought to another tenant, or to a
    // later tenant given the same key, it's refused, whatever its signature says.
    let named = crate::url::tenants_named(request.uri().query());
    if !named.is_empty()
        && !matches!(named.as_slice(), [only] if same_id(only, &bound.id, bound.ulid))
    {
        return Err(laravel::abort_with(
            403,
            laravel::lang::get!("this link was signed for another tenant"),
        ));
    }
    let context = context("tenancy");
    let slot = framework::local::<Slot>(&context);
    let held = slot.0.get_or_init(|| Arc::new(bound.clone()));
    if **held != bound {
        return Err(laravel::Error::from(crate::http::TenantNotFound));
    }

    laravel::context::add(VALUE, &bound.key);
    laravel::context::add_hidden(HIDDEN, &bound.key);
    laravel::context::add_hidden(HIDDEN_ID, &bound.id);

    let response = WORKING
        .scope(
            (),
            db::using_connection(bound.connection, async {
                let response = framework::finishing(next.run(request)).await;

                // The response's body can be read after this middleware returns, by code that's no
                // longer on the tenant's connection. Reading it in this context keeps a body that
                // queries as it's read, such as a streamed export, on the tenant's database.
                framework::read_body_in_current_context(response)
            }),
        )
        .await;

    Ok(response)
}

/// Runs `future` as the tenant `bound`, in a context of its own.
///
/// The new context starts with the caller's context values, so its log lines stay correlated, and
/// with none of its `once` results, request, or database transaction.
pub(crate) async fn enter<F: Future>(bound: Bound, future: F) -> F::Output {
    let context = context("TenantOperations::run()");
    if held(&context).is_some_and(|held| *held == bound) {
        // The context is this tenant's already. Its work may still be on another connection.
        if db::manager().default_connection_name() == bound.connection {
            return future.await;
        }

        return db::using_connection(bound.connection, framework::finishing(future)).await;
    }

    let fresh = framework::fresh(&context);
    framework::values(&context).restore(&fresh, |logged, hidden| {
        logged.insert(VALUE.to_owned(), bound.key.clone().into());
        hidden.insert(HIDDEN.to_owned(), bound.key.clone().into());
        hidden.insert(HIDDEN_ID.to_owned(), bound.id.clone().into());
    });

    let connection = bound.connection.clone();
    let _ = framework::local::<Slot>(&fresh).0.set(Arc::new(bound));

    // On the heap, like every future that starts a context: a few of them nested, each holding
    // the next, would otherwise outgrow a thread's stack.
    Box::pin(fresh.scope(WORKING.scope(
        (),
        db::using_connection(connection, framework::finishing(future)),
    )))
    .await
}

fn clear_tenant(
    logged: &mut serde_json::Map<String, serde_json::Value>,
    hidden: &mut serde_json::Map<String, serde_json::Value>,
) {
    logged.remove(VALUE);
    hidden.remove(HIDDEN);
    hidden.remove(HIDDEN_ID);
}

/// Runs `future` in the central context: on the application's default connection, as no tenant.
///
/// Inside a tenant's request or job, this is how you reach the central database:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # #[laravel::model::model]
/// # pub struct Project { pub id: i64, pub name: String }
/// # type Plan = Project;
/// # async fn example() -> laravel::Result<()> {
/// let plans = tenancy::central(async { Plan::query().get().await }).await?;
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
///
/// The future runs in a context of its own, as [`TenantOperations::run`](crate::TenantOperations::run)
/// describes. In the central context already, it runs as it is.
///
/// A global middleware that works after the rest of the request has returned is on the central
/// database, in the request's context, which still names the request's tenant to the jobs it
/// dispatches. Wrap that work in `central` to leave the tenant behind entirely.
///
/// # Panics
///
/// Panics outside the application.
pub async fn central<F: Future>(future: F) -> F::Output {
    let context = context("tenancy::central()");
    let values = framework::values(&context);
    let hidden = values.hidden();
    // Central already means no tenant anywhere: none bound to the context, none named in the
    // values a dispatched job would carry, and queries going to the central database. Anything
    // less, and the work moves to a context that has all three.
    if held(&context).is_none()
        && !hidden.contains_key(HIDDEN)
        && !hidden.contains_key(HIDDEN_ID)
        && on_central()
    {
        return future.await;
    }

    let holder = held(&context).or_else(|| holding(&context));
    let carries =
        hidden.contains_key(HIDDEN) || hidden.contains_key(HIDDEN_ID) || carrying(&context);
    let fresh = framework::fresh(&context);
    if let Some(holder) = holder {
        let _ = framework::local::<Holding>(&fresh).0.set(holder);
    }
    if carries {
        let _ = framework::local::<Carrying>(&fresh).0.set(());
    }
    values.restore(&fresh, clear_tenant);
    Box::pin(fresh.scope(db::using_connection(
        central_connection(),
        framework::finishing(future),
    )))
    .await
}

/// Runs `future` in a central context of its own that starts empty: none of the caller's context
/// values, `once` results, request or transactions, on the central connection. For the package's
/// own work that serves many tenants one after another, such as delivering lifecycle events, so
/// nothing one tenant's listener leaves in its context reaches the next tenant's.
pub(crate) async fn clean_central<F: Future>(future: F) -> F::Output {
    let fresh = framework::fresh(&context("tenancy::central()"));

    Box::pin(fresh.scope(db::using_connection(
        central_connection(),
        framework::finishing(future),
    )))
    .await
}

/// Runs `future`, the package's own read or write of central data, as [`central`] does, but inside
/// the caller's transaction on the central connection when there is one, whatever tenant the work
/// runs as and whatever connection it has selected. A tenant created in that transaction, or a pending
/// tenant handed out in it, is then seen as the transaction left it, not as it was committed.
///
/// # Errors
///
/// Returns an error when the central connection isn't configured.
pub(crate) async fn central_read<F: Future>(future: F) -> laravel::Result<F::Output> {
    if !db::connection(&central_connection())?.in_transaction() {
        return Ok(central(future).await);
    }
    let context = context("tenancy::central()");
    let values = framework::values(&context);
    let hidden = values.hidden();
    if held(&context).is_none()
        && !hidden.contains_key(HIDDEN)
        && !hidden.contains_key(HIDDEN_ID)
        && on_central()
    {
        return Ok(future.await);
    }

    // A context of its own, as `central` makes, that keeps the caller's transactions. Only the
    // central one is reached from it: no tenant is bound to it, so a tenant's connection refuses
    // its queries.
    let holder = held(&context).or_else(|| holding(&context));
    let fresh = framework::fresh_in_transaction(&context);
    if let Some(holder) = holder {
        let _ = framework::local::<Holding>(&fresh).0.set(holder);
    }
    values.restore(&fresh, clear_tenant);

    Ok(Box::pin(fresh.scope(db::using_connection(
        central_connection(),
        framework::finishing(future),
    )))
    .await)
}

tokio::task_local! {
    /// The tenant pool the package itself is looking at, from outside the tenant's work: the check
    /// that a tenant's database isn't the central one runs on the tenant's pool, in a context of
    /// its own.
    static INSPECTING: String;
}

/// Runs `future`, the package's own look at the tenant pool `connection`, where the pool's
/// queries would otherwise be refused as work that isn't the tenant's.
pub(crate) async fn inspecting<F: Future>(connection: &str, future: F) -> F::Output {
    INSPECTING.scope(connection.to_owned(), future).await
}

/// Whether `connection` is the name of a tenant's pool, as `Tenancy` names them:
/// `tenant_{key}#{generation}`. Your application's own connections can't have such a name: the
/// provider refuses one at boot.
pub(crate) fn is_tenant_pool(connection: &str) -> bool {
    connection.starts_with("tenant_") && connection.contains('#')
}

/// Refuses a query, or a transaction, on a tenant's pool from work that isn't bound to that pool.
///
/// Work is bound to a tenant's pool for its whole life, and a query with no connection of its own
/// goes to the pool the work is bound to. A query that names a tenant's pool from anywhere else
/// is one that escaped its work: a connection handle or a model kept from a tenant's request and
/// used by another tenant's, by central work, or by a task started with raw `tokio::spawn`. It
/// would read and write the first tenant's data from work that isn't that tenant's, so it's
/// refused before it takes a connection from the pool.
pub(crate) fn check_query(connection: &str) -> laravel::Result<()> {
    if !is_tenant_pool(connection) {
        return Ok(());
    }
    if INSPECTING
        .try_with(|inspected| inspected == connection)
        .unwrap_or(false)
    {
        return Ok(());
    }
    let bound = Context::current().and_then(|context| held(&context));
    if bound
        .as_ref()
        .is_some_and(|bound| bound.connection == connection)
    {
        return Ok(());
    }

    let tenant = connection
        .strip_prefix("tenant_")
        .and_then(|rest| rest.split('#').next())
        .unwrap_or(connection);
    let running = match &bound {
        Some(bound) => format!("work that runs as the tenant `{}`", bound.key),
        None if Context::current().is_some() => "central work".to_owned(),
        None => "work outside the application, such as a task started with raw `tokio::spawn`"
            .to_owned(),
    };
    Err(laravel::Error::msg(format!(
        "a query on the database connection of the tenant `{tenant}` (`{connection}`) came from \
         {running}, so it was refused: a connection or model kept from one tenant's work can't be \
         used by other work. Run it as that tenant, with `run`, instead"
    )))
}

/// Runs the rest of a request to a central domain on the central connection, with
/// `TENANCY_STRICT`, where nothing is central unless it's put there. A request's context is its
/// own already, so nothing else about it changes.
pub(crate) async fn bind_central(next: Next, request: Request) -> Response {
    run_rest_on(central_connection(), next, request).await
}

/// Runs the rest of a request on no connection at all, until something further in identifies its
/// tenant: a query with no connection of its own fails, as with `TENANCY_STRICT`.
///
/// For a tenant's signed URL brought to a central domain, which has to identify its tenant by
/// path before its handler reads anything.
pub(crate) async fn bind_nowhere(next: Next, request: Request) -> Response {
    run_rest_on(NOWHERE.to_owned(), next, request).await
}

async fn run_rest_on(connection: String, next: Next, request: Request) -> Response {
    db::using_connection(connection, async {
        // Its finish callbacks run here, on this connection, rather than after this middleware
        // returns, on whatever the default connection is there.
        let response = framework::finishing(next.run(request)).await;

        framework::read_body_in_current_context(response)
    })
    .await
}

/// File and mail operations must never outlive the scope that authorized them. A weak
/// reference neither holds a tenant pool open nor matches a later binding of the same key.
pub(crate) struct Guard(std::sync::Weak<Bound>);

impl Guard {
    pub(crate) fn capture() -> laravel::Result<Self> {
        let bound = current().ok_or_else(Self::outside)?;
        let guard = Self(Arc::downgrade(&bound));
        guard.check()?;
        Ok(guard)
    }

    fn outside() -> laravel::Error {
        laravel::Error::msg("this operation requires its original tenant scope")
    }

    fn check(&self) -> laravel::Result<()> {
        let bound = current().ok_or_else(Self::outside)?;
        if !self.0.ptr_eq(&Arc::downgrade(&bound)) || !matches!(owner()?, Owner::Tenant { .. }) {
            return Err(Self::outside());
        }
        Ok(())
    }

    pub(crate) async fn run<T>(
        &self,
        future: impl Future<Output = laravel::Result<T>>,
    ) -> laravel::Result<T> {
        let mut future = std::pin::pin!(future);
        std::future::poll_fn(|cx| {
            self.check()?;
            future.as_mut().poll(cx)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::{name_id, nameable, same_id};

    #[test]
    fn primary_keys_that_differ_only_in_case_get_names_that_differ_in_any_case() {
        assert_eq!(name_id("7"), "7");
        assert_eq!(
            name_id("01jd6qz3k8q4a5b6c7d8e9f0gh"),
            "01jd6qz3k8q4a5b6c7d8e9f0gh"
        );
        assert_eq!(name_id("AbC"), "=ab=c");
        let ids = ["abc", "AbC", "ABC", "aBc", "a-b_c", "A-B_C"];
        for (index, one) in ids.iter().enumerate() {
            for other in &ids[index + 1..] {
                assert!(
                    !name_id(one).eq_ignore_ascii_case(&name_id(other)),
                    "{one} and {other}"
                );
            }
        }
    }

    #[test]
    fn a_primary_key_goes_in_a_name_only_when_it_cant_be_mistaken_for_another() {
        for id in [
            "7",
            "01J9Z3K8Q4",
            "0b0e8f5e-3c1a-4c4e-9a7e-2f6d1c3b5a90",
            "a_b",
        ] {
            assert!(nameable(id), "{id}");
        }
        let long = "1".repeat(65);
        for id in [
            "",
            "../globex",
            "1:2",
            "1.2",
            "1@2",
            "1/2",
            "a b",
            "é",
            long.as_str(),
        ] {
            assert!(!nameable(id), "{id}");
        }
    }

    #[test]
    fn indexed_teardowns_match_the_same_ids_in_both_directions() {
        let ids = [
            "01JD6QZ3K8Q4A5B6C7D8E9F0GH",
            "01jd6qz3k8q4a5b6c7d8e9f0gh",
            "01jD6Qz3k8Q4A5B6C7d8E9f0gH",
            "01JD6QZ3K8Q4A5B6C7D8E9F0GI",
            "01jd6qz3k8q4a5b6c7d8e9f0gi",
            "01",
            "1",
            "A",
            "a",
            "",
        ];
        for start in 0..=ids.len() {
            let records = &ids[start..];
            let index = super::IdIndex::recorded(records.iter().copied());
            for ulid in [false, true] {
                let current = super::IdIndex::current(records.iter().map(|id| (*id, ulid)));
                for id in ids {
                    let expected = records.iter().position(|row| same_id(row, id, ulid));
                    assert_eq!(index.first(id, ulid), expected);
                    assert_eq!(current.contains_recorded(id), expected.is_some());
                }
            }
        }
    }

    #[test]
    fn a_ulid_recorded_in_uppercase_still_names_its_tenant_and_no_other_key_bends() {
        // Laravel Rust 0.3 recorded this ULID in uppercase; 0.4 gives it in lowercase.
        let (old, new) = ("01KCJ5VQ7XG3M2N8P4R6T9W0YZ", "01kcj5vq7xg3m2n8p4r6t9w0yz");
        assert!(same_id(old, new, true));
        assert!(same_id("7", "7", false));

        // A text key that only looks like a ULID is another tenant's in another case.
        assert!(!same_id(old, new, false));

        for (recorded, id) in [
            // Another ULID.
            ("01KCJ5VQ7XG3M2N8P4R6T9W0YZ", "01kcj5vq7xg3m2n8p4r6t9w0ya"),
            // Text that isn't a ULID matches only exactly, even for a ULID-keyed model.
            ("AbC", "abc"),
            ("01KCJ5VQ7XG3M2N8P4R6T9W0YZZ", "01kcj5vq7xg3m2n8p4r6t9w0yzz"),
            ("81KCJ5VQ7XG3M2N8P4R6T9W0YZ", "81kcj5vq7xg3m2n8p4r6t9w0yz"),
            ("01KCJ5VQ7XG3M2N8P4R6T9W0YU", "01kcj5vq7xg3m2n8p4r6t9w0yu"),
            ("", "0"),
        ] {
            assert!(!same_id(recorded, id, true), "{recorded} {id}");
        }
    }
}

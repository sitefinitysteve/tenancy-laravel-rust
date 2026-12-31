//! Events the package dispatches as a tenant's database is built, migrated, and dropped, as a
//! tenant is put down for maintenance and brought back up, and as someone signs in through an
//! impersonation token and ends that visit.
//!
//! Listen for them like any other event:
//!
//! ```no_run
//! # use laravel::prelude::*;
//! # struct Category;
//! # impl Category { async fn seed_defaults() -> laravel::Result<()> { Ok(()) } }
//! use laravel::event::{Event, listener};
//! use tenancy::events::DatabaseCreated;
//!
//! #[listener]
//! pub async fn seed_new_tenant(event: Event<DatabaseCreated>) -> laravel::Result<()> {
//!     event.run(async { Category::seed_defaults().await }).await
//! }
//! # fn main() {}
//! ```
//!
//! A database or maintenance event names the tenant by its key and primary key, and records where its data was. It
//! carries no model: reload yours by [`tenant_id`](DatabaseCreated::tenant_id) when you need it,
//! and expect the row to be gone, since a queued listener can run long after the tenant was
//! deleted. To work as the tenant, call `run`: it reads the tenant again, and runs your work only
//! while the tenant is still the one the event is about, under the same key, at the same
//! database. Otherwise it returns [`StaleTenantEvent`] and never starts your work.
//!
//! Listeners run in the central context, once the work is done. Outside a transaction, that's
//! before the method or command that did it returns, and a listener's error is returned by that
//! method or command, and stops the listeners after it. Inside a central transaction, the
//! database events wait for it to commit, listeners marked `at_dispatch` included, and a rollback
//! drops them, even if the work ran in a transaction on another connection that committed. A
//! listener's error then comes back from the central transaction, as a
//! `laravel::db::AfterCommitError`. Inside a transaction on another tenant's database, with no
//! central one, they wait for that transaction instead. A tenant's database can't be built or
//! migrated inside a transaction on its own database. The maintenance events are dispatched once
//! the change they announce has committed, in a transaction of their own, and
//! [`ImpersonationSignedIn`] and [`ImpersonationEnded`] once the sign-in or the visit's end is done,
//! whatever transaction is around it. Each of these
//! events can be queued with `#[listener(queued)]`. A queued listener gets a copy of the event
//! restored from the queue, which may run as the tenant only while it takes requests: see
//! [`DatabaseCreated::run`].
//!
//! With `TENANCY_ISOLATION=rows` tenants have no database of their own, so the database events
//! aren't dispatched.
//!
//! Console notifications are synchronous, central and best effort. They carry observations only.
//! They cannot be queued or used to enter tenant scope. Check ownership again before starting work.

mod operations;

pub use crate::storage::{DiskScanGap, DiskScanStatus};
pub use operations::{
    CommandOutcome, MigrationRolloutStopped, TenantCommandFinished, TenantCommandStarting,
    TenantDiskScanFinished,
};
pub(crate) use operations::{command_finished, command_starting, disk_scanned, rollout_stopped};

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use laravel::Result;
use serde::{Deserialize, Serialize};

use crate::provisioning::Permit;
use crate::scope;
use crate::tenancy::Tenancy;
use crate::tenant::Entry;

/// The error `run` returns when an event can't run as its tenant any more: the tenant was
/// deleted, was given another key, moved to another database, was handed out since a pending
/// build, or changed state since a maintenance event. The work passed to `run` never started.
///
/// Running again won't help, so a queued listener can stop retrying:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # async fn example(error: laravel::Error) -> laravel::Result<()> {
/// if error.is::<tenancy::events::StaleTenantEvent>() {
///     return Ok(());
/// }
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the `{event}` event about the tenant `{key}` can't run as it: {why}")]
pub struct StaleTenantEvent {
    event: &'static str,
    key: String,
    why: &'static str,
}

/// A tenant's database was created, and its tenant migrations have run. This isn't the tenant
/// being ready for requests: with provisioning, its recipe may still be running.
///
/// Dispatched when [`create_database`](crate::TenantOperations::create_database),
/// `tenants:migrate`, `tenants:migrate-fresh` or `tenants:pending-create` creates the tenant's
/// database, or claims an empty one already there for it, once its migrations have run. Calling
/// it again for a database that's already the tenant's dispatches nothing.
/// Seed a new tenant's database from a listener, with [`run`](Self::run).
///
/// It comes from the call that created the database, once that call has migrated it: if that
/// call fails, a later one that finds the database there doesn't dispatch it. Two calls at once
/// for the same new tenant can each dispatch it, so a listener should do no harm when it runs
/// twice.
#[derive(Debug, laravel::queue::Queueable)]
pub struct DatabaseCreated {
    tenant: Subject,
}

/// Tenant migrations ran on a tenant's database.
///
/// Dispatched by [`migrate`](crate::TenantOperations::migrate),
/// [`create_database`](crate::TenantOperations::create_database), and the commands that migrate,
/// when at least one migration ran. For a new database it comes before [`DatabaseCreated`].
#[derive(Debug, laravel::queue::Queueable)]
pub struct DatabaseMigrated {
    tenant: Subject,
    migrations: usize,
}

/// A tenant's database was dropped, with everything in it.
///
/// Dispatched by [`drop_database`](crate::TenantOperations::drop_database), `tenants:drop`,
/// `tenants:migrate-fresh`, and `tenants:pending-clear`, when there was a database to drop. The
/// tenant is read before its database is dropped, so the event names it even when its row is
/// deleted first. Its [`run`](Self::run) always refuses, even once the database is built again.
#[derive(Debug, laravel::queue::Queueable)]
pub struct DatabaseDropped {
    tenant: Subject,
}

/// A tenant was put down for maintenance by `tenants:down`. Putting down a tenant that's down
/// already doesn't dispatch it again.
#[derive(Debug, laravel::queue::Queueable)]
pub struct MaintenanceModeEnabled {
    tenant: Subject,
}

/// A tenant was brought back up by `tenants:up`. Bringing up a tenant that's up already doesn't
/// dispatch it again.
#[derive(Debug, laravel::queue::Queueable)]
pub struct MaintenanceModeDisabled {
    tenant: Subject,
}

/// A tenant is ready for its customer: its provisioning's recipe finished, or a sign-up was
/// handed it from the pool of pending tenants with
/// [`pull_pending`](crate::TenantOperations::pull_pending).
///
/// It's recorded in the central transaction that makes the tenant ready, or hands it out, so it
/// goes out only once that commits, and isn't lost if the process stops right after. It's
/// delivered from that record by a queued job, and by `tenants:dispatch-events`, which the
/// provider schedules every minute, until every listener returns. A listener can run again for
/// the same event, as after another listener fails or a process stops mid-delivery, so key work
/// that mustn't happen twice by [`id`](Self::id). Tenants that were ready before the upgrade,
/// adopted with `provisioning:adopt`, or set up again elsewhere, get none.
///
/// ```no_run
/// # use laravel::prelude::*;
/// # use laravel::event::{Event, listener};
/// # use tenancy::events::{TenantReady, TenantDeprovisioned};
/// # struct WelcomeMail;
/// # impl WelcomeMail { async fn send_once(_: &str) -> laravel::Result<()> { Ok(()) } }
/// # struct Exports;
/// # impl Exports { async fn delete_for(_: &str, _: &str) -> laravel::Result<()> { Ok(()) } }
/// #[listener(queued)]
/// pub async fn welcome(event: Event<TenantReady>) -> laravel::Result<()> {
///     event.run(async { WelcomeMail::send_once(event.id()).await }).await
/// }
/// # fn main() {}
/// ```
#[derive(Debug, laravel::queue::Queueable)]
pub struct TenantReady {
    ready: Ready,
}

impl TenantReady {
    /// What made the tenant ready, once: its provisioning's ID, or an ID of the hand-out's own.
    /// It's the same however many times the event is delivered, so use it to keep a listener's
    /// effects from happening twice.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.ready.id
    }

    /// Whether the tenant was a pending tenant handed to a sign-up, rather than made ready by its
    /// provisioning's recipe.
    #[must_use]
    pub fn was_pending(&self) -> bool {
        self.ready.tenant.source == Source::HandedOut
    }

    /// The key of the tenant the event is about, as it was when it became ready.
    #[must_use]
    pub fn tenant_key(&self) -> &str {
        &self.ready.tenant.key
    }

    /// The tenant's primary key, as text. No other tenant ever has it, so reload your model by
    /// it, and expect it to be gone.
    #[must_use]
    pub fn tenant_id(&self) -> &str {
        &self.ready.tenant.id
    }

    /// Runs `work` as the tenant the event is about, and returns what it returns.
    ///
    /// The tenant is read again from the central database first, and `work` runs only while
    /// it's the same tenant, under the same key, at the same database, taking requests, and
    /// still ready the way the event says: under the same provisioning, or handed out and not
    /// pending again.
    ///
    /// # Errors
    ///
    /// Returns [`StaleTenantEvent`] when the tenant isn't the one the event is about any more.
    /// Returns the same errors as [`try_run`](crate::TenantOperations::try_run) when the tenant
    /// can't run now, such as a `503` while it's down, and otherwise whatever `work` returns.
    pub async fn run<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        enter("TenantReady", &self.ready.tenant, Kind::Ready, work).await
    }
}

/// What a [`TenantReady`] records.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "StoredReady", into = "StoredReady")]
struct Ready {
    tenant: Subject,
    id: String,
}

/// A [`Ready`] as the queue stores it, by the version of the package that stored it.
#[derive(Serialize, Deserialize)]
#[serde(tag = "version", deny_unknown_fields)]
enum StoredReady {
    #[serde(rename = "1")]
    V1 { tenant: Subject, id: String },
}

impl TryFrom<StoredReady> for Ready {
    type Error = String;

    fn try_from(stored: StoredReady) -> std::result::Result<Self, String> {
        let StoredReady::V1 { tenant, id } = stored;
        let made_ready = match &tenant.source {
            Source::Recipe { operation } => *operation == id,
            Source::HandedOut => true,
            Source::Ordinary | Source::Pool => false,
        };
        if id.is_empty() || !made_ready {
            return Err(
                "a `TenantReady` event doesn't say what made its tenant ready, as a forged or \
                 damaged job would"
                    .to_owned(),
            );
        }

        Ok(Self { tenant, id })
    }
}

impl From<Ready> for StoredReady {
    fn from(ready: Ready) -> Self {
        Self::V1 {
            tenant: ready.tenant,
            id: ready.id,
        }
    }
}

/// A tenant's teardown finished: its database, schema or file, and its accounts, are gone, and
/// its row was kept closed by [`deprovision`](crate::TenantOperations::deprovision) or deleted by
/// `tenants:prune`.
///
/// It's recorded in the central transaction that finishes the teardown, and delivered from that
/// record at least once, as [`TenantReady`] is. It names the tenant as it was, and carries
/// nothing that reaches the tenant: there's no `run`, since there's nothing left to run as. Clean
/// up what your application keeps elsewhere, such as files and accounts with other services, by
/// the tenant's primary key, and key that work by [`id`](Self::id) so it happens once.
///
/// ```no_run
/// # use laravel::prelude::*;
/// # use laravel::event::{Event, listener};
/// # use tenancy::events::{TenantReady, TenantDeprovisioned};
/// # struct WelcomeMail;
/// # impl WelcomeMail { async fn send_once(_: &str) -> laravel::Result<()> { Ok(()) } }
/// # struct Exports;
/// # impl Exports { async fn delete_for(_: &str, _: &str) -> laravel::Result<()> { Ok(()) } }
/// #[listener(queued, retry_for = 1.hours())]
/// pub async fn remove_exports(event: Event<TenantDeprovisioned>) -> laravel::Result<()> {
///     Exports::delete_for(event.tenant_id(), event.id()).await
/// }
/// # fn main() {}
/// ```
#[derive(Debug, laravel::queue::Queueable)]
pub struct TenantDeprovisioned {
    deprovisioned: Deprovisioned,
}

impl TenantDeprovisioned {
    /// The teardown's ID, the same however many times the event is delivered.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.deprovisioned.id
    }

    /// The tenant's primary key, as text. No other tenant ever has it.
    #[must_use]
    pub fn tenant_id(&self) -> &str {
        &self.deprovisioned.tenant_id
    }

    /// The key the tenant had when its teardown was claimed. Another tenant may have it by the
    /// time the event is delivered.
    #[must_use]
    pub fn tenant_key(&self) -> &str {
        &self.deprovisioned.tenant_key
    }
}

/// What a [`TenantDeprovisioned`] records.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "StoredDeprovisioned", into = "StoredDeprovisioned")]
struct Deprovisioned {
    id: String,
    tenant_id: String,
    tenant_key: String,
}

/// A [`Deprovisioned`] as the queue stores it, by the version of the package that stored it.
#[derive(Serialize, Deserialize)]
#[serde(tag = "version", deny_unknown_fields)]
enum StoredDeprovisioned {
    #[serde(rename = "1")]
    V1 {
        id: String,
        tenant_id: String,
        tenant_key: String,
    },
}

impl TryFrom<StoredDeprovisioned> for Deprovisioned {
    type Error = String;

    fn try_from(stored: StoredDeprovisioned) -> std::result::Result<Self, String> {
        let StoredDeprovisioned::V1 {
            id,
            tenant_id,
            tenant_key,
        } = stored;
        if id.is_empty() || tenant_id.is_empty() || tenant_key.is_empty() {
            return Err(
                "a `TenantDeprovisioned` event doesn't name its teardown and tenant, as a damaged \
                 job would"
                    .to_owned(),
            );
        }

        Ok(Self {
            id,
            tenant_id,
            tenant_key,
        })
    }
}

impl From<Deprovisioned> for StoredDeprovisioned {
    fn from(deprovisioned: Deprovisioned) -> Self {
        Self::V1 {
            id: deprovisioned.id,
            tenant_id: deprovisioned.tenant_id,
            tenant_key: deprovisioned.tenant_key,
        }
    }
}

/// Someone signed in as a tenant's user through
/// [`impersonation::sign_in`](crate::impersonation::sign_in).
///
/// Dispatched once the session is signed in, before the redirect. A token that's refused, or a
/// user who isn't there, dispatches nothing. A listener's error is reported, and doesn't undo
/// the sign-in. It's a record of who signed in as whom: it has no `run`.
#[derive(Debug, laravel::queue::Queueable)]
pub struct ImpersonationSignedIn {
    signed_in: SignedIn,
}

impl ImpersonationSignedIn {
    /// The key of the tenant the user was signed in on.
    #[must_use]
    pub fn tenant_key(&self) -> &str {
        let SignedIn::V1 { tenant_key, .. } = &self.signed_in;
        tenant_key
    }

    /// The tenant's primary key, as text.
    #[must_use]
    pub fn tenant_id(&self) -> &str {
        let SignedIn::V1 { tenant_id, .. } = &self.signed_in;
        tenant_id
    }

    /// The key of the user who was signed in, as text.
    #[must_use]
    pub fn user_id(&self) -> &str {
        let SignedIn::V1 { user_id, .. } = &self.signed_in;
        user_id
    }

    /// The key of whoever the token named as impersonating the user, as text, or `None` when it
    /// named nobody.
    #[must_use]
    pub fn impersonator_id(&self) -> Option<&str> {
        let SignedIn::V1 {
            impersonator_id, ..
        } = &self.signed_in;
        impersonator_id.as_deref()
    }
}

/// What a sign-in event records, by the version of the package that recorded it, so a queued
/// copy from another version is refused rather than misread.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "version", deny_unknown_fields)]
enum SignedIn {
    #[serde(rename = "1")]
    V1 {
        tenant_key: String,
        tenant_id: String,
        user_id: String,
        impersonator_id: Option<String>,
    },
}

/// Someone who was impersonating a tenant's user ended the visit with
/// [`impersonation::finish`](crate::impersonation::finish).
///
/// Dispatched once the user is signed out and the session is a new one. A session that nobody is
/// impersonating in, one that has ended already, and a sign-out that fails dispatch nothing. Nor
/// does a visit that ends any other way, such as an ordinary logout, a closed browser or an
/// expired session, so don't take a missing event to mean that the visit is still going. A
/// listener's error is reported, and the visit has still ended. It's a record of who left whom: it
/// has no `run`.
#[derive(Debug, laravel::queue::Queueable)]
pub struct ImpersonationEnded {
    ended: Ended,
}

impl ImpersonationEnded {
    /// The key of the tenant the user was signed in on.
    #[must_use]
    pub fn tenant_key(&self) -> &str {
        let Ended::V1 { tenant_key, .. } = &self.ended;
        tenant_key
    }

    /// The tenant's primary key, as text.
    #[must_use]
    pub fn tenant_id(&self) -> &str {
        let Ended::V1 { tenant_id, .. } = &self.ended;
        tenant_id
    }

    /// The ID of the user who was impersonated, as text: their
    /// [`auth_id`](laravel::auth::Authenticatable::auth_id), which is the primary key unless your
    /// user model says otherwise.
    #[must_use]
    pub fn user_id(&self) -> &str {
        let Ended::V1 { user_id, .. } = &self.ended;
        user_id
    }

    /// The key of whoever was impersonating the user, as text.
    #[must_use]
    pub fn impersonator_id(&self) -> &str {
        let Ended::V1 {
            impersonator_id, ..
        } = &self.ended;
        impersonator_id
    }
}

/// What an [`ImpersonationEnded`] records, by the version of the package that recorded it, as
/// [`SignedIn`] is.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "version", deny_unknown_fields)]
enum Ended {
    #[serde(rename = "1")]
    V1 {
        tenant_key: String,
        tenant_id: String,
        user_id: String,
        impersonator_id: String,
    },
}

macro_rules! tenant_event {
    ($event:ident, $kind:expr) => {
        impl $event {
            /// The key of the tenant the event is about, as it was when the event was dispatched.
            #[must_use]
            pub fn tenant_key(&self) -> &str {
                &self.tenant.key
            }

            /// The tenant's primary key, as text. No other tenant ever has it, so reload your
            /// model by it, and expect it to be gone.
            #[must_use]
            pub fn tenant_id(&self) -> &str {
                &self.tenant.id
            }

            /// Runs `work` as the tenant the event is about, and returns what it returns.
            ///
            /// The tenant is read again from the central database first, and `work` runs only
            /// while it's the same tenant, under the same key, at the same database. A listener
            /// that runs where the event was dispatched may do setup or repairs under the same
            /// rules as [`TenantOperations::run`](crate::TenantOperations::run), even while a new pending
            /// tenant hasn't been handed out yet, or while the tenant is down for the
            /// maintenance the event announced. A queued listener's copy runs only while the
            /// tenant takes requests. A dropped database's event, a pending tenant's event
            /// once the tenant is handed out or once restored from the queue, and a restored
            /// event about putting a tenant down never run.
            ///
            /// Build your queries inside the `async` block, as with `run` on the tenant: a query
            /// built before it is on the connection it was built on.
            ///
            /// # Errors
            ///
            /// Returns [`StaleTenantEvent`] when the tenant isn't the one the event is about any
            /// more, or the event may not run as it. Returns the same errors as
            /// [`try_run`](crate::TenantOperations::try_run) when the tenant can't run now, such as a
            /// `503` for a restored copy while it's down, and otherwise whatever `work` returns.
            pub async fn run<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
                enter(stringify!($event), &self.tenant, $kind, work).await
            }
        }
    };
}

tenant_event!(DatabaseCreated, Kind::Created);
tenant_event!(DatabaseMigrated, Kind::Migrated);
tenant_event!(DatabaseDropped, Kind::Dropped);
tenant_event!(MaintenanceModeEnabled, Kind::Down);
tenant_event!(MaintenanceModeDisabled, Kind::Up);

impl DatabaseMigrated {
    /// How many migrations ran.
    #[must_use]
    pub const fn migrations(&self) -> usize {
        self.migrations
    }
}

/// What an event is about: the tenant as the package saw it when it dispatched the event.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "Stored", into = "Stored")]
pub(crate) struct Subject {
    key: String,
    /// The tenant's primary key, as text.
    id: String,
    /// Where the tenant's data was, as [`Tenancy::location`] gives it.
    location: String,
    source: Source,
    /// Whether this is the event as it was dispatched, rather than a copy restored from a queue.
    /// Never stored, so a restored copy can't claim to be the original.
    original: bool,
    /// For an event about a pending tenant's database, raised once this process hands the tenant
    /// out. Never stored.
    handed_out: Option<Arc<AtomicBool>>,
}

/// What made the database the event is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Source {
    /// Anything but the two below.
    Ordinary,
    /// The build of a pending tenant that hadn't been handed out yet.
    Pool,
    /// A step of the provisioning `operation`, or for [`TenantReady`], that provisioning
    /// making the tenant ready.
    Recipe { operation: String },
    /// A sign-up was handed the tenant from the pool, for [`TenantReady`].
    HandedOut,
}

/// A [`Subject`] as the queue stores it, by the version of the package that stored it.
#[derive(Serialize, Deserialize)]
#[serde(tag = "version", deny_unknown_fields)]
enum Stored {
    #[serde(rename = "1")]
    V1 {
        tenant_key: String,
        tenant_id: String,
        location: String,
        source: Source,
    },
}

impl TryFrom<Stored> for Subject {
    type Error = String;

    fn try_from(stored: Stored) -> std::result::Result<Self, String> {
        let Stored::V1 {
            tenant_key,
            tenant_id,
            location,
            source,
        } = stored;
        let incomplete = tenant_key.is_empty()
            || tenant_id.is_empty()
            || location.is_empty()
            || matches!(&source, Source::Recipe { operation } if operation.is_empty());
        if incomplete {
            return Err(
                "a tenant event names its tenant without its key, primary key, or location, as a \
                 forged or damaged job would"
                    .to_owned(),
            );
        }

        Ok(Self {
            key: tenant_key,
            id: tenant_id,
            location,
            source,
            original: false,
            handed_out: None,
        })
    }
}

impl From<Subject> for Stored {
    fn from(subject: Subject) -> Self {
        Self::V1 {
            tenant_key: subject.key,
            tenant_id: subject.id,
            location: subject.location,
            source: subject.source,
        }
    }
}

/// Which event a [`Subject`] is in, for what `run` lets it do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Ready,
    Created,
    Migrated,
    Dropped,
    Down,
    Up,
}

/// What happened to a tenant, for [`dispatch`].
#[derive(Debug, Clone, Copy)]
pub(crate) enum Happened {
    Created,
    Migrated(usize),
    Dropped,
    Down,
    Up,
}

/// The subject of an event about `tenant`, read again from the central database's writer, or
/// `None` when its row is gone. Read before a drop, since the row may be deleted first.
///
/// The key and location are those of `tenant`, which is what the work was done to. Whether it
/// was pending comes from the application's model.
pub(crate) async fn subject(tenancy: &Tenancy, tenant: &Entry) -> Result<Option<Subject>> {
    // Read in the caller's central transaction when there is one, whatever connection the
    // caller is on: a tenant it created there isn't committed yet, and only that transaction sees
    // it.
    let current = Box::pin(scope::central_read((tenancy.catalog.fresh_by_id)(
        tenant.id.clone(),
    )))
    .await??
    .filter(|current| scope::same_id(&tenant.id, &current.id, current.ulid));
    let Some(current) = current else {
        return Ok(None);
    };
    let source = match &tenant.permit {
        Some(Permit::Step { operation, .. }) => Source::Recipe {
            operation: operation.clone(),
        },
        _ if current.pending => Source::Pool,
        _ => Source::Ordinary,
    };
    let handed_out = (source == Source::Pool).then(|| watch_hand_out(tenancy, &current.id));

    Ok(Some(Subject {
        key: tenant.key.clone(),
        id: current.id,
        location: tenancy.location(tenant)?,
        source,
        original: true,
        handed_out,
    }))
}

/// The events about pending tenants' databases an application has made, and its hand-outs under
/// way, for telling those events when their tenant is handed out.
#[derive(Default)]
pub(crate) struct PoolEvents(Arc<Mutex<Watching>>);

#[derive(Default)]
struct Watching {
    /// Each event's flag, by its tenant's primary key. Only weakly held: an event that's gone
    /// needs no telling.
    events: BTreeMap<String, Vec<Weak<AtomicBool>>>,
    /// How many hand-outs of each tenant are under way, by its primary key: claimed, in a
    /// transaction that hasn't ended yet.
    handing_out: BTreeMap<String, usize>,
}

/// A flag for a pool event about the tenant `id`, raised when the tenant is handed out. Raised
/// already while a hand-out of it is under way, even one this work can't see.
fn watch_hand_out(tenancy: &Tenancy, id: &str) -> Arc<AtomicBool> {
    let mut watching = tenancy
        .pool_events
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let flag = Arc::new(AtomicBool::new(watching.handing_out.contains_key(id)));
    let events = watching.events.entry(id.to_owned()).or_default();
    events.retain(|event| event.strong_count() > 0);
    events.push(Arc::downgrade(&flag));
    // Now and then, forget tenants whose events are all gone.
    if watching.events.len().is_power_of_two() {
        watching.events.retain(|_, events| {
            events.retain(|event| event.strong_count() > 0);
            !events.is_empty()
        });
    }

    flag
}

/// A hand-out of a pending tenant under way. While it's held, a pool event made about the tenant
/// starts out told it's been handed out.
pub(crate) struct HandingOut {
    watching: Arc<Mutex<Watching>>,
    id: String,
}

impl Drop for HandingOut {
    fn drop(&mut self) {
        let mut watching = self.watching.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = watching.handing_out.get_mut(&self.id) {
            *count -= 1;
            if *count == 0 {
                watching.handing_out.remove(&self.id);
            }
        }
    }
}

/// Tells every pool event about the tenant `id` that it's been handed out, the moment it's
/// claimed, before the claim commits and whatever context the claim was made in: a kept event
/// can't run as the tenant after that, even in a transaction or context that can't see the claim.
/// Events made while the returned hand-out is held are told too.
pub(crate) fn handed_out(tenancy: &Tenancy, id: &str) -> HandingOut {
    let mut watching = tenancy
        .pool_events
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *watching.handing_out.entry(id.to_owned()).or_default() += 1;
    for event in watching.events.remove(id).into_iter().flatten() {
        if let Some(flag) = event.upgrade() {
            flag.store(true, Ordering::Release);
        }
    }

    HandingOut {
        watching: Arc::clone(&tenancy.pool_events.0),
        id: id.to_owned(),
    }
}

/// Whether this application is handing out the tenant `id` in a transaction that hasn't ended.
pub(crate) fn is_handing_out(tenancy: &Tenancy, id: &str) -> bool {
    tenancy
        .pool_events
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .handing_out
        .contains_key(id)
}

/// Holds `handing_out` until the caller's central transaction ends, committed or rolled back, or
/// lets it go now outside one. Committed, the tenant isn't pending for anyone who reads it. Rolled
/// back, it's back in the pool, and new events about it are the pool's again.
pub(crate) async fn until_central_transaction_ends(handing_out: HandingOut) -> Result<()> {
    let central = laravel::db::connection(&scope::central_connection())?;
    if !central.in_transaction() {
        drop(handing_out);
        return Ok(());
    }
    // A commit runs the callback, and a rollback drops it unrun: either way the hand-out ends
    // with the transaction.
    Box::pin(central.transaction(async move |tx| {
        tx.after_commit(move || async move {
            drop(handing_out);
            Ok(())
        })
        .await
    }))
    .await
}

/// Dispatches the event for `happened` about `subject`, in the central context, so a listener's
/// queries and jobs never run as whichever tenant the caller was running as.
///
/// Inside a central transaction, the event waits for that transaction to commit, as Laravel's own
/// events do, listeners marked `at_dispatch` included, and a rollback drops it. It's registered
/// through a savepoint of the central transaction itself: Laravel's `db::after_commit` follows the
/// innermost transaction on any connection, which may be another connection's that commits before
/// the central one rolls back. A listener then sees only what was committed: a tenant created in
/// that transaction, and never a hand-out of a pending tenant that was rolled back. A listener's
/// error comes back from the transaction. With no central transaction, the event follows a
/// tenant's transaction the caller is in, or is dispatched at once.
pub(crate) async fn dispatch(subject: Subject, happened: Happened) -> Result<()> {
    let work = move || async move {
        let tenant = subject;
        let dispatch = async move {
            match happened {
                Happened::Created => laravel::event::dispatch(DatabaseCreated { tenant }).await,
                Happened::Migrated(migrations) => {
                    laravel::event::dispatch(DatabaseMigrated { tenant, migrations }).await
                }
                Happened::Dropped => laravel::event::dispatch(DatabaseDropped { tenant }).await,
                Happened::Down => laravel::event::dispatch(MaintenanceModeEnabled { tenant }).await,
                Happened::Up => laravel::event::dispatch(MaintenanceModeDisabled { tenant }).await,
            }
        };
        // Boxed, since listeners that run at once run inside the call that did the work.
        Box::pin(scope::central(dispatch)).await
    };
    let central = laravel::db::connection(&scope::central_connection())?;
    if central.in_transaction() {
        // Boxed: callers nest this inside transactions of their own, and the future is large.
        return Box::pin(central.transaction(async move |tx| tx.after_commit(work).await)).await;
    }

    laravel::db::after_commit(work).await
}

/// Dispatches [`ImpersonationSignedIn`] in the central context, and reports a listener's error
/// rather than returning it, since the sign-in it records is done.
pub(crate) async fn signed_in(
    tenant_key: String,
    tenant_id: String,
    user_id: String,
    impersonator_id: Option<String>,
) {
    let event = ImpersonationSignedIn {
        signed_in: SignedIn::V1 {
            tenant_key,
            tenant_id,
            user_id,
            impersonator_id,
        },
    };
    if let Err(error) = scope::central(laravel::event::dispatch(event)).await {
        laravel::report(error);
    }
}

/// Dispatches [`ImpersonationEnded`] in the central context, and reports a listener's error rather
/// than returning it, since the visit it records is over.
pub(crate) async fn impersonation_ended(
    tenant_key: String,
    tenant_id: String,
    user_id: String,
    impersonator_id: String,
) {
    let event = ImpersonationEnded {
        ended: Ended::V1 {
            tenant_key,
            tenant_id,
            user_id,
            impersonator_id,
        },
    };
    if let Err(error) = scope::central(laravel::event::dispatch(event)).await {
        laravel::report(error);
    }
}

/// Dispatches the [`TenantReady`] event `fact` records, in the central context. Called only by
/// the delivery of lifecycle events, outside any transaction.
pub(crate) async fn ready(fact: &crate::lifecycle::Fact) -> Result<()> {
    let source = match fact.source {
        crate::lifecycle::Source::Recipe => Source::Recipe {
            operation: fact.operation.clone(),
        },
        crate::lifecycle::Source::Pool => Source::HandedOut,
        // Read only for a `TenantReady` record, whose source is one of the two above.
        crate::lifecycle::Source::Explicit | crate::lifecycle::Source::Prune => {
            return Err(laravel::Error::msg(
                "a `TenantReady` record names a teardown as what made its tenant ready",
            ));
        }
    };
    let event = TenantReady {
        ready: Ready {
            tenant: Subject {
                key: fact.tenant_key.clone(),
                id: fact.tenant_id.clone(),
                location: fact.location.clone(),
                source,
                // Delivered from its record, long after the work that made the tenant ready, so
                // it may do only what a copy restored from the queue may.
                original: false,
                handed_out: None,
            },
            id: fact.operation.clone(),
        },
    };

    Box::pin(scope::central(laravel::event::dispatch(event))).await
}

/// Dispatches the [`TenantDeprovisioned`] event `fact` records, in the central context. Called
/// only by the delivery of lifecycle events, outside any transaction.
pub(crate) async fn deprovisioned(fact: &crate::lifecycle::Fact) -> Result<()> {
    let event = TenantDeprovisioned {
        deprovisioned: Deprovisioned {
            id: fact.operation.clone(),
            tenant_id: fact.tenant_id.clone(),
            tenant_key: fact.tenant_key.clone(),
        },
    };

    Box::pin(scope::central(laravel::event::dispatch(event))).await
}

const DROPPED: &str =
    "its database was dropped, and an event about a dropped database never runs as the tenant";

/// Runs `work` as the tenant `subject` names, when the event may.
async fn enter<T>(
    event: &'static str,
    subject: &Subject,
    kind: Kind,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    let tenancy = Tenancy::resolve().await;
    let tenant = Box::pin(admitted(&tenancy, event, subject, kind)).await?;
    // Its pool is checked again, even one that's warm: a warm pool says where the tenant was a
    // moment ago, not that the database there is still its own.
    let bound = tenancy.bound_checked(&tenant).await?;
    // Read again once bound, which may have waited for room: the tenant may have changed
    // meanwhile.
    let latest = Box::pin(admitted(&tenancy, event, subject, kind)).await?;
    // With provisioning, let in again as it is now, and as the caller's central transaction left
    // it: the tenant may have been closed while this waited for room, such as by a copy detached
    // while it was away, or in that transaction. A teardown claimed meanwhile closes it for good.
    Box::pin(crate::lifecycle::admit(&tenancy, &latest)).await?;
    Box::pin(scope::central_read(crate::provisioning::admit(
        &tenancy, &latest,
    )))
    .await??;

    scope::enter(bound, work).await
}

const HANDED_OUT: &str = "it was a pending tenant, and it has been handed out since";

/// Whether this application has handed out the pending tenant `subject` is about since the
/// subject was made, even in a transaction that hasn't committed.
fn was_handed_out(subject: &Subject) -> bool {
    subject
        .handed_out
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::Acquire))
}

/// The tenant `subject` names, read again from the central database's writer, when the event may
/// run as it.
async fn admitted(
    tenancy: &Tenancy,
    event: &'static str,
    subject: &Subject,
    kind: Kind,
) -> Result<Entry> {
    let stale = |why| {
        laravel::Error::from(StaleTenantEvent {
            event,
            key: subject.key.clone(),
            why,
        })
    };
    if kind == Kind::Dropped {
        return Err(stale(DROPPED));
    }
    // Checked before anything is read: a hand-out still open in a transaction would hold the
    // read until it ended, and the work waiting may be inside that same transaction.
    if subject.source == Source::Pool && was_handed_out(subject) {
        return Err(stale(HANDED_OUT));
    }
    // Inside a central transaction, as it's committed now: MySQL's repeatable read would answer
    // an ordinary read from a snapshot taken before the change.
    // Read in the caller's central transaction when there is one, whatever tenant or connection
    // the caller is on: a pending tenant handed out in it is handed out to this event too.
    let in_transaction = laravel::db::connection(&scope::central_connection())?.in_transaction();
    let read = if in_transaction {
        &tenancy.catalog.shared_by_id
    } else {
        &tenancy.catalog.fresh_by_id
    };
    let current = Box::pin(scope::central_read(read(subject.id.clone())))
        .await??
        .filter(|current| scope::same_id(&subject.id, &current.id, current.ulid))
        .ok_or_else(|| stale("it no longer exists"))?;
    if current.key != subject.key {
        return Err(stale("it has another key now"));
    }
    if tenancy.location(&current)? != subject.location {
        return Err(stale("its data is at another database now"));
    }
    match &subject.source {
        Source::Pool if !subject.original => {
            return Err(stale(
                "it was a pending tenant, and an event restored from the queue about a pending \
                 tenant's database never runs as it",
            ));
        }
        Source::Pool if !current.pending || was_handed_out(subject) => {
            return Err(stale(HANDED_OUT));
        }
        Source::Pool => {}
        Source::HandedOut if kind != Kind::Ready => {
            return Err(stale("only a `TenantReady` event is about a hand-out"));
        }
        Source::Ordinary | Source::Recipe { .. } | Source::HandedOut if current.pending => {
            return Err(stale("it's a pending tenant now"));
        }
        Source::Ordinary | Source::HandedOut => {}
        Source::Recipe { operation } => {
            // A ready event is about the provisioning that made the tenant ready, and the
            // tenant's provisioning must still be that one, and ready: one set up again since
            // doesn't inherit it.
            let current_operation = crate::provisioning::is_operation(
                tenancy,
                &current,
                operation,
                kind == Kind::Ready,
            );
            if !Box::pin(scope::central_read(current_operation)).await?? {
                return Err(stale("it was provisioned again since"));
            }
        }
    }
    if kind == Kind::Ready && matches!(subject.source, Source::Ordinary | Source::Pool) {
        return Err(stale(
            "a `TenantReady` event must say what made its tenant ready",
        ));
    }

    match kind {
        // However it's delivered, a ready event runs only while the tenant takes requests.
        Kind::Ready => current.open(),
        Kind::Created | Kind::Migrated if subject.original => Ok(current),
        Kind::Created | Kind::Migrated | Kind::Up => current.open(),
        Kind::Down if !subject.original => Err(stale(
            "an event restored from the queue about putting a tenant down never runs as it",
        )),
        Kind::Down if !current.down => Err(stale("it has been brought back up since")),
        Kind::Down => Ok(current),
        Kind::Dropped => Err(stale(DROPPED)),
    }
}

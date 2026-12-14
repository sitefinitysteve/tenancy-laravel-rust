//! Events the package dispatches as a tenant's database is built, migrated, and dropped, and as a
//! tenant is put down for maintenance and brought back up.
//!
//! Listen for them like any other event, with your tenant model as the type:
//!
//! ```ignore
//! use laravel::event::{Event, listener};
//! use tenancy::events::DatabaseCreated;
//! use tenancy::prelude::*;
//!
//! #[listener]
//! pub async fn seed_new_tenant(event: Event<DatabaseCreated<Tenant>>) -> laravel::Result<()> {
//!     event.tenant.run(async { Category::seed_defaults().await }).await
//! }
//! ```
//!
//! Each event carries the tenant, read from the central database by its primary key, so a
//! listener never acts for a later tenant given the same key. Listeners run in the central
//! context, after the work is done and before the method or command that did it returns. A
//! listener's error is returned by that method or command. Listeners run where the event is
//! dispatched, so they can't be queued: dispatch a job from one instead.
//!
//! With `TENANCY_ISOLATION=rows` tenants have no database of their own, so the database events
//! aren't dispatched.

use std::future::Future;
use std::pin::Pin;

use crate::scope;

/// A tenant's new database is ready: it was created, and its tenant migrations have run.
///
/// Dispatched for a new database: by
/// [`create_database`](crate::TenantOperations::create_database), `tenants:migrate`,
/// `tenants:migrate-fresh`, and `tenants:pending-create`, when the database didn't exist before.
/// Calling `create_database` again for a database that's there already doesn't dispatch it.
/// Seed a new tenant's database from a listener.
///
/// It comes from the call that created the database, once that call has migrated it: if that
/// call fails, a later one that finds the database there doesn't dispatch it. Two calls at once
/// for the same new tenant can each dispatch it, so a listener should do no harm when it runs
/// twice.
#[non_exhaustive]
pub struct DatabaseCreated<T> {
    /// The tenant whose database was created.
    pub tenant: T,
}

/// Tenant migrations ran on a tenant's database.
///
/// Dispatched by [`migrate`](crate::TenantOperations::migrate),
/// [`create_database`](crate::TenantOperations::create_database), and the commands that migrate,
/// when at least one migration ran. For a new database it comes before [`DatabaseCreated`].
#[non_exhaustive]
pub struct DatabaseMigrated<T> {
    /// The tenant whose database was migrated.
    pub tenant: T,
    /// How many migrations ran.
    pub migrations: usize,
}

/// A tenant's database was dropped, with everything in it.
///
/// Dispatched by [`drop_database`](crate::TenantOperations::drop_database), `tenants:drop`,
/// `tenants:migrate-fresh`, and `tenants:pending-clear`. The tenant is read before its database
/// is dropped, so the event carries it even when its row is deleted first.
#[non_exhaustive]
pub struct DatabaseDropped<T> {
    /// The tenant whose database was dropped.
    pub tenant: T,
}

/// A tenant was put down for maintenance by `tenants:down`.
#[non_exhaustive]
pub struct MaintenanceModeEnabled<T> {
    /// The tenant that's now down.
    pub tenant: T,
}

/// A tenant was brought back up by `tenants:up`.
#[non_exhaustive]
pub struct MaintenanceModeDisabled<T> {
    /// The tenant that's now up.
    pub tenant: T,
}

/// What happened to a tenant, for the [`Catalog`](crate::tenant::Catalog) to dispatch as the
/// application's tenant model.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Happened {
    Created,
    Migrated(usize),
    Dropped,
    Down,
    Up,
}

type Boxed<T> = Pin<Box<dyn Future<Output = laravel::Result<T>> + Send>>;

/// Dispatches one event about a tenant already read.
pub(crate) type Announce = Box<dyn FnOnce(Happened) -> Boxed<()> + Send>;

/// Dispatches the event for `happened` about `tenant`, in the central context, so a listener's
/// queries and jobs never run as whichever tenant the caller was running as.
pub(crate) async fn dispatch<T: Send + Sync + 'static>(
    tenant: T,
    happened: Happened,
) -> laravel::Result<()> {
    scope::central(async move {
        match happened {
            Happened::Created => laravel::event::dispatch(DatabaseCreated { tenant }).await,
            Happened::Migrated(migrations) => {
                laravel::event::dispatch(DatabaseMigrated { tenant, migrations }).await
            }
            Happened::Dropped => laravel::event::dispatch(DatabaseDropped { tenant }).await,
            Happened::Down => laravel::event::dispatch(MaintenanceModeEnabled { tenant }).await,
            Happened::Up => laravel::event::dispatch(MaintenanceModeDisabled { tenant }).await,
        }
    })
    .await
}

/// An [`Announce`] for `tenant`.
pub(crate) fn announce<T: Send + Sync + 'static>(tenant: T) -> Announce {
    Box::new(move |happened| Box::pin(dispatch(tenant, happened)))
}

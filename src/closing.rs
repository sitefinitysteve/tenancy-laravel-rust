//! Tenants that close at a set time: their row and database are deleted by `tenants:prune` once
//! the time comes, unless they're reopened first.

use std::pin::Pin;

use laravel::Result;
use laravel::db::{self, Values};
use laravel::model::Column;
use laravel::time::{Span, Timestamp};

use crate::tenancy::Tenancy;
use crate::tenant::{Entry, Tenantable, not_turned_on};
use crate::{framework, scope};

type Boxed<T> = Pin<Box<dyn std::future::Future<Output = Result<T>> + Send>>;

/// Closing tenants, behind functions that don't name the application's model.
#[derive(Clone, Copy)]
pub(crate) struct Closing {
    /// The tenants due to close at the time given, with when each was due.
    pub due: fn(Timestamp) -> Boxed<Due>,
    /// Sets when the tenant with the key closes, and says whether there's such a tenant.
    pub close: fn(String, Timestamp) -> Boxed<bool>,
    /// Stops the tenant with the key from closing, and says whether it was closing.
    pub reopen: fn(String) -> Boxed<bool>,
}

/// Tenants that are due to close, with when each was due.
type Due = Vec<(Entry, Timestamp)>;

/// What the provider keeps for closing tenants of the model `T`: the column.
pub(crate) type ClosesAt<T> = Column<T, Option<Timestamp>>;

impl Closing {
    pub(crate) fn of<T: Tenantable>() -> Self {
        Self {
            due: |now| Box::pin(due::<T>(now)),
            close: |key, at| {
                Box::pin(async move {
                    let Some(mut tenant) = crate::tenant::find_fresh::<T>(key).await? else {
                        return Ok(false);
                    };
                    close_at(&mut tenant, at).await?;

                    Ok(true)
                })
            },
            reopen: |key| {
                Box::pin(async move {
                    let Some(mut tenant) = crate::tenant::find_fresh::<T>(key).await? else {
                        return Ok(false);
                    };

                    reopen(&mut tenant).await
                })
            },
        }
    }
}

/// The column the provider's `closing_tenants` names, for the model `T`.
pub(crate) async fn column<T: Tenantable>() -> Option<ClosesAt<T>> {
    Tenancy::resolve()
        .await
        .catalog
        .closes_at
        .as_ref()
        .and_then(|column| column.downcast_ref::<ClosesAt<T>>())
        .copied()
}

/// The column, or the error for a method used without `closing_tenants`.
async fn turned_on<T: Tenantable>(method: &str) -> Result<ClosesAt<T>> {
    column::<T>()
        .await
        .ok_or_else(|| not_turned_on("closing_tenants(Tenant::closes_at)", method))
}

/// When a tenant told to close in `after` closes: counted from now, to the second.
pub(crate) fn when(after: Span) -> Result<Timestamp> {
    if after.is_negative() {
        return Err(laravel::Error::msg(format!(
            "a tenant can't close in {after}, which is in the past"
        )));
    }
    let at = laravel::now()
        .checked_add(after)
        .map_err(|error| laravel::Error::msg(format!("a tenant can't close in {after}: {error}")))?
        .timestamp();

    // Every database keeps whole seconds, so the tenant holds what its row does.
    Ok(Timestamp::from_second(at.as_second())?)
}

/// Sets when `tenant` closes.
pub(crate) async fn close_at<T: Tenantable>(tenant: &mut T, at: Timestamp) -> Result<()> {
    let column = turned_on::<T>("close_in").await?;
    let tenancy = Tenancy::resolve().await;
    let entry = Entry::of(tenant);
    let central = db::connection(&tenancy.central.0)?;
    // A pending tenant never closes, and nor does the tenant a value loaded while it was pending
    // names, which a sign-up may have been handed since: `tenants:pending-clear` removes those.
    let pending = |tenant: &T| (tenancy.catalog.pending_of)(tenant as &dyn std::any::Any);
    if pending(tenant) {
        return Err(pending_cant_close(&entry));
    }
    let found = scope::central(central.transaction(async |_| {
        // The row first, as a teardown's claim locks it: a tenant claimed for teardown never
        // closes at another time.
        // A database that compares keys without case can find a later tenant whose primary
        // key differs from this value's only in case: that one isn't this value's tenant.
        let Some(row) = framework::locked_row(tenant)
            .await?
            .filter(|row| same_tenant(&Entry::of(row), &entry))
        else {
            return Ok(false);
        };
        if pending(&row) {
            return Err(pending_cant_close(&entry));
        }
        if crate::lifecycle::deprovisioning_of(&tenancy, &entry).await? {
            return Err(laravel::Error::msg(format!(
                "the tenant `{}` is being torn down, so it can't be closed at another time",
                entry.key
            )));
        }
        let changed = db::table(T::META.table)
            .filter(framework::is_row_of(tenant))
            .update(Values::new().set(column.name(), at))
            .await?;
        // MySQL counts a row given the value it had as unchanged, so none changed may still mean
        // the row is there.
        if changed > 0 {
            return Ok(true);
        }
        let left = db::table(T::META.table)
            .filter(framework::is_row_of(tenant))
            .count()
            .await?;

        Ok::<_, laravel::Error>(left > 0)
    }))
    .await?;
    if !found {
        return Err(laravel::Error::msg(
            "the tenant can't be closed: it was deleted, perhaps by `tenants:prune`",
        ));
    }
    framework::set_value(column, tenant, Some(at));

    Ok(())
}

/// Whether the row locked for `value` is its tenant's, by its exact primary key.
fn same_tenant(row: &Entry, value: &Entry) -> bool {
    scope::same_id(&row.id, &value.id, value.ulid)
}

fn pending_cant_close(tenant: &Entry) -> laravel::Error {
    laravel::Error::msg(format!(
        "the tenant `{}` is a pending tenant, which doesn't close: `tenants:pending-clear` \
         removes those",
        tenant.key
    ))
}

/// Stops `tenant` from closing, and says whether it was closing. A tenant that `tenants:prune`
/// has already deleted, or is deleting, wasn't.
pub(crate) async fn reopen<T: Tenantable>(tenant: &mut T) -> Result<bool> {
    let column = turned_on::<T>("reopen").await?;
    // One update that changes the row only while it's closing: it waits for a prune that has the
    // row locked, and then finds no row.
    let tenancy = Tenancy::resolve().await;
    let entry = Entry::of(tenant);
    let central = db::connection(&tenancy.central.0)?;
    let reopened = scope::central(central.transaction(async |_| {
        // The row first, as a teardown's claim locks it: one that came first has closed the
        // tenant for good, and one that comes after finds it reopened.
        let Some(row) = framework::locked_row(tenant)
            .await?
            .filter(|row| same_tenant(&Entry::of(row), &entry))
        else {
            return Ok(0);
        };
        // A value loaded while the tenant was pending names the customer a sign-up was handed
        // since, whose closing date isn't this value's to clear.
        let pending = |tenant: &T| (tenancy.catalog.pending_of)(tenant as &dyn std::any::Any);
        if pending(&row) != pending(tenant) {
            return Err(laravel::Error::msg(format!(
                "the tenant `{}` can't be reopened: it was handed to a sign-up since this value \
                 was loaded: load it again",
                entry.key
            )));
        }
        if crate::lifecycle::deprovisioning_of(&tenancy, &entry).await? {
            return Ok(0);
        }
        db::table(T::META.table)
            .filter(framework::is_row_of(tenant))
            .filter(column.is_not_null())
            .update(Values::new().set(column.name(), None::<Timestamp>))
            .await
    }))
    .await?;
    if reopened == 1 {
        framework::set_value(column, tenant, None);
    }

    Ok(reopened == 1)
}

async fn due<T: Tenantable>(now: Timestamp) -> Result<Vec<(Entry, Timestamp)>> {
    let column = turned_on::<T>("tenants:prune").await?;
    let tenants = scope::central(framework::where_matches::<T>(column.le(now))).await?;

    Ok(tenants
        .iter()
        .filter_map(|tenant| {
            let at = (*framework::value_of(column, tenant))?;

            Some((Entry::of(tenant), at))
        })
        .collect())
}

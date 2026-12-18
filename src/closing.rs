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
    /// Deletes the row of the tenant whose primary key, as text, is the one given, if it's still
    /// due at the time given, and says whether it did.
    pub delete_if_due: fn(String, Timestamp) -> Boxed<bool>,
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
            delete_if_due: |id, now| Box::pin(delete_if_due::<T>(id, now)),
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
async fn column<T: Tenantable>() -> Option<ClosesAt<T>> {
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
    let found = scope::central(async {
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
    })
    .await?;
    if !found {
        return Err(laravel::Error::msg(
            "the tenant can't be closed: it was deleted, perhaps by `tenants:prune`",
        ));
    }
    framework::set_value(column, tenant, Some(at));

    Ok(())
}

/// Stops `tenant` from closing, and says whether it was closing. A tenant that `tenants:prune`
/// has already deleted, or is deleting, wasn't.
pub(crate) async fn reopen<T: Tenantable>(tenant: &mut T) -> Result<bool> {
    let column = turned_on::<T>("reopen").await?;
    // One update that changes the row only while it's closing: it waits for a prune that has the
    // row locked, and then finds no row.
    let reopened = scope::central(async {
        db::table(T::META.table)
            .filter(framework::is_row_of(tenant))
            .filter(column.is_not_null())
            .update(Values::new().set(column.name(), None::<Timestamp>))
            .await
    })
    .await?;
    framework::set_value(column, tenant, None);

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

async fn delete_if_due<T: Tenantable>(id: String, now: Timestamp) -> Result<bool> {
    let column = turned_on::<T>("tenants:prune").await?;
    let Some(key) = crate::sync::parse_key::<T::Key>(&id) else {
        return Ok(false);
    };
    let tenancy = Tenancy::resolve().await;
    let central = db::connection(&tenancy.central.0)?;

    scope::central(async move {
        central
            .transaction(async |_| {
                // The row is locked while it's still due, so a `reopen` waits for the delete,
                // and one that came first leaves nothing due. Locked from the first read, which
                // `tenant.provision()` waits for too: on MySQL, an ordinary first read would fix
                // the snapshot later ordinary reads answer from, before a provisioning recorded
                // meanwhile.
                let Some(tenant) = framework::find_locked::<T>(key).await? else {
                    return Ok(false);
                };
                let still_due = db::table(T::META.table)
                    .filter(framework::is_row_of(&tenant))
                    .filter(column.le(now))
                    .lock_for_update()
                    .count()
                    .await?;
                if still_due == 0 {
                    return Ok(false);
                }
                // Asked again under the lock, which `tenant.provision()` takes too: a provisioning
                // started since `tenants:prune` first asked would otherwise lose its tenant, and a
                // run under way would go on building what's being dropped.
                crate::provisioning::refuse_drop_locked(&tenancy, &Entry::of(&tenant)).await?;
                // As the model's own delete, so its `deleting` hook runs, and `Deleted` is
                // dispatched once the transaction commits.
                framework::delete(tenant).await?;

                Ok(true)
            })
            .await
    })
    .await
}

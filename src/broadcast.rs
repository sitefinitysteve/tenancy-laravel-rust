//! Keeping tenants apart on broadcast channels.

use std::ops::Deref;

use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::routing::CurrentRoute;

use crate::scope;
use crate::tenant::{TenantOperations as _, Tenantable};

/// Returns the channel `name` with the current tenant's key and primary key in front of it, and
/// unchanged in the central context.
///
/// Every tenant shares your Reverb server, so two tenants that broadcast on `orders` would hear
/// each other. Name the tenant in the channel:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # #[derive(laravel::event::Event)]
/// # #[event(broadcast)]
/// # pub struct OrderShipped;
/// use laravel::broadcast::{Broadcast, Channel};
///
/// impl Broadcast for OrderShipped {
///     fn broadcast_on(&self) -> laravel::Result<Vec<Channel>> {
///         Ok(vec![Channel::private(tenancy::broadcast::channel("orders"))?])
///     }
/// }
/// # fn main() {}
/// ```
///
/// Inside the `acme` tenant whose primary key is `7`, the channel is `acme@7.orders`. The primary
/// key keeps someone still subscribed to a deleted tenant's channels from hearing a later tenant
/// given the key `acme`. Your frontend subscribes to the same name, so pass it the name, or the
/// tenant's channel [`prefix`]. Authorize the channel with [`TenantChannel`].
///
/// # Panics
///
/// Panics outside the application, such as in a task spawned with `tokio::spawn`, where there's
/// no telling which tenant the work belongs to, and when the tenant's primary key has anything
/// but ASCII letters, digits, `-`, and `_` in it.
#[must_use]
pub fn channel(name: &str) -> String {
    format!("{}{name}", prefix_in("tenancy::broadcast::channel()"))
}

/// Returns what [`channel`] puts in front of a name: `acme@7.` inside the `acme` tenant whose
/// primary key is `7`, and `""` in the central context. For a frontend that builds several channel
/// names, `` `${prefix}orders` `` is the same name `channel("orders")` gives.
///
/// # Panics
///
/// Panics as [`channel`] does.
#[must_use]
pub fn prefix() -> String {
    prefix_in("tenancy::broadcast::prefix()")
}

/// Every name the channel helpers give, and the one `TenantChannel` checks, starts here, so the
/// published name and the authorized one can't drift apart.
#[track_caller]
fn prefix_in(helper: &str) -> String {
    match scope::tenant_in(helper) {
        Some((tenant, id)) => format!("{}.", segment(&tenant, &id)),
        None => String::new(),
    }
}

/// The first segment of a tenant's channels, which a `{tenant}` pattern captures.
fn segment(key: &str, id: &str) -> String {
    format!("{key}@{id}")
}

/// The tenant whose channel a subscription asks to join, as a channel handler argument.
///
/// Register a tenant's channels with `{tenant}` at the front of the pattern, and take this
/// argument. A subscription is refused unless the channel names the tenant of the request, by its
/// key and primary key, so a user on `acme.example.com` can't join `globex@8.orders`, nor one
/// left over from a deleted tenant that had the key `acme`:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
/// # impl Tenantable for Tenant {}
/// # fn routes(routing: &mut laravel::routing::Routing) {
/// use tenancy::broadcast::TenantChannel;
///
/// routing.channels(|channel| {
///     channel.private("{tenant}.orders", |TenantChannel(tenant): TenantChannel<Tenant>| async move {
///         true   // and check the user, as for any private channel
///     });
/// });
/// # }
/// # fn main() {}
/// ```
///
/// A subscription from a central domain is refused too, since it has no tenant. A pattern
/// without a `{tenant}` capture is a mistake in your channels, and gets a `500`.
#[derive(Debug, Clone)]
pub struct TenantChannel<T>(pub T);

impl<T> Deref for TenantChannel<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Tenantable, S: Send + Sync> FromRequestParts<S> for TenantChannel<T> {
    type Rejection = laravel::Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> laravel::Result<Self> {
        let named = parts
            .extensions
            .get::<CurrentRoute>()
            .and_then(|route| route.param("tenant"))
            .map(str::to_owned)
            .ok_or_else(|| {
                laravel::Error::msg(
                    "a channel handler that takes `TenantChannel` needs `{tenant}` in its pattern",
                )
            })?;
        let tenant = T::current().await?.ok_or_else(|| laravel::abort(403))?;
        let id = crate::framework::key_text(&tenant);
        // A primary key the channel helpers refuse names no channel of the tenant's.
        if !scope::nameable(&id) || segment(&tenant.tenant_key(), &scope::name_id(&id)) != named {
            return Err(laravel::abort(403));
        }

        Ok(Self(tenant))
    }
}

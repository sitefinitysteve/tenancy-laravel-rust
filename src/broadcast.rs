//! Keeping tenants apart on broadcast channels.

use std::ops::Deref;

use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::routing::CurrentRoute;

use crate::scope;
use crate::tenant::{TenantOperations as _, Tenantable};

/// Returns the channel `name` with the current tenant's key in front of it, and unchanged in the
/// central context.
///
/// Every tenant shares your Reverb server, so two tenants that broadcast on `orders` would hear
/// each other. Name the tenant in the channel:
///
/// ```ignore
/// use laravel::broadcast::{Broadcast, Channel};
///
/// impl Broadcast for OrderShipped {
///     fn broadcast_on(&self) -> laravel::Result<Vec<Channel>> {
///         Ok(vec![Channel::private(tenancy::broadcast::channel("orders"))?])
///     }
/// }
/// ```
///
/// Inside the `acme` tenant, the channel is `acme.orders`, which is the name Tenancy for Laravel
/// gives a tenant's channel. Authorize it with [`TenantChannel`].
///
/// # Panics
///
/// Panics outside the application, such as in a task spawned with `tokio::spawn`, where there's
/// no telling which tenant the work belongs to.
#[must_use]
pub fn channel(name: &str) -> String {
    match scope::key_in("tenancy::broadcast::channel()") {
        Some(tenant) => format!("{tenant}.{name}"),
        None => name.to_owned(),
    }
}

/// The tenant whose channel a subscription asks to join, as a channel handler argument.
///
/// Register a tenant's channels with `{tenant}` at the front of the pattern, and take this
/// argument. A subscription is refused unless the channel names the tenant of the request, so a
/// user on `acme.example.com` can't join `globex.orders`:
///
/// ```ignore
/// use tenancy::broadcast::TenantChannel;
///
/// routing.channels(|channel| {
///     channel.private("{tenant}.orders", |TenantChannel(tenant): TenantChannel<Tenant>| async move {
///         true   // and check the user, as for any private channel
///     });
/// });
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
        if tenant.tenant_key() != named {
            return Err(laravel::abort(403));
        }

        Ok(Self(tenant))
    }
}

# Broadcasting

All tenants share your Reverb server, and channels are identified solely by name. If two tenants both broadcast on `orders`, they would receive each other's events. Prefix tenant channels with the tenant key to keep them separate.

## Naming a tenant's channel

Use `tenancy::broadcast::channel` to prepend the active tenant's key to a channel name:

```rust
use laravel::broadcast::{Broadcast, Channel};

impl Broadcast for OrderShipped {
    fn broadcast_on(&self) -> laravel::Result<Vec<Channel>> {
        Ok(vec![Channel::private(tenancy::broadcast::channel("orders"))?])
    }
}
```

Inside the `acme` tenant, this produces `acme.orders`. In the central context, it returns `orders` unchanged. This matches the naming convention used by Tenancy for Laravel, so existing frontends work with the same pattern.

The channel name is resolved when the event is dispatched (in the tenant's context) and carried through the queued broadcast job. Static channel names declared in `#[event(broadcast(private = "orders"))]` cannot include the tenant key, so use `impl Broadcast` for tenant events.

Any channel created without `tenancy::broadcast::channel` is shared across all tenants and the central application. Only omit the helper for intentionally global channels such as a public status page.

Start central channel names with an uppercase letter (such as `App.orders.{order}`). Because tenant keys are always lowercase, a tenant channel can never collide with a central channel. Without that convention, a tenant with the key `orders` would broadcast on `orders.42` and collide with a central `orders.{id}` channel.

## Authorizing a tenant's channel

A user on `acme.example.com` can attempt to subscribe to `globex.orders` by guessing its name. Prefix tenant channel routes with `{tenant}` and extract `TenantChannel<Tenant>` in the authorization handler:

```rust
use tenancy::broadcast::TenantChannel;

.with_routing(|routing, _| {
    routing.channels(|channel| {
        channel.private("{tenant}.orders", |TenantChannel(tenant): TenantChannel<Tenant>| async move {
            true   // also check that the user is authorized, as with any private channel
        });
    });
})
```

`TenantChannel` rejects the subscription with `403` unless the `{tenant}` segment in the channel name matches the tenant of the incoming request. Because channel authorization requests hit the tenant's domain, a user on `acme.example.com` can only join `acme.*` channels. Requests from a central domain have no tenant and are always rejected.

This applies to `routing.channels`, which registers its endpoint in the `web` group. If you mount `Channels` on your `api` group instead, the tenant can come from a [header](/guide/identification#a-header-that-names-the-tenant) or [`Origin`](/guide/identification#the-page-that-made-the-request), so make sure your handler verifies that the authenticated user belongs to that tenant.

Using `TenantChannel` on a channel pattern that does not contain `{tenant}` returns `500`, since that is a misconfigured channel definition rather than a client error.

## Listening in the browser

Laravel Echo needs the exact same prefixed channel name. Pass the resolved name to your frontend (for example, via an Inertia shared prop) so channel naming lives in one place:

```rust
let channel = tenancy::broadcast::channel("orders");   // acme.orders
```

```js
window.Echo.private(props.ordersChannel).listen('OrderShipped', (event) => {
    console.log(event)
})
```

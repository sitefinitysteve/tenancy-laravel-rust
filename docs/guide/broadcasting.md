# Broadcasting

Every tenant shares your Reverb server, and a channel is known only by its name. Two tenants that broadcast on `orders` would hear each other's orders. Give each tenant channels of its own by putting the tenant's key in the name.

## Naming a tenant's channel

`tenancy::broadcast::channel` puts the current tenant's key in front of a channel name:

```rust
use laravel::broadcast::{Broadcast, Channel};

impl Broadcast for OrderShipped {
    fn broadcast_on(&self) -> laravel::Result<Vec<Channel>> {
        Ok(vec![Channel::private(tenancy::broadcast::channel("orders"))?])
    }
}
```

Inside the `acme` tenant, the channel is `acme.orders`. In the central context, it's `orders`, unchanged. That's the name Tenancy for Laravel gives a tenant's channel, so a frontend written for it listens in the same place.

The name is worked out when the event is dispatched, as the tenant that dispatched it, and the queued delivery job keeps it. A channel name you write out in `#[event(broadcast(private = "orders"))]` names no tenant, so use `impl Broadcast` for a tenant's events.

A channel you leave without the helper is shared by every tenant and the central application. That's what you want for something like a status page that everyone sees, and nothing else.

Start your central application's channel names with a capital letter, such as `App.orders.{order}`. A tenant's key has no capitals, so no tenant's channel can ever have the same name as a central one. Without it, a tenant whose key is `orders` would broadcast `orders.42` on a channel the central application uses too.

## Authorizing a tenant's channel

A user on `acme.example.com` can ask to join `globex.orders` by name. Register a tenant's channels with `{tenant}` at the front of the pattern, and take a `TenantChannel` argument:

```rust
use tenancy::broadcast::TenantChannel;

.with_routing(|routing, _| {
    routing.channels(|channel| {
        channel.private("{tenant}.orders", |TenantChannel(tenant): TenantChannel<Tenant>| async move {
            true   // and check the user, as for any private channel
        });
    });
})
```

`TenantChannel` refuses the subscription with a `403` unless the channel names the tenant of the request. The authorization request goes to the tenant's own domain, so it runs as that tenant, and a user there can join that tenant's channels and no other tenant's. A request from a central domain has no tenant, so it can't join any tenant's channel.

This holds for `routing.channels`, which puts the endpoint in your `web` group. If you route `Channels` into your `api` group yourself, the tenant there can be named by a [header](/guide/identification#a-header-that-names-the-tenant) or an [origin](/guide/identification#the-page-that-made-the-request), so check that the user belongs to it.

A handler with `TenantChannel` whose pattern has no `{tenant}` gets a `500`, since that's a mistake in your channels, not in the request.

## Listening in the browser

Echo needs the same name. Send the finished name to your frontend, such as in an Inertia shared prop, so the rule for naming a channel lives in one place:

```rust
let channel = tenancy::broadcast::channel("orders");   // acme.orders
```

```js
window.Echo.private(props.ordersChannel).listen('OrderShipped', (event) => {
    console.log(event)
})
```

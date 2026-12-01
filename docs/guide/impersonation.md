# Impersonating a tenant's user

Support work often means seeing what a customer sees. From an admin screen on your central domain, you can sign in to a tenant as one of its users.

Your central application can't sign anyone in at a tenant's domain directly, because the session there is the tenant's own. Instead it makes a token that names the user, and sends you to the tenant's domain with it. A route there redeems the token and signs you in.

## The tokens table

Tokens are kept in your central database. Add a migration to `database/migrations` that holds only the `tables!` macro:

```rust
// database/migrations/2026_12_01_000002_create_tenant_impersonation_tokens_table.rs
tenancy::impersonation::tables!();
```

## Making a token

In your central application, make a token for the tenant and the user, and redirect to the tenant with it:

```rust
use laravel::prelude::*;
use tenancy::Tenantable;

pub async fn impersonate(/* the tenant and the user's ID, from your admin screen */) -> laravel::Result<Redirect> {
    let token = tenancy::impersonation::token(&tenant, user_id, "/dashboard").await?;

    Ok(Redirect::to(tenant.url(&format!("/impersonate/{token}"))))
}
```

The last argument is where the tenant sends you once you're signed in.

::: danger Protect this route
Anyone who can make a token can sign in as any user of any tenant. Put the route behind your central application's own authentication and authorization.
:::

## Redeeming it

Add a route to your tenant routes that redeems the token and signs in:

```rust
use laravel::auth::Auth;
use laravel::prelude::*;
use laravel::routing::Params;

route.get("/impersonate/{token}", async |Params(token): Params<String>, auth: Auth<User>| -> laravel::Result<Redirect> {
    let impersonation = tenancy::impersonation::redeem(&token).await?;
    let id: i64 = impersonation.user_id.parse().map_err(|_| laravel::abort(403))?;
    let user = User::find_or_fail(id).await?;
    auth.login(&user).await?;

    Ok(Redirect::to(impersonation.redirect_url))
});
```

A token works once, only at the tenant it was made for, and only for a minute. Anything else gets a `403`. A token tried at the wrong tenant is spent by the attempt.

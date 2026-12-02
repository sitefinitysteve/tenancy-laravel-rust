# User impersonation

Support teams often need to see exactly what a customer sees. User impersonation lets you sign in to a tenant as one of its users starting from an admin screen on your central domain.

Because each tenant has its own isolated session, your central app cannot log you into a tenant directly. Instead, your central app generates a short-lived, single-use token for that tenant and user, then redirects your browser to a route on the tenant's domain that redeems the token and starts the session.

## The tokens table

Impersonation tokens live in your central database. Add a migration in `database/migrations` containing the `tables!` macro:

```rust
// database/migrations/2026_12_01_000002_create_tenant_impersonation_tokens_table.rs
tenancy::impersonation::tables!();
```

## Making a token

From your central application, generate a token for the target tenant and user ID, then redirect to the tenant's impersonation route:

```rust
use laravel::prelude::*;
use tenancy::Tenantable;

pub async fn impersonate(/* tenant and user_id from your admin screen */) -> laravel::Result<Redirect> {
    let token = tenancy::impersonation::token(&tenant, user_id, "/dashboard").await?;

    Ok(Redirect::to(tenant.url(&format!("/impersonate/{token}"))))
}
```

The third argument is the path to redirect to on the tenant's domain after signing in.

::: danger Protect this route
Anyone who can generate an impersonation token can sign in as any user of any tenant. Always protect this route with your central app's admin authentication and authorization.
:::

## Redeeming it

Add a route on your tenant side to redeem the token and log the user in:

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

Tokens are single-use, expire after 1 minute, and only work on the tenant they were issued for. Any expired, invalid, reused, or mismatched token returns `403`, and attempting to redeem a token on the wrong tenant consumes it immediately.

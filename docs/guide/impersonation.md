# User impersonation

Support teams often need to see exactly what a customer sees. User impersonation lets you sign in to a tenant as one of its users starting from an admin screen on your central domain.

Because each tenant has its own isolated session, your central app cannot log you into a tenant directly. Instead, your central app generates a short-lived, single-use token for that tenant and user, then redirects your browser to a route on the tenant's domain that redeems the token and starts the session.

## The tokens table

Impersonation tokens live in your central database. Add a migration in `database/migrations` containing the `table!` macro:

```rust
// database/migrations/2026_12_01_000002_create_tenant_impersonation_tokens_table.rs
tenancy::impersonation::table!();
```

## Making a token

From your central application, generate a token for the target tenant and user ID, then redirect to the tenant's impersonation route:

```rust
use laravel::prelude::*;
use tenancy::prelude::*;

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
    let user = User::find_or_fail(impersonation.user_id::<i64>()?).await?;
    auth.login(&user).await?;

    Ok(impersonation.redirect())
});
```

`impersonation.user_id::<K>()?` parses the stored user ID and returns `403` if it cannot be parsed as `K`. Use `impersonation.redirect()` to build the `Redirect`, or `impersonation.redirect_url()` if you need the path string directly.

## Who's impersonating

To keep track of who's acting as the user, for an audit log or to hide what only the user themselves should see, name your admin as you make the token:

```rust
let token = tenancy::impersonation::token(&tenant, user_id, "/dashboard")
    .impersonator(admin.id)
    .await?;
```

Redeeming it gives the key back. Keep it in the session as you sign the user in:

```rust
let impersonation = tenancy::impersonation::redeem(&token).await?;
let user = User::find_or_fail(impersonation.user_id::<i64>()?).await?;
let admin = impersonation.impersonator_id::<i64>()?;
auth.login(&user).await?;
// Signing in keeps what the session held, so a token that names nobody clears an earlier one's.
match admin {
    Some(admin) => session.put("impersonator_id", admin),
    None => session.forget("impersonator_id"),
}
```

`impersonator_id::<K>()` returns `None` for a token that named nobody, and `403` if the key can't be parsed as `K`. Read both keys before you sign in, so a bad key fails before anyone is signed in.

A tokens table made with `table!` before 0.16 has no `impersonator_id` column. Add it with a new migration:

```rust
// database/migrations/2026_12_14_000000_add_impersonator_id_to_tenant_impersonation_tokens.rs
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // A database migrated from scratch got the column from `table!` already.
    if tx.schema().has_column("tenant_impersonation_tokens", "impersonator_id").await? {
        return Ok(());
    }

    tx.schema()
        .alter("tenant_impersonation_tokens", |table| {
            table.string("impersonator_id").length(191).nullable();
        })
        .await
}
```

Until you do, tokens that name nobody keep working, and naming an impersonator returns an error that says the column is missing.

## Expiry and reuse

Tokens are single-use, expire after `TENANCY_IMPERSONATION_LIFETIME` seconds (default `60`), and follow Laravel's clock (`laravel::now()`), so `app.travel(..)` expires them in tests. Each token records the tenant's primary key (`tenant_id`) as well as its key, so a token made for a deleted tenant is refused at a newer tenant given the same key. Any expired, invalid, reused, or mismatched token returns `403`, and attempting to redeem a token on the wrong tenant consumes it immediately.

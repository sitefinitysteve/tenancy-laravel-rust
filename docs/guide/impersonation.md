# User impersonation

Support teams often need to see exactly what a customer sees. User impersonation lets you sign in to a tenant as one of its users starting from an admin screen on your central domain.

Because each tenant has its own isolated session, your central app cannot log you into a tenant directly. Instead, your central app generates a short-lived, single-use token for that tenant and user, then redirects your browser to a route on the tenant's domain that redeems the token and starts the session.

## The tokens table

Impersonation tokens live in your central database. Add a migration in `database/migrations` containing the `table!` macro:

```rust
// database/migrations/2026_12_01_000002_create_tenant_impersonation_tokens_table.rs
tenancy::impersonation::table!();
```

## Signing in

Add one route on the tenant side, with the package's `sign_in` handler and your user model:

```rust
// routes that run as a tenant
route.get("/impersonate/{token}", tenancy::impersonation::sign_in::<User>);
```

Then, from your central application, send the admin to it:

```rust
use laravel::prelude::*;

pub async fn impersonate(/* tenant and user from your admin screen */) -> laravel::Result<Redirect> {
    let url = tenancy::impersonation::url::<User>(&tenant, user.id, "/dashboard")
        .impersonator(admin.id)
        .await?;

    Ok(Redirect::to(url))
}
```

`url` makes a token and returns the link on the tenant's domain. The third argument is where the admin lands once signed in: a path on the tenant's domain. `sign_in` redeems the token, signs the admin in as the user, and redirects. Its response is never cached and sends no referrer, so the token isn't left anywhere. A token that's refused, or names a user the tenant doesn't have, gets a `403`.

Once the admin is signed in, before the redirect, `sign_in` dispatches `tenancy::events::ImpersonationSignedIn`, so you can keep an audit log:

```rust
use laravel::event::{Event, listener};
use tenancy::events::ImpersonationSignedIn;

#[listener(queued)]
pub async fn audit_impersonation(event: Event<ImpersonationSignedIn>) -> laravel::Result<()> {
    tenancy::central(async {
        AuditEntry::record(event.tenant_id(), event.user_id(), event.impersonator_id()).await
    })
    .await
}
```

It names the tenant by `tenant_key()` and `tenant_id()`, the user by `user_id()`, their primary key as your user model writes it, and whoever the token named with `impersonator` by `impersonator_id()`, all as text. It holds nothing else: no token, no redirect, nothing from the session. It's dispatched only when someone is signed in. Making a token, a refused token and a missing user dispatch nothing. A listener's error is reported, and the admin is still signed in. It's a record, so it has no `run`. Redeeming a token yourself with [`redeem`](#signing-in-yourself) dispatches nothing. When the visit is over, [`finish`](#ending-a-visit) dispatches an event of its own.

::: danger Protect this route
Anyone who can generate an impersonation token can sign in as any user of any tenant. Always protect this route with your central app's admin authentication and authorization.
:::

## Signing in yourself

To do more as the admin signs in, make the token with `token` and redeem it in your own route:

```rust
// central
let token = tenancy::impersonation::token(&tenant, user_id, "/dashboard").await?;

Ok(Redirect::to(tenant.url(&format!("/impersonate/{token}"))))
```

```rust
// tenant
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

`sign_in` keeps the key in the session, with the user it signed in, and `impersonator` reads it back on any later request:

```rust
// `session: Session` and `auth: Auth<User>` from the handler's arguments
if let Some(admin) = tenancy::impersonation::impersonator::<i64, _>(&session, &auth).await? {
    // Show a banner, and log what they do.
}
```

It answers `None` once the session is signed in as anyone else, however that happened, and a sign-in whose token named nobody clears it. A key that can't be parsed as the type you ask for is an error, not `None`, so a banner never goes missing because of a wrong type. To stop impersonating, [end the visit](#ending-a-visit). In your own route, redeeming the token gives the key back. Keep it in the session as you sign the user in:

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

The table keeps only a SHA-256 hash of each token, so reading it signs nobody in. A token only sends its bearer to a path on the tenant's domain: making one with a full URL, or a path such as `//elsewhere.com`, is an error.

Tokens are single-use, expire after `TENANCY_IMPERSONATION_LIFETIME` seconds (default `60`), and follow Laravel's clock (`laravel::now()`), so `app.travel(..)` expires them in tests. Each token records the tenant's primary key (`tenant_id`) as well as its key, so a token made for a deleted tenant is refused at a newer tenant given the same key. Any expired, invalid, reused, or mismatched token returns `403`, and attempting to redeem a token on the wrong tenant consumes it immediately.

## Logging out

After `auth.logout().await?` or `auth.logout_current_device().await?`, call `tenancy::http::reset_session()?` before flashing a redirect status. Never copy the old login or impersonator into the new session.

## Checking eligibility before login

Use the guard and session from the same scoped web request. Check eligibility on the user loaded from the redeemed tenant.

```rust
let visit = tenancy::impersonation::redeem(&token).await?;
visit.fresh_session().complete(auth, session, |user| user.active).await
```

A refusal spends the token and leaves the old login alone. Omit `fresh_session()` to keep existing session data as the stock route does. Successful completion uses the same marker, event, redirect and headers. A fresh session clears old confirmation data before login, so a login error after that point leaves the previous session cleared.

## Ending a visit

Add a route on the tenant side that calls `finish`:

```rust
use laravel::auth::Auth;
use laravel::prelude::*;

route.post("/impersonation/finish", async |session: Session, auth: Auth<User>| -> laravel::Result<Redirect> {
    tenancy::impersonation::finish::<i64, _>(&session, &auth).await?;

    Ok(Redirect::to("/"))
});
```

It signs the user out on this device, starts a new session, and returns the impersonator's key. When nobody is impersonating the signed-in user, it returns `None` and leaves the login alone. It works for visits that `sign_in` or `complete` started with a token that named an impersonator. A key you kept in the session yourself isn't one it knows.

Once the visit has ended, `finish` dispatches `tenancy::events::ImpersonationEnded`, to go with `ImpersonationSignedIn` in your audit log:

```rust
use laravel::event::{Event, listener};
use tenancy::events::ImpersonationEnded;

#[listener(queued)]
pub async fn audit_impersonation_end(event: Event<ImpersonationEnded>) -> laravel::Result<()> {
    tenancy::central(async {
        AuditEntry::record_end(event.tenant_id(), event.user_id(), event.impersonator_id()).await
    })
    .await
}
```

It has `tenant_key()`, `tenant_id()`, `user_id()` and `impersonator_id()`, all as text, and nothing from the token or the session. `user_id()` is the user's `auth_id()`, which is their primary key unless your user model says otherwise. A listener's error is reported, and the visit has still ended.

Nothing is dispatched when `finish` returns `None` or an error, so finishing twice announces the end once. Two requests sent at the same moment can both find the visit still going, and announce it twice.

The event only records a call to `finish`. An ordinary logout, a closed browser and an expired session dispatch nothing, so don't read a missing event as a visit that's still going.

If you have a provider result and still need to choose a local user, use a [browser handoff](/guide/identification#returning-a-result-from-a-central-callback). It never signs anyone in.

//! Signing in to a tenant as one of its users, from your central application.
//!
//! An admin screen on your central domain can't sign anyone in at a tenant's domain: the session
//! there is the tenant's own. Instead it makes a token that names the tenant's user, and sends
//! the admin to the tenant's domain with it. A route there redeems the token and signs them in.
//!
//! ```ignore
//! // Central: make the token, and send the admin to the tenant.
//! let token = tenancy::impersonation::token(&tenant, user_id, "/dashboard").await?;
//!
//! Ok(Redirect::to(tenant.url(&format!("/impersonate/{token}"))))
//! ```
//!
//! ```ignore
//! // Tenant: redeem it, and sign in.
//! route.get("/impersonate/{token}", async |Params(token): Params<String>, auth: Auth<User>| {
//!     let impersonation = tenancy::impersonation::redeem(&token).await?;
//!     let id: i64 = impersonation.user_id.parse().map_err(|_| laravel::abort(403))?;
//!     let user = User::find_or_fail(id).await?;
//!     auth.login(&user).await?;
//!
//!     Ok(Redirect::to(impersonation.redirect_url))
//! });
//! ```
//!
//! A token works once, for the tenant it was made for, and for a minute. Keep them in a table in
//! your central database, with a migration that holds only [`tables!`]:
//!
//! ```ignore
//! // database/migrations/2026_12_01_000002_create_tenant_impersonation_tokens_table.rs
//! tenancy::impersonation::tables!();
//! ```

use std::time::{SystemTime, UNIX_EPOCH};

use laravel::Result;
use laravel::db::{self, AnyTransaction, col, values};

use crate::scope;
use crate::tenant::Tenantable;

const TABLE: &str = "tenant_impersonation_tokens";

/// How long a token can be redeemed for, in seconds.
const LIFETIME: i64 = 60;

/// Defines the migration that creates the table of impersonation tokens.
#[doc(hidden)]
#[macro_export]
macro_rules! __impersonation_tables {
    () => {
        pub async fn migrate(tx: &mut ::laravel::db::AnyTransaction<'_>) -> ::laravel::Result<()> {
            $crate::impersonation::__create_tables(tx).await
        }
    };
}

#[doc(inline)]
pub use crate::__impersonation_tables as tables;

#[doc(hidden)]
pub async fn __create_tables(tx: &mut AnyTransaction<'_>) -> Result<()> {
    tx.query(
        "CREATE TABLE tenant_impersonation_tokens (\
         token varchar(64) NOT NULL PRIMARY KEY, \
         tenant varchar(48) NOT NULL, \
         user_id varchar(191) NOT NULL, \
         redirect_url varchar(2048) NOT NULL, \
         expires_at bigint NOT NULL)",
    )
    .statement()
    .await
    .map(drop)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// A redeemed token: who to sign in as, and where to send them afterwards.
#[derive(Debug, Clone, db::FromRow)]
pub struct Impersonation {
    /// The key of the tenant's user to sign in as, as text.
    pub user_id: String,
    /// The path or URL to redirect to once signed in.
    pub redirect_url: String,
}

#[derive(db::FromRow)]
struct Token {
    tenant: String,
    user_id: String,
    redirect_url: String,
    expires_at: i64,
}

/// Makes a token that signs its bearer in to `tenant` as the user `user_id`, once, within a
/// minute, and returns it.
///
/// Only make one for someone you've already authorized to act as that user.
///
/// # Errors
///
/// Returns an error when the token can't be stored.
pub async fn token(
    tenant: &impl Tenantable,
    user_id: impl ToString,
    redirect_url: &str,
) -> Result<String> {
    let token = laravel::str::random(64);
    let (key, user_id) = (tenant.tenant_key(), user_id.to_string());

    scope::central(async {
        // Tokens nobody redeemed don't pile up.
        db::table(TABLE)
            .filter(col("expires_at").lt(now()))
            .delete()
            .await?;
        db::table(TABLE)
            .insert(values! {
                token: token.as_str(),
                tenant: key,
                user_id: user_id,
                redirect_url: redirect_url,
                expires_at: now() + LIFETIME,
            })
            .await
    })
    .await?;

    Ok(token)
}

/// Redeems `token` in the current tenant, and returns who to sign in as.
///
/// # Errors
///
/// Returns a `403` when the token doesn't exist, has been redeemed already, has expired, or was
/// made for another tenant.
pub async fn redeem(token: &str) -> Result<Impersonation> {
    let refused = || laravel::abort(403);
    let tenant = scope::key().ok_or_else(refused)?;

    let found = scope::central(async {
        let found: Vec<Token> = db::table(TABLE)
            .filter(col("token").eq(token))
            .get()
            .await?;
        // Deleting it is what redeems it: of two requests with one token, one deletes the row.
        let redeemed = db::table(TABLE)
            .filter(col("token").eq(token))
            .delete()
            .await?;

        Ok::<_, laravel::Error>(found.into_iter().next().filter(|_| redeemed == 1))
    })
    .await?
    .ok_or_else(refused)?;

    if found.tenant != tenant || found.expires_at < now() {
        return Err(refused());
    }

    Ok(Impersonation {
        user_id: found.user_id,
        redirect_url: found.redirect_url,
    })
}

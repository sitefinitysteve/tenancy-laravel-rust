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
//!     let user = User::find_or_fail(impersonation.user_id::<i64>()?).await?;
//!     auth.login(&user).await?;
//!
//!     Ok(impersonation.redirect())
//! });
//! ```
//!
//! A token works once, for the tenant it was made for, and for a minute (set
//! `TENANCY_IMPERSONATION_LIFETIME` to change that). Keep them in a table in your central
//! database, with a migration that holds only [`table!`]:
//!
//! ```ignore
//! // database/migrations/2026_12_01_000002_create_tenant_impersonation_tokens_table.rs
//! tenancy::impersonation::table!();
//! ```

use std::str::FromStr;
use std::time::Duration;

use laravel::Result;
use laravel::db::{self, AnyTransaction, col, values};
use laravel::http::Redirect;

use crate::scope;
use crate::tenancy::Tenancy;
use crate::tenant::{Entry, Tenantable};

const TABLE: &str = "tenant_impersonation_tokens";

/// Defines the migration that creates the table of impersonation tokens.
#[doc(hidden)]
#[macro_export]
macro_rules! __impersonation_table {
    () => {
        pub async fn migrate(tx: &mut ::laravel::db::AnyTransaction<'_>) -> ::laravel::Result<()> {
            $crate::impersonation::__create_tables(tx).await
        }
    };
}

#[doc(inline)]
pub use crate::__impersonation_table as table;

#[doc(hidden)]
pub async fn __create_tables(tx: &mut AnyTransaction<'_>) -> Result<()> {
    tx.query(
        "CREATE TABLE tenant_impersonation_tokens (\
         token varchar(64) NOT NULL PRIMARY KEY, \
         tenant varchar(48) NOT NULL, \
         tenant_id varchar(191) NOT NULL, \
         user_id varchar(191) NOT NULL, \
         redirect_url varchar(2048) NOT NULL, \
         expires_at bigint NOT NULL)",
    )
    .statement()
    .await
    .map(drop)
}

/// Laravel's clock, in seconds, so a test that travels in time expires tokens too.
fn now() -> i64 {
    laravel::now().timestamp().as_second()
}

/// A redeemed token: who to sign in as, and where to send them afterwards.
#[derive(Debug, Clone)]
pub struct Impersonation {
    user_id: String,
    redirect_url: String,
}

impl Impersonation {
    /// The key of the tenant's user to sign in as, parsed as `K`:
    ///
    /// ```ignore
    /// let user = User::find_or_fail(impersonation.user_id::<i64>()?).await?;
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a `403` when the key isn't a `K`.
    pub fn user_id<K: FromStr>(&self) -> Result<K> {
        self.user_id.parse().map_err(|_| laravel::abort(403))
    }

    /// The path or URL to send them to once they're signed in.
    #[must_use]
    pub fn redirect_url(&self) -> &str {
        &self.redirect_url
    }

    /// Redirects to the path or URL the token was made with.
    pub fn redirect(self) -> Redirect {
        Redirect::to(self.redirect_url)
    }
}

#[derive(db::FromRow)]
struct Token {
    tenant: String,
    tenant_id: String,
    user_id: String,
    redirect_url: String,
    expires_at: i64,
}

/// Makes a token that signs its bearer in to `tenant` as the user `user_id`, once, and returns
/// it. It expires after `TENANCY_IMPERSONATION_LIFETIME` (a minute unless you change it).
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
    let (tenant, user_id) = (Entry::of(tenant), user_id.to_string());
    let lifetime = Duration::from(Tenancy::resolve().await.config.impersonation_lifetime);
    let lifetime = i64::try_from(lifetime.as_secs()).unwrap_or(i64::MAX);

    scope::central(async {
        // Tokens nobody redeemed don't pile up.
        db::table(TABLE)
            .filter(col("expires_at").lt(now()))
            .delete()
            .await?;
        db::table(TABLE)
            .insert(values! {
                token: token.as_str(),
                tenant: tenant.key,
                tenant_id: tenant.id,
                user_id: user_id,
                redirect_url: redirect_url,
                expires_at: now().saturating_add(lifetime),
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
/// made for another tenant, including an earlier tenant that had the current one's key.
pub async fn redeem(token: &str) -> Result<Impersonation> {
    let refused = || laravel::abort(403);
    let tenant = scope::current().ok_or_else(refused)?;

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

    // A token made for a deleted tenant names its primary key, which the tenant that took its
    // key doesn't have.
    let theirs = found.tenant == tenant.key && found.tenant_id == tenant.id;

    if !theirs || found.tenant_id.is_empty() || found.expires_at < now() {
        return Err(refused());
    }

    Ok(Impersonation {
        user_id: found.user_id,
        redirect_url: found.redirect_url,
    })
}

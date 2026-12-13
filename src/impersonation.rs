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
//!
//! To know who's impersonating once they're signed in, for an audit log, or to keep them from
//! what only the user themselves should see, name them as you make the token, and keep
//! [`Impersonation::impersonator_id`] in the session when it's redeemed:
//!
//! ```ignore
//! let token = tenancy::impersonation::token(&tenant, user_id, "/dashboard")
//!     .impersonator(admin.id)
//!     .await?;
//! ```

use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::str::FromStr;
use std::time::Duration;

use laravel::Result;
use laravel::db::{self, Transaction, col, values};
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
        pub async fn migrate(tx: &mut ::laravel::db::Transaction<'_>) -> ::laravel::Result<()> {
            $crate::impersonation::__create_tables(tx).await
        }
    };
}

#[doc(inline)]
pub use crate::__impersonation_table as table;

#[doc(hidden)]
pub async fn __create_tables(tx: &mut Transaction<'_>) -> Result<()> {
    tx.query(
        "CREATE TABLE tenant_impersonation_tokens (\
         token varchar(64) NOT NULL PRIMARY KEY, \
         tenant varchar(48) NOT NULL, \
         tenant_id varchar(191) NOT NULL, \
         user_id varchar(191) NOT NULL, \
         redirect_url varchar(2048) NOT NULL, \
         expires_at bigint NOT NULL, \
         impersonator_id varchar(191) NULL)",
    )
    .statement()
    .await
    .map(drop)
}

/// Laravel's clock, in seconds, so a test that travels in time expires tokens too.
fn now() -> i64 {
    laravel::now().timestamp().as_second()
}

/// A redeemed token: who to sign in as, who's doing it, and where to send them afterwards.
#[derive(Debug, Clone)]
pub struct Impersonation {
    user_id: String,
    redirect_url: String,
    impersonator_id: Option<String>,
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

    /// The key of whoever the token named with [`PendingToken::impersonator`], parsed as `K`, or
    /// `None` when it named nobody. Keep it in the session as you sign in, to know for the rest of
    /// the session that someone else is acting as the user:
    ///
    /// ```ignore
    /// if let Some(admin) = impersonation.impersonator_id::<i64>()? {
    ///     session.put("impersonator_id", admin);
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a `403` when the key isn't a `K`.
    pub fn impersonator_id<K: FromStr>(&self) -> Result<Option<K>> {
        self.impersonator_id
            .as_deref()
            .map(|impersonator| impersonator.parse().map_err(|_| laravel::abort(403)))
            .transpose()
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

struct Token {
    tenant: String,
    tenant_id: String,
    user_id: String,
    redirect_url: String,
    expires_at: i64,
    impersonator_id: Option<String>,
}

impl Token {
    /// The token in `row`. A table made before 0.16 has no `impersonator_id` column, and no
    /// impersonator to give.
    fn from(row: &db::Row) -> Result<Self> {
        Ok(Self {
            tenant: row.try_get("tenant")?,
            tenant_id: row.try_get("tenant_id")?,
            user_id: row.try_get("user_id")?,
            redirect_url: row.try_get("redirect_url")?,
            expires_at: row.try_get("expires_at")?,
            impersonator_id: row
                .column_names()
                .contains(&"impersonator_id")
                .then(|| row.try_get::<Option<String>>("impersonator_id"))
                .transpose()?
                .flatten(),
        })
    }
}

/// Makes a token that signs its bearer in to `tenant` as the user `user_id`, once, and returns
/// it when awaited. It expires after `TENANCY_IMPERSONATION_LIFETIME` (a minute unless you change
/// it).
///
/// ```ignore
/// let token = tenancy::impersonation::token(&tenant, user_id, "/dashboard").await?;
/// ```
///
/// Only make one for someone you've already authorized to act as that user. To say who that is,
/// add [`impersonator`](PendingToken::impersonator) before you await it.
///
/// # Errors
///
/// The awaited token is an error when it can't be stored.
pub fn token(tenant: &impl Tenantable, user_id: impl ToString, redirect_url: &str) -> PendingToken {
    PendingToken {
        tenant: Entry::of(tenant),
        user_id: user_id.to_string(),
        redirect_url: redirect_url.to_owned(),
        impersonator_id: None,
    }
}

/// An impersonation token that's made when you await it. [`token`] returns one.
#[must_use = "the token is made only when it's awaited"]
pub struct PendingToken {
    tenant: Entry,
    user_id: String,
    redirect_url: String,
    impersonator_id: Option<String>,
}

impl PendingToken {
    /// Names who's impersonating: the key of your admin, which
    /// [`Impersonation::impersonator_id`] gives back when the token is redeemed.
    ///
    /// ```ignore
    /// let token = tenancy::impersonation::token(&tenant, user_id, "/dashboard")
    ///     .impersonator(admin.id)
    ///     .await?;
    /// ```
    ///
    /// A table of tokens made before 0.16 needs an `impersonator_id` column first: see the
    /// upgrade guide.
    pub fn impersonator(mut self, id: impl ToString) -> Self {
        self.impersonator_id = Some(id.to_string());
        self
    }
}

impl IntoFuture for PendingToken {
    type Output = Result<String>;
    type IntoFuture = Pin<Box<dyn Future<Output = Result<String>> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(store(self))
    }
}

/// Stores a new token, and returns it.
async fn store(pending: PendingToken) -> Result<String> {
    let PendingToken {
        tenant,
        user_id,
        redirect_url,
        impersonator_id,
    } = pending;
    let token = laravel::str::random(64);
    let lifetime = Duration::from(Tenancy::resolve().await.config.impersonation_lifetime);
    let lifetime = i64::try_from(lifetime.as_secs()).unwrap_or(i64::MAX);

    scope::central(async {
        // Tokens nobody redeemed don't pile up.
        db::table(TABLE)
            .filter(col("expires_at").lt(now()))
            .delete()
            .await?;
        let row = values! {
            token: token.as_str(),
            tenant: tenant.key,
            tenant_id: tenant.id,
            user_id: user_id,
            redirect_url: redirect_url.as_str(),
            expires_at: now().saturating_add(lifetime),
        };
        // Only a token that names its impersonator needs the column, so a table made before it
        // had one still takes the rest.
        match impersonator_id {
            None => db::table(TABLE).insert(row).await,
            Some(impersonator_id) => db::table(TABLE)
                .insert(row.set("impersonator_id", impersonator_id))
                .await
                .map_err(|error| {
                    error.context(
                        "the impersonation token couldn't be stored with its impersonator: a table of \
                         tokens made before 0.16 needs an `impersonator_id` column (see the upgrade guide)",
                    )
                }),
        }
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
        let rows = db::table(TABLE)
            .filter(col("token").eq(token))
            .into_query()
            .select()
            .await?;
        let found = rows.iter().map(Token::from).collect::<Result<Vec<_>>>()?;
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
        impersonator_id: found.impersonator_id,
    })
}

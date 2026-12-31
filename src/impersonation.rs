//! Signing in to a tenant as one of its users, from your central application.
//!
//! An admin screen on your central domain can't sign anyone in at a tenant's domain: the session
//! there is the tenant's own. Instead it makes a single-use link to the tenant's domain, and a
//! route there signs the admin in as the user:
//!
//! ```no_run
//! # use laravel::prelude::*;
//! # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
//! # impl Tenantable for Tenant {}
//! # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/user.rs"));
//! # async fn example(route: &mut Router, tenant: Tenant, user: User, admin: User) -> laravel::Result<Redirect> {
//! // Tenant routes: one line.
//! route.get("/impersonate/{token}", tenancy::impersonation::sign_in::<User>);
//!
//! // Central: send the admin there.
//! let url = tenancy::impersonation::url::<User>(&tenant, user.id, "/dashboard")
//!     .impersonator(admin.id)
//!     .await?;
//!
//! Ok(Redirect::to(url))
//! # }
//! # fn main() {}
//! ```
//!
//! To sign in yourself, make the token with [`token`] and redeem it in your own route:
//!
//! ```no_run
//! # use laravel::prelude::*;
//! # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
//! # impl Tenantable for Tenant {}
//! # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/user.rs"));
//! # async fn example(route: &mut Router) -> laravel::Result<()> {
//! route.get("/impersonate/{token}", async |Params(token): Params<String>, auth: Auth<User>| -> laravel::Result<Redirect> {
//!     let impersonation = tenancy::impersonation::redeem(&token).await?;
//!     let user = User::find_or_fail(impersonation.user_id::<i64>()?).await?;
//!     auth.login(&user).await?;
//!
//!     Ok(impersonation.redirect())
//! });
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! A token works once, for the tenant it was made for, and for a minute (set
//! `TENANCY_IMPERSONATION_LIFETIME` to change that). Keep them in a table in your central
//! database, with a migration that holds only [`table!`]:
//!
//! ```no_run
//! # use laravel::prelude::*;
//! # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
//! # impl Tenantable for Tenant {}
//! # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/user.rs"));
//! // database/migrations/2026_12_01_000002_create_tenant_impersonation_tokens_table.rs
//! tenancy::impersonation::table!();
//! # fn main() {}
//! ```
//!
//! The table keeps only a hash of each token, and a token only sends its bearer to a path on the
//! tenant's domain.
//!
//! To know who's impersonating once they're signed in, for an audit log, or to keep them from
//! what only the user themselves should see, name them as you make the token. [`sign_in`] keeps
//! them in the session, where [`impersonator`] reads them. In your own route, keep
//! [`Impersonation::impersonator_id`] in the session yourself:
//!
//! ```no_run
//! # use laravel::prelude::*;
//! # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
//! # impl Tenantable for Tenant {}
//! # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/user.rs"));
//! # async fn example(tenant: Tenant, user_id: i64, admin: User) -> laravel::Result<()> {
//! let token = tenancy::impersonation::token(&tenant, user_id, "/dashboard")
//!     .impersonator(admin.id)
//!     .await?;
//! # Ok(())
//! # }
//! # fn main() {}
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

/// What the table keeps of a token: its SHA-256, so the table alone signs nobody in.
fn digest(token: &str) -> String {
    use sha2::{Digest as _, Sha256};

    Sha256::digest(token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether `redirect_url` is a path on the current domain: a token never sends its bearer, signed
/// in, anywhere else.
fn is_local(redirect_url: &str) -> bool {
    redirect_url.starts_with('/')
        && !redirect_url.starts_with("//")
        && !redirect_url.contains('\\')
        && !redirect_url.chars().any(char::is_control)
}

/// Laravel's clock, in seconds, so a test that travels in time expires tokens too.
fn now() -> i64 {
    laravel::now().timestamp().as_second()
}

/// A redeemed token: who to sign in as, who's doing it, and where to send them afterwards.
#[derive(Debug, Clone)]
pub struct Impersonation {
    tenant: (String, String),
    completed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    fresh: bool,
    user_id: String,
    redirect_url: String,
    impersonator_id: Option<String>,
}

impl Impersonation {
    /// The key of the tenant's user to sign in as, parsed as `K`:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/user.rs"));
    /// # async fn example(impersonation: tenancy::impersonation::Impersonation) -> laravel::Result<()> {
    /// let user = User::find_or_fail(impersonation.user_id::<i64>()?).await?;
    /// # Ok(())
    /// # }
    /// # fn main() {}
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
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/user.rs"));
    /// # async fn example(impersonation: tenancy::impersonation::Impersonation, session: Session) -> laravel::Result<()> {
    /// if let Some(admin) = impersonation.impersonator_id::<i64>()? {
    ///     session.put("impersonator_id", admin);
    /// }
    /// # Ok(())
    /// # }
    /// # fn main() {}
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
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
/// # impl Tenantable for Tenant {}
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/user.rs"));
/// # async fn example(tenant: Tenant, user_id: i64) -> laravel::Result<()> {
/// let token = tenancy::impersonation::token(&tenant, user_id, "/dashboard").await?;
/// # Ok(())
/// # }
/// # fn main() {}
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
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/user.rs"));
    /// # async fn example(tenant: Tenant, user_id: i64, admin: User) -> laravel::Result<()> {
    /// let token = tenancy::impersonation::token(&tenant, user_id, "/dashboard")
    ///     .impersonator(admin.id)
    ///     .await?;
    /// # Ok(())
    /// # }
    /// # fn main() {}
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
    if !is_local(&redirect_url) {
        return Err(laravel::Error::msg(format!(
            "`{redirect_url}` can't be where an impersonation token sends its bearer: give a path on \
             the tenant's domain, such as `/dashboard`"
        )));
    }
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
            token: digest(&token),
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

    let token = digest(token);
    let found = scope::central(async {
        let rows = db::table(TABLE)
            .filter(col("token").eq(token.as_str()))
            .into_query()
            .select()
            .await?;
        let found = rows.iter().map(Token::from).collect::<Result<Vec<_>>>()?;
        // Deleting it is what redeems it: of two requests with one token, one deletes the row.
        let redeemed = db::table(TABLE)
            .filter(col("token").eq(token.as_str()))
            .delete()
            .await?;

        Ok::<_, laravel::Error>(found.into_iter().next().filter(|_| redeemed == 1))
    })
    .await?
    .ok_or_else(refused)?;

    // A token made for a deleted tenant names its primary key, which the tenant that took its
    // key doesn't have.
    let theirs = found.tenant == tenant.key
        && crate::scope::same_id(&found.tenant_id, &tenant.id, tenant.ulid);

    if !theirs
        || found.tenant_id.is_empty()
        || found.expires_at < now()
        || !is_local(&found.redirect_url)
    {
        return Err(refused());
    }

    Ok(Impersonation {
        tenant: (tenant.key.clone(), tenant.id.clone()),
        completed: Default::default(),
        fresh: false,
        user_id: found.user_id,
        redirect_url: found.redirect_url,
        impersonator_id: found.impersonator_id,
    })
}

/// The session key [`sign_in`] keeps the impersonator's key under.
const IMPERSONATOR: &str = "tenancy.impersonator";

/// A route on the tenant's domain that redeems a token and signs its bearer in as the user it
/// names, as `U`, then redirects them where the token says:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
/// # impl Tenantable for Tenant {}
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/user.rs"));
/// # async fn example(route: &mut Router) -> laravel::Result<()> {
/// // routes/web.rs, in the routes that run as a tenant
/// route.get("/impersonate/{token}", tenancy::impersonation::sign_in::<User>);
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
///
/// Make the link with [`url()`]. When the token named who's impersonating,
/// [`impersonator`] reads them from the session for the rest of it.
///
/// The response isn't cached, and sends no referrer on, so the token isn't left anywhere.
///
/// # Errors
///
/// Returns a `403` when [`redeem`] refuses the token, or the user it names isn't there.
pub async fn sign_in<U>(
    laravel::routing::Params(token): laravel::routing::Params<String>,
    auth: laravel::auth::Auth<U>,
    session: laravel::session::Session,
) -> Result<laravel::http::Response>
where
    U: laravel::auth::Authenticatable + laravel::model::Model,
{
    tenants_own::<U>()?;
    redeem(&token).await?.login(auth, session, |_| true).await
}

impl Impersonation {
    /// Clears the request session after eligibility succeeds, before logging in.
    #[must_use]
    pub fn fresh_session(mut self) -> Self {
        self.fresh = true;
        self
    }

    /// Completes a redeemed visit once, in its original tenant. A refusal spends the
    /// token and leaves the current login intact. Pass the route's own auth and session.
    pub async fn complete<U>(
        self,
        auth: laravel::auth::Auth<U>,
        session: laravel::session::Session,
        eligible: impl FnOnce(&U) -> bool,
    ) -> Result<laravel::http::Response>
    where
        U: laravel::auth::Authenticatable + laravel::model::Model,
    {
        crate::http::verify_session(&session)?;
        self.login(auth, session, eligible).await
    }

    async fn login<U>(
        self,
        auth: laravel::auth::Auth<U>,
        session: laravel::session::Session,
        eligible: impl FnOnce(&U) -> bool,
    ) -> Result<laravel::http::Response>
    where
        U: laravel::auth::Authenticatable + laravel::model::Model,
    {
        use laravel::axum::http::header::{CACHE_CONTROL, HeaderValue, REFERRER_POLICY};
        use laravel::http::IntoResponse as _;

        tenants_own::<U>()?;
        let impersonation = self;
        let bound = scope::current().ok_or_else(|| laravel::abort(403))?;
        if bound.key != impersonation.tenant.0
            || bound.id != impersonation.tenant.1
            || impersonation
                .completed
                .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return Err(laravel::abort(403));
        }
        let user = crate::sync::parse_key::<U::Key>(&impersonation.user_id)
            .ok_or_else(|| laravel::abort(403))?;
        let user = crate::framework::find::<U>(user)
            .await?
            .ok_or_else(|| laravel::abort(403))?;
        if !eligible(&user) {
            return Err(laravel::abort(403));
        }
        if impersonation.fresh {
            crate::http::reset_session()?;
        }
        auth.login(&user).await?;
        // Kept with the user it's for: signing in keeps what the session held, so a later sign-in as
        // someone else, in another way, mustn't be taken for this impersonation.
        match &impersonation.impersonator_id {
            Some(impersonator) => {
                session.put(IMPERSONATOR, (user.auth_id(), impersonator.as_str()))
            }
            None => {
                session.forget(IMPERSONATOR);
            }
        }

        // Announced once the session is signed in. A listener's error is reported, since the
        // sign-in it would be told about is done, and the response goes out the same.
        if let Some(tenant) = scope::current() {
            crate::events::signed_in(
                tenant.key.clone(),
                tenant.id.clone(),
                // The id as the user model writes it, not as the token spelled it.
                crate::framework::key_text(&user),
                impersonation.impersonator_id.clone(),
            )
            .await;
        }

        let mut response = impersonation.redirect().into_response();
        let headers = response.headers_mut();
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));

        Ok(response)
    }
}

/// Ends a marked visit on this device and returns the impersonator for your audit.
/// An ordinary login or a visit without an impersonator is left alone.
///
/// Once the user is signed out and the session is a new one, it dispatches
/// [`ImpersonationEnded`](crate::events::ImpersonationEnded). Nothing is dispatched when it returns
/// `None` or an error. A listener's error is reported, and the visit has still ended.
pub async fn finish<K: FromStr, U: laravel::auth::Authenticatable>(
    session: &laravel::session::Session,
    auth: &laravel::auth::Auth<U>,
) -> Result<Option<K>> {
    crate::http::verify_session(session)?;
    let Some(id) = impersonator(session, auth).await? else {
        return Ok(None);
    };
    // Read before the session is cleared. The marker names the user that `impersonator` just found
    // signed in, and `verify_session` found the session to be the current tenant's.
    let ended = scope::current().zip(session.get::<(serde_json::Value, String)>(IMPERSONATOR));
    auth.logout_current_device().await?;
    crate::http::reset_session()?;
    if let Some((tenant, (user, impersonator))) = ended {
        let user = match user {
            serde_json::Value::String(user) => user,
            user => user.to_string(),
        };
        crate::events::impersonation_ended(
            tenant.key.clone(),
            tenant.id.clone(),
            user,
            impersonator,
        )
        .await;
    }

    Ok(Some(id))
}

/// Who's impersonating the signed-in user, as the token [`sign_in`] redeemed named them, parsed
/// as `K`. `None` when nobody is: the session was signed in some other way, or as another user
/// since.
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
/// # impl Tenantable for Tenant {}
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/user.rs"));
/// # async fn example(session: Session, auth: Auth<User>) -> laravel::Result<()> {
/// if let Some(admin) = tenancy::impersonation::impersonator::<i64, _>(&session, &auth).await? {
///     // Show a banner, and keep them from what only the user should see.
/// }
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
///
/// # Errors
///
/// Returns an error when the signed-in user can't be read, and when the impersonator's key
/// can't be parsed as `K`.
pub async fn impersonator<K, U>(
    session: &laravel::session::Session,
    auth: &laravel::auth::Auth<U>,
) -> Result<Option<K>>
where
    K: FromStr,
    U: laravel::auth::Authenticatable,
{
    let Some((user, impersonator)) = session.get::<(U::Id, String)>(IMPERSONATOR) else {
        return Ok(None);
    };
    if auth.id().await? != Some(user) {
        return Ok(None);
    }

    impersonator.parse().map(Some).map_err(|_| {
        laravel::Error::msg(format!(
            "the impersonator's key `{impersonator}` can't be parsed as a `{}`",
            std::any::type_name::<K>()
        ))
    })
}

/// Makes a token, as [`token`] does, and returns the URL on the tenant's domain of the
/// [`sign_in`] route for `U` that redeems it:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
/// # impl Tenantable for Tenant {}
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/user.rs"));
/// # async fn example(tenant: Tenant, user: User, admin: User) -> laravel::Result<Redirect> {
/// // Central: send the admin to the tenant, signed in as the user.
/// let url = tenancy::impersonation::url::<User>(&tenant, user.id, "/dashboard")
///     .impersonator(admin.id)
///     .await?;
///
/// Ok(Redirect::to(url))
/// # }
/// # fn main() {}
/// ```
///
/// The URL is on the tenant's domain, as [`TenantOperations::url`](crate::TenantOperations::url)
/// builds it: its own, or its subdomain of your first central domain. For a tenant identified by
/// path or header, make a [`token`] and build the link yourself.
///
/// # Errors
///
/// The awaited URL is an error when the token can't be stored, when no route uses
/// `sign_in::<U>`, and when `U` is kept on a connection of its own, such as `central`.
pub fn url<U>(tenant: &impl Tenantable, user_id: impl ToString, redirect_url: &str) -> PendingUrl
where
    U: laravel::auth::Authenticatable + laravel::model::Model,
{
    PendingUrl {
        token: token(tenant, user_id, redirect_url),
        domain: crate::tenant::TenantOperations::url(tenant, "/"),
        route: route_path::<U>,
    }
}

/// Refuses a user model with a connection of its own, such as `central`. Its users aren't the
/// tenant's, so a token for one of the tenant's users would sign in whoever has that key there.
fn tenants_own<U: laravel::model::Model>() -> Result<()> {
    match U::META.connection {
        Some(connection) => Err(laravel::Error::msg(format!(
            "impersonation signs in one of the tenant's own users, and `{}` is kept on the `{connection}` \
             connection: give it no connection, so it's read from the tenant's database",
            U::META.table
        ))),
        None => Ok(()),
    }
}

/// The path of the [`sign_in`] route for `U` that redeems `token`.
fn route_path<U>(token: &str) -> Result<String>
where
    U: laravel::auth::Authenticatable + laravel::model::Model,
{
    tenants_own::<U>()?;
    let url = laravel::url::route(sign_in::<U>, token)?;
    // The route is built on the current origin. Only its path is kept, to go on the tenant's
    // domain.
    let path = url
        .split_once("://")
        .and_then(|(_, rest)| rest.find('/').map(|slash| rest[slash..].to_owned()))
        .unwrap_or_else(|| "/".to_owned());

    Ok(path)
}

/// An impersonation URL that's made when you await it. [`url()`] returns one.
#[must_use = "the token is made only when it's awaited"]
pub struct PendingUrl {
    token: PendingToken,
    domain: String,
    route: fn(&str) -> Result<String>,
}

impl PendingUrl {
    /// Names who's impersonating, as [`PendingToken::impersonator`] does.
    pub fn impersonator(mut self, id: impl ToString) -> Self {
        self.token = self.token.impersonator(id);
        self
    }
}

impl IntoFuture for PendingUrl {
    type Output = Result<String>;
    type IntoFuture = Pin<Box<dyn Future<Output = Result<String>> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            // The route is found before a token is stored, so a missing one leaves none behind.
            (self.route)("0")?;
            let token = self.token.await?;
            let path = (self.route)(&token)?;

            Ok(format!("{}{}", self.domain.trim_end_matches('/'), path))
        })
    }
}

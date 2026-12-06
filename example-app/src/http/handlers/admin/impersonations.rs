use laravel::auth::Auth;
use laravel::prelude::*;
use tenancy::Synced;

use crate::models::{Tenant, User};

#[laravel::input]
#[validate(authenticated)]
pub struct NewImpersonation {
    #[validate(required)]
    tenant_id: i64,
    #[validate(required)]
    user_id: i64,
}

/// Starts signing in as a member of a tenant: makes a single-use token for that tenant and user,
/// and sends the browser to the tenant to redeem it.
pub async fn store(Valid(form): Valid<NewImpersonation>) -> laravel::Result<Redirect> {
    let tenant = Tenant::find_or_fail(form.tenant_id).await?;
    let user = User::find_or_fail(form.user_id).await?;
    laravel::abort_unless(user.is_attached_to(&tenant).await?, 404)?;

    let dashboard = format!("/{}/dashboard", tenant.slug);
    let token = tenancy::impersonation::token(&tenant, user.id, &dashboard).await?;

    Ok(Redirect::to(format!("/{}/impersonate/{token}", tenant.slug)))
}

/// Redeems a token at the tenant it was made for, and signs in as its user. A token is refused
/// at any other tenant, after it expires, and the second time.
pub async fn show(Params((_, token)): Params<(String, String)>, auth: Auth<User>) -> laravel::Result<Redirect> {
    let impersonation = tenancy::impersonation::redeem(&token).await?;
    let user = User::find_or_fail(impersonation.user_id::<i64>()?).await?;
    auth.login(&user).await?;

    Ok(impersonation.redirect())
}

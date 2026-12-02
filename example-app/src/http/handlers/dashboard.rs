use laravel::auth::Authenticated;
use laravel::inertia::{self, props};
use laravel::prelude::*;

use crate::models::{Tenant, User};

/// Sends the user to the dashboard of the tenant they last opened, or else their first tenant.
#[laravel::auth::page(home)]
pub async fn show(Authenticated(user): Authenticated<User>, session: Session) -> laravel::Result<Response> {
    let tenants = user.tenants().query().order_by(Tenant::name).get().await?;
    let last = session.get::<String>("tenant");
    let tenant = tenants
        .iter()
        .find(|tenant| Some(&tenant.slug) == last.as_ref())
        .or(tenants.first());

    Ok(match tenant {
        Some(tenant) => Redirect::to(format!("/{}/dashboard", tenant.slug)).into_response(),
        None => inertia::render("no-tenants", props! {}).into_response(),
    })
}

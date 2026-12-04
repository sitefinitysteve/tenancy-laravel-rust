use laravel::console::{Console, command};
use laravel::model::create;
use tenancy::prelude::*;

use crate::models::Tenant;

/// Create a tenant, with its database.
#[command("tenants:create")]
pub async fn create_tenant(
    /// The tenant's subdomain, such as `acme`.
    slug: String,
    /// The tenant's name.
    name: String,
    console: &mut Console,
) -> laravel::Result<()> {
    let tenant = create!(Tenant { slug: slug, name: name }).await?;
    tenant.create_database().await?;

    console.success(format!("Created the tenant `{}`.", tenant.slug));

    Ok(())
}

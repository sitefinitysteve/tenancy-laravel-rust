use laravel::http::{Middleware, Next};
use laravel::prelude::*;
use tenancy::Tenantable;

use crate::models::{Tenant, User};

/// Lets a request through only when the signed-in user is a member of the request's tenant.
///
/// Identifying a tenant by its path only chooses the database. Without this, anyone signed in could
/// type `/globex/dashboard` and read Globex's data. A non-member gets a `404`, the same as a tenant
/// that doesn't exist, so the response doesn't reveal which tenants there are.
#[derive(Debug, Clone, Copy)]
pub struct EnsureTenantMember;

impl Middleware for EnsureTenantMember {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let user: Option<User> = request.user().await?;
        let tenant = Tenant::current().await?;

        let member = match (user, tenant) {
            (Some(user), Some(tenant)) => user.tenants().query().filter(Tenant::id.eq(tenant.id)).count().await? > 0,
            _ => false,
        };
        laravel::abort_unless(member, 404)?;

        Ok(next.run(request).await)
    }
}

mod ensure_admin;
mod ensure_tenant_member;
mod handle_inertia_requests;

use laravel::http::{Next, middleware};
use laravel::prelude::*;

pub use ensure_admin::EnsureAdmin;
pub use ensure_tenant_member::EnsureTenantMember;
pub use handle_inertia_requests::HandleInertiaRequests;

#[middleware]
pub async fn example_middleware(request: Request, next: Next) -> Response {
    next.run(request).await
}

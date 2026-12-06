use laravel::http::{Middleware, Next};
use laravel::prelude::*;

use crate::models::User;

/// Lets a request through only for an admin.
#[derive(Debug, Clone, Copy)]
pub struct EnsureAdmin;

impl Middleware for EnsureAdmin {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let user: Option<User> = request.user().await?;
        laravel::abort_unless(user.is_some_and(|user| user.is_admin), 403)?;

        Ok(next.run(request).await)
    }
}

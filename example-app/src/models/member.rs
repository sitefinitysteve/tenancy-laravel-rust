use laravel::model::{Changes, Draft, Hooks, model};
use laravel::time::Timestamp;

use crate::models::User;

/// A tenant's copy of a user who belongs to it, kept in the tenant's database.
///
/// The package writes it when the user is attached, and keeps `name` and `email` in step with the
/// central user. `role` is the tenant's own.
#[model(hooks)]
pub struct Member {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub email: String,
    pub role: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

// A tenant can change a member's role, but only the central user can change who they are.
impl Hooks for Member {
    async fn creating(_: &mut Draft<Self>) -> laravel::Result<()> {
        tenancy::sync::creating::<User>()
    }

    async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
        tenancy::sync::updating::<User>(changes)
    }

    async fn deleting(&self) -> laravel::Result<()> {
        tenancy::sync::deleting::<User>()
    }
}

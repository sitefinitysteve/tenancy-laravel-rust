use laravel::model::{BelongsTo, model};
use laravel::time::Timestamp;

use crate::models::Member;

/// A project, kept in its tenant's database.
#[model]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub member_id: Option<i64>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    /// Who added it, while they still belong to the tenant.
    #[belongs_to]
    pub member: BelongsTo<Option<Member>>,
}

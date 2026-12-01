use laravel::model::model;
use laravel::time::Timestamp;

/// A project, kept in its tenant's database.
#[model]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

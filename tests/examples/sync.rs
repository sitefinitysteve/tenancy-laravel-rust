use tenancy::{Synced, sync::Columns};
#[laravel::model::model(connection = "central")]
pub struct User {
    pub id: i64,
    pub team_id: i64,
    pub name: String,
    pub email: String,
    pub plan: String,
}

#[laravel::model::model]
pub struct Member {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub email: String,
    pub active: bool,
}

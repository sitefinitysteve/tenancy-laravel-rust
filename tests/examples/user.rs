use laravel::auth::{Auth, Authenticatable, RememberToken};
use laravel::hash::PasswordHash;
#[laravel::model::model]
#[derive(Authenticatable)]
pub struct User {
    pub id: i64,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
}

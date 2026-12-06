use laravel::auth::{Authenticatable, RememberToken};
use laravel::hash::PasswordHash;
use laravel::model::{Faker, IntoCreate, create, factory, model};
use laravel::time::Timestamp;
use tenancy::Synced;
use tenancy::sync::Columns;

use crate::models::{Member, Tenant};

// Users are central: pinned to the central connection, they're the same person at every tenant.
#[model(connection = "postgres")]
#[derive(Authenticatable)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub email_verified_at: Option<Timestamp>,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    #[default]
    pub is_admin: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Attaching a user to a tenant makes them a member of it: the tenant gets a copy of their name and
/// email, which follows every change to them. `user.attached_tenants()` lists their tenants.
impl Synced for User {
    type TenantModel = Member;

    fn columns() -> Columns<Self, Member> {
        Columns::linked_by(Member::user_id)
            .column(User::name, Member::name)
            .column(User::email, Member::email)
    }
}

impl User {
    /// The tenants the user belongs to, by name.
    pub async fn tenants(&self) -> laravel::Result<Vec<Tenant>> {
        let mut tenants: Vec<Tenant> = self.attached_tenants().await?;
        tenants.sort_by(|a, b| a.name.cmp(&b.name));

        Ok(tenants)
    }
}

#[factory(User)]
pub struct UserFactory;

impl UserFactory {
    fn definition(fake: &mut Faker) -> impl IntoCreate<User> {
        create!(User {
            name: fake.name(),
            email: fake.unique().email(),
            email_verified_at: laravel::now(),
            password: "password",
        })
    }

    pub fn admin(self) -> Self {
        self.state(|user, _| user.is_admin(true))
    }

    pub fn unverified(self) -> Self {
        self.state(|user, _| user.email_verified_at(None::<Timestamp>))
    }
}

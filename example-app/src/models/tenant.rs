use laravel::model::{BelongsTo, create, model, update};
use laravel::time::Timestamp;
use tenancy::{Database, HasPending, MaintenanceMode, Tenantable};

use crate::models::User;

/// A customer of the application, with a database of its own.
#[model(connection = "postgres", route_key = "slug")]
pub struct Tenant {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub database: Option<String>,
    pub pending_since: Option<Timestamp>,
    pub creator_id: Option<i64>,
    pub down_since: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    /// The central user who created the tenant. `find_with` loads it with every tenant a request
    /// or job runs as, so `Current<Tenant>` hands it over already loaded.
    #[belongs_to]
    pub creator: BelongsTo<Option<User>>,
}

/// A tenant's database is named by its `database` column, or after its slug when that's empty.
impl Tenantable for Tenant {
    fn database() -> Database<Self> {
        Database::column(Tenant::database)
    }
}

/// `laravel tenants:pending-create` builds workspaces ahead of time, so creating one doesn't wait
/// for a database. Each is named for its database, not its slug, because the customer who claims
/// it picks the slug.
impl HasPending for Tenant {
    fn is_pending(&self) -> bool {
        self.pending_since.is_some()
    }

    async fn create_pending() -> laravel::Result<Self> {
        let id = laravel::str::random(12).to_lowercase();

        create!(Tenant {
            slug: format!("pending-{id}"),
            name: "Pending workspace",
            database: format!("workspace_{id}"),
            pending_since: laravel::now(),
        })
        .await
    }

    /// One conditional update, so two sign-ups can never both claim the same workspace.
    async fn claim_pending(&mut self) -> laravel::Result<bool> {
        let claimed = Tenant::query()
            .filter(Tenant::id.eq(self.id))
            .filter(Tenant::pending_since.is_not_null())
            .update()
            .pending_since(None::<Timestamp>)
            .await?;
        self.pending_since = None;

        Ok(claimed == 1)
    }

    async fn only_pending() -> laravel::Result<Vec<Self>> {
        Tenant::query().filter(Tenant::pending_since.is_not_null()).get().await
    }
}

/// `laravel tenants:down globex` answers Globex's requests with a `503` until `tenants:up`.
impl MaintenanceMode for Tenant {
    fn is_down_for_maintenance(&self) -> bool {
        self.down_since.is_some()
    }

    async fn put_down_for_maintenance(&mut self) -> laravel::Result<()> {
        update!(self {
            down_since: laravel::now()
        })
        .await
    }

    async fn bring_up_from_maintenance(&mut self) -> laravel::Result<()> {
        update!(self {
            down_since: None::<Timestamp>
        })
        .await
    }
}

use laravel::auth::Authenticated;
use laravel::inertia::{self, Page, props};
use laravel::model::{create, update};
use laravel::prelude::*;
use serde_json::json;
use tenancy::Synced;
use tenancy::prelude::*;
use tenancy::validation::TenantKey;

use crate::models::{Member, Tenant, User};

#[laravel::input]
#[validate(authenticated)]
pub struct NewWorkspace {
    #[validate(required, max_length(255))]
    name: String,
    /// The workspace's address, as in `/hooli/dashboard`. `TenantKey` refuses malformed keys and
    /// reserved ones such as `admin` or `settings`.
    #[transform(lowercase)]
    #[validate(bail, required, TenantKey, unique(Tenant::slug))]
    address: String,
}

pub async fn create() -> Page {
    inertia::render("workspaces/create", props! {})
}

/// Creates a workspace with its own database, and makes the user who asked for it its owner. A
/// workspace built ahead of time is used when there is one, so the user doesn't wait for a database.
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<NewWorkspace>,
) -> laravel::Result<Redirect> {
    let tenant = match Tenant::pull_pending().await? {
        // Its database is named in its `database` column, so it stays put when the slug changes.
        Some(mut tenant) => {
            update!(tenant {
                slug: &form.address,
                name: &form.name,
                creator_id: user.id,
            })
            .await?;
            tenant
        }
        None => {
            let tenant = create!(Tenant {
                slug: &form.address,
                name: &form.name,
                creator_id: user.id,
            })
            .await?;
            tenant.create_database().await?;
            tenant
        }
    };

    // Attaching writes the user's member row in the new database. The role is the tenant's to set.
    user.attach(&tenant).await?;
    tenant
        .run(async {
            let mut owner = Member::query()
                .filter(Member::user_id.eq(user.id))
                .first_or_fail()
                .await?;
            update!(owner { role: "owner" }).await
        })
        .await?;

    inertia::flash(
        "toast",
        json!({ "type": "success", "message": format!("Created {}.", tenant.name) }),
    )?;

    Ok(Redirect::to(format!("/{}/dashboard", tenant.slug)))
}

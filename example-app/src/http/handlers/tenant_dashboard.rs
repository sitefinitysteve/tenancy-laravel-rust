use laravel::db;
use laravel::inertia::{self, Page, props};
use laravel::prelude::*;
use tenancy::http::Current;

use crate::models::{Project, Tenant};

/// A tenant's dashboard. Everything on it is read inside the tenant's request, so from its database.
pub async fn show(tenant: Current<Tenant>, session: Session) -> laravel::Result<Page> {
    session.put("tenant", &tenant.slug);

    let database = db::query!("SELECT current_database()")
        .scalar::<String>()
        .await?
        .unwrap_or_default();
    let projects = Project::query()
        .order_by(Project::created_at.desc())
        .order_by(Project::id.desc())
        .get()
        .await?;

    Ok(inertia::render(
        "dashboard",
        props! {
            tenant => &tenant.0,
            database => database,
            projects => projects,
        },
    ))
}

use laravel::db::seeder;
use laravel::model::create;
use tenancy::prelude::*;

use crate::models::{Project, Tenant, User};

#[seeder(default, without_events)]
pub async fn database() -> laravel::Result<()> {
    let acme = tenant("acme", "Acme", &["Rocket skates", "Giant magnet", "Portable hole"]).await?;
    let globex = tenant("globex", "Globex", &["Hammock district", "Doomsday device"]).await?;
    let initech = tenant("initech", "Initech", &["TPS reports"]).await?;

    // Signs in to Acme and Globex, and can't open Initech.
    let test = create!(User::factory() {
        name: "Test User",
        email: "test@example.com",
    })
    .await?;
    test.tenants().attach([&acme, &globex]).await?;

    // Only Initech's.
    let peter = create!(User::factory() {
        name: "Peter Gibbons",
        email: "peter@example.com",
    })
    .await?;
    peter.tenants().attach(&initech).await?;

    Ok(())
}

/// Creates a tenant with its database, and its projects there. A database left over from an
/// earlier seed keeps the projects it already has.
async fn tenant(slug: &str, name: &str, projects: &[&str]) -> laravel::Result<Tenant> {
    let tenant = create!(Tenant { slug: slug, name: name }).await?;
    tenant.create_database().await?;

    tenant
        .run(async {
            if Project::query().count().await? == 0 {
                for project in projects {
                    create!(Project { name: *project }).await?;
                }
            }

            Ok::<_, laravel::Error>(())
        })
        .await?;

    Ok(tenant)
}

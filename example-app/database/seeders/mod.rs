use laravel::db::{self, seeder};
use laravel::model::{create, update};
use tenancy::Synced;
use tenancy::prelude::*;

use crate::models::{Member, Project, Tenant, User};

#[seeder(default, without_events)]
pub async fn database() -> laravel::Result<()> {
    let test = user("Test User", "test@example.com").await?;
    let ada = user("Ada Lovelace", "ada@example.com").await?;
    let peter = user("Peter Gibbons", "peter@example.com").await?;
    // Belongs to no tenant, and can sign in as any tenant's member from `/admin/tenants`.
    create!(User::factory().admin() { name: "Support", email: "admin@example.com" }).await?;

    let acme = tenant("acme", "Acme", &test).await?;
    let globex = tenant("globex", "Globex", &test).await?;
    let initech = tenant("initech", "Initech", &peter).await?;

    // The seed runs in one transaction, and a user attached inside a transaction gets their copy
    // in the tenant only once it commits. The roles and projects below point at those copies, so
    // the users are attached after the commit, when `attach` writes each copy before it returns.
    db::after_commit(async move || {
        // Owns Acme, works at Globex, and can't open Initech.
        join(&test, &acme, "owner").await?;
        join(&test, &globex, "member").await?;
        // Only Acme's, so Acme's team has two people and Globex's has one.
        join(&ada, &acme, "member").await?;
        // Only Initech's.
        join(&peter, &initech, "owner").await?;

        projects(&acme, &test, &["Rocket skates", "Giant magnet", "Portable hole"]).await?;
        projects(&globex, &test, &["Hammock district", "Doomsday device"]).await?;
        projects(&initech, &peter, &["TPS reports"]).await
    })
    .await
}

async fn tenant(slug: &str, name: &str, creator: &User) -> laravel::Result<Tenant> {
    let tenant = create!(Tenant {
        slug: slug,
        name: name,
        creator_id: creator.id,
    })
    .await?;
    tenant.create_database().await?;

    Ok(tenant)
}

async fn user(name: &str, email: &str) -> laravel::Result<User> {
    create!(User::factory() { name: name, email: email }).await
}

/// Attaches the user to the tenant, which writes their member row there, and gives them a role.
async fn join(user: &User, tenant: &Tenant, role: &str) -> laravel::Result<()> {
    user.attach(tenant).await?;

    tenant
        .run(async {
            let mut member = Member::query()
                .filter(Member::user_id.eq(user.id))
                .first_or_fail()
                .await?;
            update!(member { role: role }).await
        })
        .await
}

/// Adds the tenant's projects, credited to `user`. A database left over from an earlier seed keeps
/// the projects it already has.
async fn projects(tenant: &Tenant, user: &User, names: &[&str]) -> laravel::Result<()> {
    tenant
        .run(async {
            if Project::query().count().await? > 0 {
                return Ok(());
            }
            let member = Member::query()
                .filter(Member::user_id.eq(user.id))
                .first_or_fail()
                .await?;
            for name in names {
                create!(Project {
                    name: *name,
                    member_id: member.id,
                })
                .await?;
            }

            Ok::<_, laravel::Error>(())
        })
        .await
}

//! The tenants and users most tests start from.

#![allow(dead_code)]

use app::models::{Member, Project, Tenant, User};
use laravel::model::create;
use tenancy::Synced;
use tenancy::prelude::*;

pub struct World {
    pub acme: Tenant,
    pub globex: Tenant,
    pub initech: Tenant,
    /// A member of Acme and Globex, and not of Initech.
    pub user: User,
    /// Initech's only member.
    pub peter: User,
}

/// Three tenants, each with its own database and one project, and two users.
pub async fn world() -> laravel::Result<World> {
    let acme = tenant("acme", "Acme").await?;
    let globex = tenant("globex", "Globex").await?;
    let initech = tenant("initech", "Initech").await?;

    let user = create!(User::factory() { name: "Wile E. Coyote" }).await?;
    user.attach(&acme).await?;
    user.attach(&globex).await?;
    let peter = create!(User::factory() { name: "Peter Gibbons" }).await?;
    peter.attach(&initech).await?;

    project(&acme, &user, "Rocket skates").await?;
    project(&globex, &user, "Doomsday device").await?;
    project(&initech, &peter, "TPS reports").await?;

    Ok(World {
        acme,
        globex,
        initech,
        user,
        peter,
    })
}

pub async fn tenant(slug: &str, name: &str) -> laravel::Result<Tenant> {
    let tenant = create!(Tenant { slug: slug, name: name }).await?;
    tenant.create_database().await?;

    Ok(tenant)
}

/// Adds a project to the tenant, credited to the user's member row there.
pub async fn project(tenant: &Tenant, user: &User, name: &str) -> laravel::Result<Project> {
    tenant
        .run(async {
            let member = member(user).await?.expect("the user belongs to the tenant");
            create!(Project {
                name: name,
                member_id: member.id,
            })
            .await
        })
        .await
}

/// The names of the tenant's projects, read from its database.
pub async fn names(tenant: &Tenant) -> laravel::Result<Vec<String>> {
    let projects = tenant
        .run(async { Project::query().order_by(Project::id).get().await })
        .await?;

    Ok(projects.into_iter().map(|project| project.name).collect())
}

/// The tenant's members, read from its database.
pub async fn members(tenant: &Tenant) -> laravel::Result<Vec<Member>> {
    tenant
        .run(async { Member::query().order_by(Member::name).get().await })
        .await
}

/// The user's member row in the tenant the caller runs as.
pub async fn member(user: &User) -> laravel::Result<Option<Member>> {
    Member::query().filter(Member::user_id.eq(user.id)).first().await
}

mod common;

use common::{member, members, names, world};
use laravel::model::update;
use tenancy::Synced;
use tenancy::testing::prelude::*;

#[laravel::test]
async fn renaming_yourself_updates_your_copy_in_your_tenants_and_nowhere_else(app: Application) -> laravel::Result<()> {
    let world = world().await?;

    app.patch("/settings/profile")
        .acting_as(&world.user)
        .from("/settings/profile")
        .form([("name", "Wile E. Genius"), ("email", "genius@acme.test")])
        .await
        .assert_redirect_to("/settings/profile");

    for tenant in [&world.acme, &world.globex] {
        let copy = tenant.run(member(&world.user)).await?.expect("a copy");
        assert_eq!(copy.name, "Wile E. Genius");
        assert_eq!(copy.email, "genius@acme.test");
    }
    let initech = members(&world.initech).await?;
    assert_eq!(initech.len(), 1);
    assert_eq!(initech[0].name, "Peter Gibbons");

    Ok(())
}

#[laravel::test]
async fn a_tenant_sets_its_own_roles_but_cant_rewrite_who_a_member_is(_app: Application) -> laravel::Result<()> {
    let world = world().await?;

    world
        .acme
        .run(async {
            let mut copy = member(&world.user).await?.expect("a copy");
            update!(copy { role: "owner" }).await
        })
        .await?;

    let renamed = world
        .acme
        .run(async {
            let mut copy = member(&world.user).await?.expect("a copy");
            update!(copy { name: "Someone else" }).await
        })
        .await;
    assert!(renamed.is_err(), "a tenant renamed a central user's copy");

    let acme = world.acme.run(member(&world.user)).await?.expect("a copy");
    assert_eq!((acme.name.as_str(), acme.role.as_str()), ("Wile E. Coyote", "owner"));
    // The role is Acme's alone: Globex's copy of the same user keeps its own.
    let globex = world.globex.run(member(&world.user)).await?.expect("a copy");
    assert_eq!(globex.role, "member");

    Ok(())
}

#[laravel::test]
async fn joining_and_leaving_a_tenant_opens_and_closes_it(app: Application) -> laravel::Result<()> {
    let world = world().await?;

    app.get("/initech/dashboard")
        .acting_as(&world.user)
        .await
        .assert_not_found();

    world.user.attach(&world.initech).await?;
    app.get("/initech/dashboard")
        .acting_as(&world.user)
        .await
        .assert_inertia()
        .has_count("members", 2)
        .has_count("tenants", 3);

    world.user.detach(&world.initech).await?;
    app.get("/initech/dashboard")
        .acting_as(&world.user)
        .await
        .assert_not_found();
    assert_eq!(members(&world.initech).await?.len(), 1);

    Ok(())
}

#[laravel::test]
async fn deleting_your_account_removes_you_from_every_team_and_keeps_your_projects(
    app: Application,
) -> laravel::Result<()> {
    let world = world().await?;

    app.delete("/settings/profile")
        .acting_as(&world.user)
        .form([("password", "password")])
        .await
        .assert_redirect_to("/");

    for tenant in [&world.acme, &world.globex] {
        assert!(members(tenant).await?.is_empty());
    }
    assert_eq!(names(&world.acme).await?, ["Rocket skates"]);
    assert_eq!(names(&world.globex).await?, ["Doomsday device"]);
    assert_eq!(members(&world.initech).await?.len(), 1);

    Ok(())
}

mod common;

use app::models::{Project, User};
use common::{names, world};
use laravel::model::update;
use tenancy::Synced;
use tenancy::testing::prelude::*;

#[laravel::test]
async fn a_tenants_dashboard_shows_only_its_own_projects(app: Application) -> laravel::Result<()> {
    let world = world().await?;

    app.get("/acme/dashboard")
        .acting_as(&world.user)
        .await
        .assert_inertia()
        .component("dashboard")
        .equals("tenant.slug", "acme")
        .has_count("projects", 1)
        .equals("projects.0.name", "Rocket skates")
        .equals("projects.0.member.name", "Wile E. Coyote")
        .satisfies("database", |database: String| database.contains("acme"));

    app.get("/globex/dashboard")
        .acting_as(&world.user)
        .await
        .assert_inertia()
        .equals("tenant.slug", "globex")
        .has_count("projects", 1)
        .equals("projects.0.name", "Doomsday device")
        .satisfies("database", |database: String| database.contains("globex"));

    Ok(())
}

#[laravel::test]
async fn the_picker_lists_only_the_users_tenants(app: Application) -> laravel::Result<()> {
    let world = world().await?;

    app.get("/acme/dashboard")
        .acting_as(&world.user)
        .await
        .assert_inertia()
        .has_count("tenants", 2)
        .equals("tenants.0.slug", "acme")
        .equals("tenants.1.slug", "globex");

    Ok(())
}

#[laravel::test]
async fn a_user_cant_open_a_tenant_they_dont_belong_to(app: Application) -> laravel::Result<()> {
    let world = world().await?;

    app.get("/initech/dashboard")
        .acting_as(&world.user)
        .await
        .assert_not_found()
        .assert_dont_see("TPS reports");
    app.post("/initech/projects")
        .acting_as(&world.user)
        .form([("name", "Sneaked in")])
        .await
        .assert_not_found();

    assert_eq!(names(&world.initech).await?, ["TPS reports"]);

    Ok(())
}

#[laravel::test]
async fn a_tenant_that_doesnt_exist_looks_the_same_as_one_you_cant_open(app: Application) -> laravel::Result<()> {
    let world = world().await?;

    app.get("/nobody/dashboard")
        .acting_as(&world.user)
        .await
        .assert_not_found();

    Ok(())
}

#[laravel::test]
async fn guests_are_sent_to_log_in_before_learning_anything(app: Application) -> laravel::Result<()> {
    world().await?;

    app.get("/acme/dashboard").await.assert_redirect_to("/login");
    app.get("/nobody/dashboard").await.assert_redirect_to("/login");

    Ok(())
}

#[laravel::test]
async fn a_new_project_is_written_to_its_tenant_only(app: Application) -> laravel::Result<()> {
    let world = world().await?;

    app.post("/acme/projects")
        .acting_as(&world.user)
        .from("/acme/dashboard")
        .form([("name", "Giant magnet")])
        .await
        .assert_redirect_to("/acme/dashboard");

    assert_eq!(names(&world.acme).await?, ["Rocket skates", "Giant magnet"]);
    assert_eq!(names(&world.globex).await?, ["Doomsday device"]);
    assert_eq!(names(&world.initech).await?, ["TPS reports"]);

    Ok(())
}

#[laravel::test]
async fn a_project_id_only_means_something_inside_its_tenant(app: Application) -> laravel::Result<()> {
    let world = world().await?;
    let rocket = world.acme.run(async { Project::query().first_or_fail().await }).await?;
    world.globex.run(async { Project::query().delete().await }).await?;

    // Globex has no project with Acme's ID, so there's nothing to delete.
    app.delete(format!("/globex/projects/{}", rocket.id))
        .acting_as(&world.user)
        .await
        .assert_not_found();
    assert_eq!(names(&world.acme).await?, ["Rocket skates"]);

    app.delete(format!("/acme/projects/{}", rocket.id))
        .acting_as(&world.user)
        .from("/acme/dashboard")
        .await
        .assert_redirect_to("/acme/dashboard");
    assert!(names(&world.acme).await?.is_empty());

    Ok(())
}

#[laravel::test]
async fn the_dashboard_link_goes_to_the_last_tenant_opened(app: Application) -> laravel::Result<()> {
    let world = world().await?;

    app.get("/dashboard")
        .acting_as(&world.user)
        .await
        .assert_redirect_to("/acme/dashboard");

    app.get("/globex/dashboard")
        .acting_as(&world.user)
        .await
        .assert_session_has("tenant", "globex");
    app.get("/dashboard")
        .acting_as(&world.user)
        .with_session(json!({ "tenant": "globex" }))
        .await
        .assert_redirect_to("/globex/dashboard");

    // A tenant the user has since left is skipped.
    app.get("/dashboard")
        .acting_as(&world.user)
        .with_session(json!({ "tenant": "initech" }))
        .await
        .assert_redirect_to("/acme/dashboard");

    Ok(())
}

#[laravel::test]
async fn a_user_without_tenants_is_told_so(app: Application) -> laravel::Result<()> {
    world().await?;
    let loner = User::factory().create().await?;

    app.get("/dashboard")
        .acting_as(&loner)
        .await
        .assert_inertia()
        .component("no-tenants")
        .has_count("tenants", 0);

    Ok(())
}

#[laravel::test]
async fn a_tenants_dashboard_shows_only_its_own_team(app: Application) -> laravel::Result<()> {
    let world = world().await?;
    world.peter.attach(&world.acme).await?;

    app.get("/acme/dashboard")
        .acting_as(&world.user)
        .await
        .assert_inertia()
        .has_count("members", 2)
        .equals("members.0.name", "Peter Gibbons")
        .equals("members.1.name", "Wile E. Coyote");
    app.get("/globex/dashboard")
        .acting_as(&world.user)
        .await
        .assert_inertia()
        .has_count("members", 1)
        .equals("members.0.name", "Wile E. Coyote");

    Ok(())
}

#[laravel::test]
async fn a_new_project_is_credited_to_its_tenants_copy_of_the_user(app: Application) -> laravel::Result<()> {
    let world = world().await?;

    app.post("/globex/projects")
        .acting_as(&world.user)
        .from("/globex/dashboard")
        .form([("name", "Hammock district")])
        .await
        .assert_redirect_to("/globex/dashboard");

    // Globex's member IDs are its own: the project points at Globex's row for the user.
    let (project, member) = world
        .globex
        .run(async {
            let project = Project::query().order_by(Project::id.desc()).first_or_fail().await?;
            let member = common::member(&world.user).await?;
            Ok::<_, laravel::Error>((project, member))
        })
        .await?;
    assert_eq!(project.member_id, member.map(|member| member.id));

    Ok(())
}

#[laravel::test]
async fn the_current_tenant_arrives_with_its_creator_loaded(app: Application) -> laravel::Result<()> {
    let mut world = world().await?;
    update!(world.acme { creator_id: world.peter.id }).await?;

    // Read from the central database with the tenant, by `find_with`, though the rest of the page
    // reads Acme's database.
    app.get("/acme/dashboard")
        .acting_as(&world.user)
        .await
        .assert_inertia()
        .equals("tenant.creator.name", "Peter Gibbons");
    app.get("/globex/dashboard")
        .acting_as(&world.user)
        .await
        .assert_inertia()
        .equals("tenant.creator", serde_json::Value::Null);

    Ok(())
}

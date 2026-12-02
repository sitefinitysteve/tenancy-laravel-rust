use app::models::{Project, Tenant, User};
use laravel::model::create;
use tenancy::testing::prelude::*;

struct World {
    acme: Tenant,
    globex: Tenant,
    initech: Tenant,
    /// A member of Acme and Globex, and not of Initech.
    user: User,
}

async fn world() -> laravel::Result<World> {
    let mut tenants = Vec::new();
    for (slug, name) in [("acme", "Acme"), ("globex", "Globex"), ("initech", "Initech")] {
        let tenant = create!(Tenant { slug: slug, name: name }).await?;
        tenant.create_database().await?;
        tenants.push(tenant);
    }
    let [acme, globex, initech] = <[Tenant; 3]>::try_from(tenants).ok().unwrap();

    acme.run(async { create!(Project { name: "Rocket skates" }).await })
        .await?;
    globex
        .run(async {
            create!(Project {
                name: "Doomsday device"
            })
            .await
        })
        .await?;
    initech
        .run(async { create!(Project { name: "TPS reports" }).await })
        .await?;

    let user = User::factory().create().await?;
    user.tenants().attach([&acme, &globex]).await?;

    Ok(World {
        acme,
        globex,
        initech,
        user,
    })
}

async fn names(tenant: &Tenant) -> laravel::Result<Vec<String>> {
    let projects = tenant.run(async { Project::query().get().await }).await?;

    Ok(projects.into_iter().map(|project| project.name).collect())
}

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

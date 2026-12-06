mod common;

use app::models::Tenant;
use common::{members, names, world};
use tenancy::testing::prelude::*;

#[laravel::test]
async fn a_new_workspace_gets_a_database_of_its_own_with_you_as_its_owner(app: Application) -> laravel::Result<()> {
    let world = world().await?;

    app.post("/workspaces")
        .acting_as(&world.user)
        .form([("name", "Hooli"), ("address", "hooli")])
        .await
        .assert_redirect_to("/hooli/dashboard");

    app.get("/hooli/dashboard")
        .acting_as(&world.user)
        .await
        .assert_inertia()
        .equals("tenant.name", "Hooli")
        .has_count("projects", 0)
        .has_count("members", 1)
        .equals("members.0.role", "owner")
        .equals("tenant.creator.name", "Wile E. Coyote")
        .has_count("tenants", 3)
        .satisfies("database", |database: String| database.contains("hooli"));

    let hooli = Tenant::query().filter(Tenant::slug.eq("hooli")).first_or_fail().await?;
    assert!(names(&hooli).await?.is_empty());
    // Nobody else was let in.
    app.get("/hooli/dashboard")
        .acting_as(&world.peter)
        .await
        .assert_not_found();

    Ok(())
}

#[laravel::test]
async fn a_workspace_cant_take_a_name_the_app_or_another_tenant_uses(app: Application) -> laravel::Result<()> {
    let world = world().await?;

    // Reserved by the package (`admin`, `www`, `dashboard`), by this app for its own pages
    // (`settings`, `workspaces`), taken (`acme`), or not a key at all.
    for slug in [
        "admin",
        "www",
        "dashboard",
        "settings",
        "workspaces",
        "acme",
        "hooli inc",
        "../acme",
    ] {
        app.post("/workspaces")
            .acting_as(&world.user)
            .from("/workspaces/create")
            .form([("name", "Sneaky"), ("address", slug)])
            .await
            .assert_invalid(&["address"]);
    }

    assert_eq!(Tenant::query().count().await?, 3);
    assert_eq!(members(&world.acme).await?.len(), 1);

    Ok(())
}

#[laravel::test]
async fn a_user_without_tenants_can_start_one(app: Application) -> laravel::Result<()> {
    let loner = app::models::User::factory().create().await?;

    app.get("/workspaces/create")
        .acting_as(&loner)
        .await
        .assert_inertia()
        .component("workspaces/create");
    app.post("/workspaces")
        .acting_as(&loner)
        .form([("name", "Pied Piper"), ("address", "pied-piper")])
        .await
        .assert_redirect_to("/pied-piper/dashboard");
    app.get("/dashboard")
        .acting_as(&loner)
        .await
        .assert_redirect_to("/pied-piper/dashboard");

    Ok(())
}

#[laravel::test]
async fn a_new_workspace_takes_a_database_built_ahead_of_time(app: Application) -> laravel::Result<()> {
    let world = world().await?;
    app.command("tenants:pending-create --count 2")
        .await
        .assert_successful();
    let pool = Tenant::query()
        .filter(Tenant::pending_since.is_not_null())
        .get()
        .await?;
    assert_eq!(pool.len(), 2);

    app.post("/workspaces")
        .acting_as(&world.user)
        .form([("name", "Hooli"), ("address", "hooli")])
        .await
        .assert_redirect_to("/hooli/dashboard");

    // One of the pool was claimed and given the user's address. Its database kept the name it was
    // built with, so nothing was created while the user waited.
    let hooli = Tenant::query().filter(Tenant::slug.eq("hooli")).first_or_fail().await?;
    let built = pool
        .iter()
        .find(|tenant| tenant.id == hooli.id)
        .expect("a pooled tenant");
    assert!(hooli.pending_since.is_none());
    assert_eq!(hooli.database, built.database);
    let database = hooli.database.clone().expect("a database name");

    app.get("/hooli/dashboard")
        .acting_as(&world.user)
        .await
        .assert_inertia()
        .equals("tenant.name", "Hooli")
        .has_count("projects", 0)
        .has_count("members", 1)
        .equals("members.0.role", "owner")
        .satisfies("database", move |name: String| name.ends_with(&database));

    // The other stays in the pool, and nobody can reach it.
    let waiting = Tenant::query()
        .filter(Tenant::pending_since.is_not_null())
        .get()
        .await?;
    assert_eq!(waiting.len(), 1);
    assert_ne!(waiting[0].id, hooli.id);
    assert!(waiting[0].database.is_some());

    Ok(())
}

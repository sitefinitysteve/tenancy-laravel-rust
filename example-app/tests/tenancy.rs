use app::models::{Project, Tenant};
use laravel::model::create;
use tenancy::testing::prelude::*;

#[laravel::test]
async fn tenants_only_see_their_own_projects(app: Application) -> laravel::Result<()> {
    let acme = create!(Tenant {
        slug: "acme",
        name: "Acme"
    })
    .await?;
    let globex = create!(Tenant {
        slug: "globex",
        name: "Globex"
    })
    .await?;
    acme.create_database().await?;
    globex.create_database().await?;

    acme.run(async { create!(Project { name: "Rocket" }).await }).await?;

    app.get("/projects")
        .for_tenant(&acme)
        .await
        .assert_ok()
        .assert_see("Rocket");
    app.get("/projects")
        .for_tenant(&globex)
        .await
        .assert_ok()
        .assert_dont_see("Rocket");

    Ok(())
}

#[laravel::test]
async fn projects_belong_to_tenants(app: Application) {
    app.get("/projects").await.assert_not_found();
}

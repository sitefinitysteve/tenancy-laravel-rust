mod common;

use common::{Project, tenant};
use laravel::model::create;
use tenancy::testing::prelude::*;

#[laravel::test(app = common::create)]
async fn a_request_runs_as_the_tenant_its_subdomain_names(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;
    globex
        .run(async { create!(Project { name: "Reactor" }).await })
        .await?;

    app.get("/whoami").await.assert_ok().assert_see("central");
    app.get("/whoami")
        .for_tenant(&acme)
        .await
        .assert_ok()
        .assert_see("acme");

    app.get("/projects")
        .for_tenant(&acme)
        .await
        .assert_ok()
        .assert_see("Rocket")
        .assert_dont_see("Reactor");
    app.get("/projects")
        .for_tenant(&globex)
        .await
        .assert_ok()
        .assert_see("Reactor")
        .assert_dont_see("Rocket");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn tenant_and_central_routes_stay_apart(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    app.get("/projects").await.assert_not_found();
    app.get("/pricing").await.assert_ok();
    app.get("/pricing")
        .for_tenant(&acme)
        .await
        .assert_not_found();

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_subdomain_that_isnt_a_tenant_reaches_nothing(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let host = format!(
        "nobody.{}",
        laravel::config().app.url.trim_start_matches("http://")
    );

    app.get("/whoami")
        .header("host", &host)
        .await
        .assert_not_found();
    app.get("/pricing")
        .header("host", &host)
        .await
        .assert_not_found();

    Ok(())
}

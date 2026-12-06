mod common;

use app::jobs::ExportProjects;
use common::{project, world};
use laravel::storage;
use tenancy::testing::prelude::*;

/// Jobs go to the database queue and wait for a worker, as in production, so the export runs
/// where a worker runs it: starting on the central database, with no request around it.
fn app_with_a_worker() -> Application {
    app::testing::configure()
        .with_env("QUEUE_CONNECTION", "database")
        .create()
}

#[laravel::test(app = app_with_a_worker)]
async fn an_export_runs_on_a_worker_as_the_tenant_that_asked_for_it(app: Application) -> laravel::Result<()> {
    let disk = storage::fake("local")?;
    let world = world().await?;
    project(&world.acme, &world.user, "Giant magnet, large").await?;

    // Each tenant's export has a path in that tenant's own folder.
    let acme = world.acme.run(async { ExportProjects::path() }).await;
    let globex = world.globex.run(async { ExportProjects::path() }).await;
    assert!(acme.starts_with("tenants/acme/"), "{acme}");
    assert_ne!(acme, globex);

    app.post("/acme/exports")
        .acting_as(&world.user)
        .from("/acme/dashboard")
        .await
        .assert_redirect_to("/acme/dashboard");
    disk.assert_missing(&acme).await;

    app.command("queue:work --stop-when-empty").await.assert_successful();

    disk.assert_contents(
        &acme,
        "id,name,added_by\n1,Rocket skates,Wile E. Coyote\n2,\"Giant magnet, large\",Wile E. Coyote\n",
    )
    .await;
    disk.assert_missing(&globex).await;
    disk.assert_missing("exports/projects.csv").await;

    Ok(())
}

#[laravel::test(app = app_with_a_worker)]
async fn an_export_is_only_handed_to_its_own_tenants_members(app: Application) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    let world = world().await?;
    app.post("/acme/exports").acting_as(&world.user).await;
    app.command("queue:work --stop-when-empty").await.assert_successful();

    app.get("/acme/exports/projects.csv")
        .acting_as(&world.user)
        .await
        .assert_ok()
        .assert_download("projects.csv")
        .assert_see("Rocket skates");

    // Globex hasn't exported anything, and its URL reads only Globex's folder.
    app.get("/globex/exports/projects.csv")
        .acting_as(&world.user)
        .await
        .assert_not_found();
    // Peter isn't one of Acme's.
    app.get("/acme/exports/projects.csv")
        .acting_as(&world.peter)
        .await
        .assert_not_found();

    Ok(())
}

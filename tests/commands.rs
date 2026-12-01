mod common;

use common::{Project, Tenant};
use laravel::model::create;
use tenancy::testing::prelude::*;

#[laravel::test(app = common::create)]
async fn tenants_are_listed_with_their_databases(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    create!(Tenant {
        slug: "acme",
        name: "Acme"
    })
    .await?;

    app.command("tenants:list")
        .await
        .assert_successful()
        .assert_output_contains("acme")
        .assert_output_contains("tenant_acme");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn every_tenant_is_migrated(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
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

    app.command("tenants:migrate")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: ran 1 migration(s).")
        .assert_error_output_contains("globex: ran 1 migration(s).");
    app.command("tenants:migrate --tenant acme")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: nothing to migrate.");

    assert_eq!(acme.run(async { Project::query().count().await }).await?, 0);
    assert_eq!(
        globex.run(async { Project::query().count().await }).await?,
        0
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenants_database_can_be_dropped(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;

    acme.drop_database().await?;
    acme.create_database().await?;

    assert_eq!(acme.run(async { Project::query().count().await }).await?, 0);

    Ok(())
}

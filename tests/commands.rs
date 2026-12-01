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
        .assert_output_contains("_acme");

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
        .assert_error_output_contains("acme: ran 3 migration(s).")
        .assert_error_output_contains("globex: ran 3 migration(s).");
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

#[laravel::test(app = common::create)]
async fn every_tenant_is_seeded(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    let globex = common::tenant("globex").await?;

    app.command("tenants:seed --tenant acme")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: seeded.");

    assert_eq!(acme.run(common::names()).await?, ["Welcome"]);
    assert!(globex.run(common::names()).await?.is_empty());
    assert!(common::names().await?.is_empty());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenants_database_is_rebuilt_and_seeded(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;

    app.command("tenants:migrate-fresh --seed")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: rebuilt, ran 3 migration(s).");

    assert_eq!(acme.run(common::names()).await?, ["Welcome"]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_migration_is_made_in_the_tenant_directory(
    app: Application,
) -> laravel::Result<()> {
    let directory = laravel::config()
        .app
        .base_path
        .join("database/migrations/tenant");

    app.command("make:tenant-migration create_invoices_table")
        .await
        .assert_successful();

    let made: Vec<_> = std::fs::read_dir(&directory)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    let contents = made
        .first()
        .map(std::fs::read_to_string)
        .transpose()?
        .unwrap_or_default();
    std::fs::remove_dir_all(laravel::config().app.base_path.join("database"))?;

    assert_eq!(made.len(), 1);
    assert!(
        made[0]
            .to_string_lossy()
            .ends_with("_create_invoices_table.rs")
    );
    assert!(contents.contains(".create(\"invoices\", |table| {"));

    Ok(())
}

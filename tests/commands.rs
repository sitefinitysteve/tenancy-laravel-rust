mod common;

use common::{Project, Tenant};
use laravel::model::{create, update};
use tenancy::HasPending as _;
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
        .assert_error_output_contains("acme: ran 5 migration(s).")
        .assert_error_output_contains("globex: ran 5 migration(s).");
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
async fn a_skipped_tenant_keeps_its_database(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    let globex = common::tenant("globex").await?;
    for tenant in [&acme, &globex] {
        tenant
            .run(async { create!(Project { name: "Rocket" }).await })
            .await?;
    }

    app.command("tenants:migrate-fresh --skip-tenant globex")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: rebuilt")
        .assert_error_output_missing("globex");

    assert_eq!(acme.run(async { Project::query().count().await }).await?, 0);
    assert_eq!(
        globex.run(async { Project::query().count().await }).await?,
        1
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn skipping_a_tenant_that_doesnt_exist_runs_nothing(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;

    // A typo must not leave the tenant it meant to protect in the run. Nor may a key in the
    // wrong case, which a database that compares without case would find, but not skip.
    for key in ["acmee", "ACME"] {
        app.command(&format!("tenants:migrate-fresh --skip-tenant {key}"))
            .await
            .assert_failed()
            .assert_error_output_contains(&format!("there's no tenant `{key}` to skip"));
    }
    // Naming the tenants to run for and the ones to skip at once is a mistake.
    app.command("tenants:migrate-fresh --tenant acme --skip-tenant acme")
        .await
        .assert_failed();

    assert_eq!(acme.run(async { Project::query().count().await }).await?, 1);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_goes_down_for_maintenance_and_comes_back_up(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    let globex = common::tenant("globex").await?;

    app.command("tenants:down --tenant acme")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: down.");
    app.get("/whoami")
        .for_tenant(&acme)
        .await
        .assert_service_unavailable();
    app.get("/whoami").for_tenant(&globex).await.assert_ok();

    app.command("tenants:up --tenant acme")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: up.");
    app.get("/whoami").for_tenant(&acme).await.assert_ok();

    Ok(())
}

#[laravel::test(app = common::create)]
async fn pending_tenants_are_kept_ready_and_cleared(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    common::tenant("acme").await?;

    app.command("tenants:pending-create --count 2")
        .await
        .assert_successful();
    app.command("tenants:pending-create --count 2")
        .await
        .assert_successful()
        .assert_error_output_contains("There are 2 pending tenants already.");
    let pending = Tenant::query()
        .filter(Tenant::name.eq("Pending"))
        .get()
        .await?;
    assert_eq!(pending.len(), 2);
    for tenant in &pending {
        // The database is built, and the tenant takes no requests while it waits.
        assert_eq!(
            tenant.run(async { Project::query().count().await }).await?,
            0
        );
        app.get("/whoami")
            .for_tenant(tenant)
            .await
            .assert_not_found();
    }

    // Two customers sign up at once, and each gets a tenant of their own.
    let (first, second) = futures_util::join!(Tenant::pull_pending(), Tenant::pull_pending());
    let (mut first, second) = (first?.expect("a tenant"), second?.expect("a tenant"));
    assert_ne!(first.slug, second.slug);
    assert!(Tenant::pull_pending().await?.is_none());
    // One is cleared again, as if its sign-up were abandoned, and the other is kept.
    update!(first { name: "Pending" }).await?;
    let claimed = second;

    app.command("tenants:pending-clear")
        .await
        .assert_successful()
        .assert_error_output_contains(&format!("{}: deleted.", first.slug));
    let mut left: Vec<String> = Tenant::query()
        .get()
        .await?
        .into_iter()
        .map(|tenant| tenant.slug)
        .collect();
    left.sort();
    assert_eq!(left, ["acme".to_owned(), claimed.slug.clone()]);

    Ok(())
}

/// Runs only on SQLite, which the dump in `tests/database/schema` is written for.
#[laravel::test]
async fn a_new_tenants_database_is_built_from_the_dump() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        return Ok(());
    }
    let app = common::create_from(
        common::configure().with_schema(laravel::db::schema!("tests/database/schema")),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = common::tenant("acme").await?;

        let built = acme
            .run(async {
                laravel::db::manager()
                    .default_connection()?
                    .query("SELECT count(*) FROM from_the_dump")
                    .select()
                    .await
            })
            .await;
        assert!(
            built.is_ok(),
            "the tenant's database wasn't built from the dump"
        );
        // The migrations the dump records don't run again, and the database works.
        assert_eq!(acme.migrate().await?, 0);
        assert_eq!(acme.run(async { Project::query().count().await }).await?, 0);

        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn tenants_databases_are_dropped_and_their_rows_kept(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    let globex = common::tenant("globex").await?;
    for tenant in [&acme, &globex] {
        tenant
            .run(async { create!(Project { name: "Rocket" }).await })
            .await?;
    }

    app.command("tenants:drop --skip-tenant globex")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: dropped.")
        .assert_error_output_missing("globex");

    // acme's database is gone with its data, and its row is still there to build it again.
    assert_eq!(Tenant::query().count().await?, 2);
    acme.create_database().await?;
    assert_eq!(acme.run(async { Project::query().count().await }).await?, 0);
    assert_eq!(
        globex.run(async { Project::query().count().await }).await?,
        1
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_pending_tenant_isnt_handed_out_before_its_database_is_built(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // The row exists, as it does while `tenants:pending-create` is still building the database.
    let pending = Tenant::create_pending().await?;

    assert!(Tenant::pull_pending().await?.is_none());

    pending.create_database().await?;
    let pulled = Tenant::pull_pending().await?.expect("a built tenant");
    assert_eq!(pulled.slug, pending.slug);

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
        .assert_error_output_contains("acme: rebuilt, ran 5 migration(s).");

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

#[laravel::test(app = common::create)]
async fn a_tenant_with_a_reserved_key_is_pointed_out(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // A tenant given its key before the key was reserved.
    create!(Tenant {
        slug: "status",
        name: "status"
    })
    .await?;

    app.command("tenants:list")
        .await
        .assert_successful()
        .assert_output_contains("status")
        .assert_error_output_contains("have reserved keys")
        .assert_error_output_contains("or header: status.");

    Ok(())
}

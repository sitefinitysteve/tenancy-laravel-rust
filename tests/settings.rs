//! Settings of each tenant's own.

mod common;

use common::{Tenant, tenant};
use laravel::db;
use laravel::model::create;
use tenancy::testing::prelude::*;

#[laravel::test(app = common::create)]
async fn each_tenant_has_settings_of_its_own(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;

    acme.settings().put("plan", "pro").await?;
    acme.settings().put("seats", 12).await?;
    globex.settings().put("plan", "free").await?;

    assert_eq!(
        acme.settings().get::<String>("plan").await?.as_deref(),
        Some("pro")
    );
    assert_eq!(acme.settings().get::<u32>("seats").await?, Some(12));
    assert_eq!(
        globex.settings().get::<String>("plan").await?.as_deref(),
        Some("free")
    );
    assert_eq!(globex.settings().get::<u32>("seats").await?, None);

    // A setting written again is replaced, even with the same value, and can be forgotten.
    acme.settings().put("plan", "pro").await?;
    acme.settings().put("plan", "enterprise").await?;
    assert_eq!(
        acme.settings().get::<String>("plan").await?.as_deref(),
        Some("enterprise")
    );
    assert!(acme.settings().forget("plan").await?);
    assert!(!acme.settings().forget("plan").await?);
    assert_eq!(acme.settings().get::<String>("plan").await?, None);
    assert_eq!(
        globex.settings().get::<String>("plan").await?.as_deref(),
        Some("free")
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn work_running_as_a_tenant_reads_its_own_settings(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    acme.settings().put("colour", "red").await?;
    globex.settings().put("colour", "blue").await?;

    let (red, blue) = futures_util::future::try_join(
        acme.run(async { tenancy::settings().get::<String>("colour").await }),
        globex.run(async { tenancy::settings().get::<String>("colour").await }),
    )
    .await?;
    assert_eq!(
        (red.as_deref(), blue.as_deref()),
        (Some("red"), Some("blue"))
    );

    // Written as the tenant, it's the tenant's.
    acme.run(async { tenancy::settings().put("colour", "green").await })
        .await?;
    assert_eq!(
        acme.settings().get::<String>("colour").await?.as_deref(),
        Some("green")
    );
    assert_eq!(
        globex.settings().get::<String>("colour").await?.as_deref(),
        Some("blue")
    );

    // Central work has no settings of a tenant's to read.
    let error = tenancy::settings()
        .get::<String>("colour")
        .await
        .expect_err("central work has no tenant settings");
    assert!(error.to_string().contains("centrally"), "{error}");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_later_tenant_given_a_deleted_tenants_key_never_sees_its_settings(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let first = tenant("acme").await?;
    first.settings().put("secret", "first's").await?;
    // A tenant whose settings outlive it, as when its row is deleted around the model, as a
    // bulk delete does.
    first.drop_database().await?;
    tenancy::central(async {
        Tenant::query()
            .filter(Tenant::id.eq(first.id))
            .delete()
            .await
    })
    .await?;

    let next = tenant("acme").await?;
    assert_eq!(next.settings().get::<String>("secret").await?, None);
    let leaked = next
        .run(async { tenancy::settings().get::<String>("secret").await })
        .await?;
    assert_eq!(leaked, None);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_given_a_deleted_tenants_primary_key_in_the_same_transaction_keeps_only_its_own_settings(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let first = tenant("acme").await?;
    first.settings().put("secret", "first's").await?;
    first.drop_database().await?;

    // Boxed, as a transaction is a deep future.
    let next = Box::pin(db::transaction(async |_| {
        let id = first.id;
        first.delete().await?;
        let next = create!(Tenant {
            id,
            slug: "next",
            name: "Next"
        })
        .await?;
        assert_eq!(next.id, id);
        assert_eq!(next.settings().get::<String>("secret").await?, None);
        next.settings().put("plan", "pro").await?;

        Ok(next)
    }))
    .await?;

    assert_eq!(next.settings().get::<String>("secret").await?, None);
    assert_eq!(
        next.settings().get::<String>("plan").await?.as_deref(),
        Some("pro")
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_deleted_tenants_settings_go_with_it(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let gone = create!(Tenant {
        slug: "gone",
        name: "Gone"
    })
    .await?;
    let kept = create!(Tenant {
        slug: "kept",
        name: "Kept"
    })
    .await?;
    gone.settings().put("plan", "pro").await?;
    kept.settings().put("plan", "pro").await?;

    let kept_handle = gone.settings();
    gone.delete().await?;

    // A handle kept from before can't put a setting back for the deleted tenant.
    let error = kept_handle
        .put("plan", "enterprise")
        .await
        .expect_err("the tenant is gone");
    assert!(format!("{error:#}").contains("deleted"), "{error:#}");

    let left =
        tenancy::central(async { laravel::db::table("tenant_settings").count().await }).await?;
    assert_eq!(left, 1);
    assert_eq!(
        kept.settings().get::<String>("plan").await?.as_deref(),
        Some("pro")
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn settings_need_turning_on_and_a_name(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    let error = acme.settings().put("", 1).await.expect_err("an empty name");
    assert!(
        error.to_string().contains("can't name a setting"),
        "{error}"
    );
    let error = acme
        .settings()
        .put(&"x".repeat(192), 1)
        .await
        .expect_err("a name too long");
    assert!(
        error.to_string().contains("can't name a setting"),
        "{error}"
    );

    Ok(())
}

#[laravel::test]
async fn settings_need_the_provider_to_turn_them_on() -> laravel::Result<()> {
    let app = common::create_from(common::configure_providing(common::bare_provider()));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;

        let error = acme
            .settings()
            .get::<String>("plan")
            .await
            .expect_err("not turned on");
        assert!(error.to_string().contains(".settings()"), "{error}");

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_setting_written_in_a_central_transaction_leaves_it_usable(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    tenancy::central(async {
        laravel::db::transaction(async |_| {
            acme.settings().put("plan", "pro").await?;
            acme.settings().put("plan", "pro").await?;
            acme.settings().put("plan", "enterprise").await?;
            // The transaction still takes queries.
            Tenant::query().count().await
        })
        .await
    })
    .await?;
    assert_eq!(
        acme.settings().get::<String>("plan").await?.as_deref(),
        Some("enterprise")
    );

    Ok(())
}

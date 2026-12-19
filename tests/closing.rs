//! Tenants that close at a set time, and `tenants:prune`, which deletes them once it comes.

mod common;

use common::{Project, Tenant, tenant};
use laravel::model::create;
use laravel::time::ToSpan;
use tenancy::testing::prelude::*;

async fn find(slug: &str) -> laravel::Result<Option<Tenant>> {
    Tenant::query().filter(Tenant::slug.eq(slug)).first().await
}

async fn projects(tenant: &Tenant) -> laravel::Result<Vec<String>> {
    let projects = tenant.run(async { Project::query().get().await }).await?;

    Ok(projects.into_iter().map(|project| project.name).collect())
}

#[laravel::test(app = common::create)]
async fn a_closed_tenant_is_deleted_with_its_database_once_its_time_comes(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    app.freeze_second();
    let mut acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    acme.run(async {
        create!(Project {
            name: "Acme's secret"
        })
        .await
    })
    .await?;
    acme.settings().put("plan", "pro").await?;

    let closes_at = acme.close_in(30.days()).await?;
    assert_eq!(acme.closes_at, Some(closes_at));
    assert_eq!(
        find("acme").await?.and_then(|acme| acme.closes_at),
        Some(closes_at)
    );

    // Until then, nothing is due, and the tenant works as before.
    app.command("tenants:prune")
        .await
        .assert_successful()
        .assert_error_output_contains("No tenant is due to close.");
    assert_eq!(projects(&acme).await?, ["Acme's secret"]);

    app.travel(31.days());
    app.command("tenants:prune --dry-run")
        .await
        .assert_successful()
        .assert_output_contains("acme closed at");
    assert!(find("acme").await?.is_some(), "a dry run deletes nothing");

    app.command("tenants:prune")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: deleted.");
    assert!(find("acme").await?.is_none());
    assert!(
        find("globex").await?.is_some(),
        "a tenant that isn't closing is kept"
    );

    // Its database went with it: a new tenant given the key starts empty, without the old
    // tenant's data or settings.
    let next = tenant("acme").await?;
    assert!(projects(&next).await?.is_empty());
    assert_eq!(next.settings().get::<String>("plan").await?, None);
    assert!(projects(&globex).await?.is_empty());

    // The model kept from before is of a tenant that's gone, so it can't be closed again, and
    // the new `acme` isn't closed in its place.
    let error = acme.close_in(1.day()).await.expect_err("it was deleted");
    assert!(error.to_string().contains("deleted"), "{error}");
    assert_eq!(find("acme").await?.and_then(|acme| acme.closes_at), None);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_reopened_tenant_is_kept(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let mut acme = tenant("acme").await?;

    acme.close_in(1.day()).await?;
    assert!(acme.reopen().await?);
    assert_eq!(acme.closes_at, None);
    assert!(!acme.reopen().await?, "it wasn't closing any more");

    app.travel(2.days());
    app.command("tenants:prune")
        .await
        .assert_successful()
        .assert_error_output_contains("No tenant is due to close.");
    assert!(find("acme").await?.is_some());

    // Closing again moves the time, and closing at the same time again is fine.
    let first = acme.close_in(10.days()).await?;
    let second = acme.close_in(20.days()).await?;
    assert!(second > first);
    app.freeze_second();
    let third = acme.close_in(20.days()).await?;
    assert_eq!(acme.close_in(20.days()).await?, third);
    assert_eq!(
        find("acme").await?.and_then(|acme| acme.closes_at),
        Some(third)
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_cant_close_in_the_past(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let mut acme = tenant("acme").await?;

    let error = acme.close_in((-1).days()).await.expect_err("refused");
    assert!(error.to_string().contains("in the past"), "{error}");
    assert_eq!(find("acme").await?.and_then(|acme| acme.closes_at), None);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn tenants_are_closed_and_reopened_from_the_console(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenant("acme").await?;
    tenant("globex").await?;

    app.command("tenants:close --tenant acme --in 7d")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: closes at");
    assert!(
        find("acme")
            .await?
            .and_then(|acme| acme.closes_at)
            .is_some()
    );
    assert!(
        find("globex")
            .await?
            .and_then(|globex| globex.closes_at)
            .is_none()
    );

    // A tenant has to be named: leaving it out never closes every tenant.
    app.command("tenants:close --in 7d")
        .await
        .assert_exit_code(2);
    app.command("tenants:close --tenant missing --in 7d")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("there's no tenant `missing`");

    app.command("tenants:reopen --tenant acme --tenant globex")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: reopened.")
        .assert_error_output_contains("globex: wasn't closing.");
    assert!(
        find("acme")
            .await?
            .and_then(|acme| acme.closes_at)
            .is_none()
    );

    Ok(())
}

#[laravel::test]
async fn closing_needs_the_provider_to_turn_it_on() -> laravel::Result<()> {
    let app = common::create_from(common::configure_providing(common::bare_provider()));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let mut acme = tenant("acme").await?;

        let error = acme.close_in(1.day()).await.expect_err("not turned on");
        assert!(
            error
                .to_string()
                .contains(".closing_tenants(Tenant::closes_at)"),
            "{error}"
        );
        app.command("tenants:prune")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains(".closing_tenants(Tenant::closes_at)");

        Ok(())
    })
    .await
}

/// Fails once the closed tenant `doomed` is deleted, as an application's own listener might.
async fn refuse_doomed_deletion(
    event: laravel::event::Event<laravel::model::Deleted<Tenant>>,
) -> laravel::Result<()> {
    if event.model.slug == "doomed" {
        return Err(laravel::Error::msg("the deletion listener failed"));
    }

    Ok(())
}

fn failing_deletions() -> Application {
    common::create_from(common::configure().with_events(|events, _| {
        events.listen(refuse_doomed_deletion);
    }))
}

#[laravel::test(app = failing_deletions)]
async fn prune_drops_the_database_even_when_a_deletion_listener_fails(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    app.freeze_second();
    let mut doomed = tenant("doomed").await?;
    doomed
        .run(async {
            create!(Project {
                name: "Doomed's secret"
            })
            .await
        })
        .await?;
    doomed.close_in(1.day()).await?;
    app.travel(2.days());

    // The row is deleted and committed before the listener fails, so the database goes too:
    // nothing would find it again to drop it later.
    app.command("tenants:prune")
        .await
        .assert_error_output_contains("a listener of its deletion failed");
    assert!(find("doomed").await?.is_none());
    let next = tenant("doomed").await?;
    assert!(projects(&next).await?.is_empty());

    Ok(())
}

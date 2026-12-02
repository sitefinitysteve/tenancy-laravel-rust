mod common;

use common::{Project, Tenant, tenant};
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

#[laravel::test(app = common::create)]
async fn a_tenant_answers_at_a_domain_of_its_own(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenant("acme").await?;

    app.get("/whoami")
        .header("host", "acme.test")
        .await
        .assert_ok()
        .assert_see("acme");
    // A host that's nobody's reaches nothing. It never falls through to the central application,
    // in a group or out of one.
    for route in ["/whoami", "/ungrouped", "/pricing"] {
        app.get(route)
            .header("host", "nobody.test")
            .await
            .assert_not_found();
    }

    Ok(())
}

#[laravel::test]
async fn a_header_names_the_tenant_when_one_is_configured() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_HEADER", "X-Tenant")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        tenant("acme").await?;

        app.get("/api/whoami")
            .header("x-tenant", "acme")
            .await
            .assert_ok()
            .assert_see("acme");
        app.get("/api/whoami")
            .header("x-tenant", "nobody")
            .await
            .assert_not_found();
        app.get("/api/whoami")
            .await
            .assert_ok()
            .assert_see("central");
        // On a `web` route, where a browser's session comes along, a header names nobody.
        app.get("/whoami")
            .header("x-tenant", "acme")
            .await
            .assert_ok()
            .assert_see("central");

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_header_is_ignored_unless_one_is_configured(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenant("acme").await?;

    app.get("/api/whoami")
        .header("x-tenant", "acme")
        .await
        .assert_ok()
        .assert_see("central");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_streamed_response_reads_the_tenants_database(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;

    app.get("/projects.json")
        .for_tenant(&acme)
        .await
        .assert_ok()
        .assert_see("Rocket");
    app.get("/projects.txt")
        .for_tenant(&acme)
        .await
        .assert_ok()
        .assert_see("Rocket")
        .assert_see("as acme");

    Ok(())
}

#[laravel::test]
async fn the_database_cache_keeps_each_tenants_values_apart() -> laravel::Result<()> {
    let app = common::configure_with([("CACHE_STORE", "database")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        app.get("/visits")
            .for_tenant(&acme)
            .await
            .assert_ok()
            .assert_see("1");
        app.get("/visits")
            .for_tenant(&acme)
            .await
            .assert_ok()
            .assert_see("2");
        app.get("/visits")
            .for_tenant(&globex)
            .await
            .assert_ok()
            .assert_see("1");

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_cache_key_names_the_tenant(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    assert_eq!(tenancy::cache::key("report"), "report");
    assert_eq!(
        acme.run(async { tenancy::cache::key("report") }).await,
        "tenant:acme:report"
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_path_names_the_tenant(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenant("acme").await?;

    app.get("/acme/dashboard")
        .await
        .assert_ok()
        .assert_see("acme");
    app.get("/nobody/dashboard").await.assert_not_found();

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_knows_its_urls_and_its_files(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let central = laravel::config().app.url.clone();
    let (scheme, host) = central.split_once("://").expect("APP_URL has a scheme");

    assert_eq!(
        acme.url("/invoices/42"),
        format!("{scheme}://acme.{host}/invoices/42")
    );

    assert_eq!(tenancy::storage::path("logo.png"), "logo.png");
    assert_eq!(
        acme.run(async { tenancy::storage::path("/logo.png") })
            .await,
        "tenants/acme/logo.png"
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_thats_down_or_pending_takes_no_requests(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let down = create!(Tenant {
        slug: "acme",
        name: "Down"
    })
    .await?;
    let pending = create!(Tenant {
        slug: "globex",
        name: "Pending"
    })
    .await?;
    down.create_database().await?;
    pending.create_database().await?;

    app.get("/whoami")
        .for_tenant(&down)
        .await
        .assert_status(503);
    app.get("/whoami")
        .for_tenant(&pending)
        .await
        .assert_not_found();
    app.get("/acme/dashboard").await.assert_status(503);
    app.get("/whoami")
        .header("host", "acme.test")
        .await
        .assert_status(503);

    // Their jobs and your commands still reach them.
    assert_eq!(down.run(async { Project::query().count().await }).await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn an_impersonation_token_signs_in_once_at_its_own_tenant(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    for (tenant, email) in [(&acme, "alice@acme.test"), (&globex, "bob@globex.test")] {
        tenant
            .run(async {
                create!(common::User {
                    name: "User",
                    email: email,
                    password: "secret"
                })
                .await
            })
            .await?;
    }

    // A token made for `acme` is refused at `globex`, and is spent by the attempt.
    let stolen = tenancy::impersonation::token(&acme, 1, "/dashboard").await?;
    app.get(format!("/impersonate/{stolen}"))
        .for_tenant(&globex)
        .await
        .assert_forbidden();
    app.get(format!("/impersonate/{stolen}"))
        .for_tenant(&acme)
        .await
        .assert_forbidden();

    let token = tenancy::impersonation::token(&acme, 1, "/dashboard").await?;
    let signed_in = app
        .get(format!("/impersonate/{token}"))
        .for_tenant(&acme)
        .await;
    signed_in.assert_ok().assert_see("/dashboard");
    app.get("/me")
        .with_cookies_from(&signed_in)
        .for_tenant(&acme)
        .await
        .assert_see("alice@acme.test");

    // It works once.
    app.get(format!("/impersonate/{token}"))
        .for_tenant(&acme)
        .await
        .assert_forbidden();
    app.get("/impersonate/nonsense")
        .for_tenant(&acme)
        .await
        .assert_forbidden();

    Ok(())
}

#[laravel::test]
async fn a_requests_tenant_can_be_remembered_for_a_while() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_CACHE_SECONDS", "60")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        app.get("/whoami").for_tenant(&acme).await.assert_ok();

        // Both rows go. Only the tenant a request named lately is still answered for.
        Tenant::query().delete().await?;

        app.get("/projects").for_tenant(&acme).await.assert_ok();
        app.get("/projects")
            .for_tenant(&globex)
            .await
            .assert_not_found();

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_throttle_counts_each_tenants_requests_apart() -> laravel::Result<()> {
    // The store every tenant shares, where a count under a user's ID alone would be shared too.
    let app = common::configure_with([("CACHE_STORE", "memory")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        // Two requests a minute. The same client spends `acme`'s, and `globex`'s are untouched.
        for _ in 0..2 {
            app.get("/throttled").for_tenant(&acme).await.assert_ok();
        }
        app.get("/throttled")
            .for_tenant(&acme)
            .await
            .assert_status(429);
        app.get("/throttled").for_tenant(&globex).await.assert_ok();

        // Laravel's own throttle, for contrast, counts the two tenants together.
        for _ in 0..2 {
            app.get("/throttled-together")
                .for_tenant(&acme)
                .await
                .assert_ok();
        }
        app.get("/throttled-together")
            .for_tenant(&globex)
            .await
            .assert_status(429);

        Ok(())
    })
    .await
}

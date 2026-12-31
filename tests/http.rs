mod common;

use common::{Project, Tenant, tenant};
use futures_util::FutureExt;
use laravel::model::{create, update};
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

#[laravel::test]
async fn the_origin_names_the_tenant_when_turned_on() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_ORIGIN", "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        tenant("acme").await?;
        // Only so that a user name in front of its host would reach a tenant if it were followed.
        tenant("globex").await?;
        let central = laravel::config()
            .app
            .url
            .trim_start_matches("http://")
            .to_owned();

        // A domain of the tenant's own, and its subdomain, with or without a port.
        for origin in [
            "https://acme.test".to_owned(),
            "https://ACME.test:8443".to_owned(),
            format!("http://acme.{central}"),
        ] {
            app.get("/api/whoami")
                .header("origin", &origin)
                .await
                .assert_ok()
                .assert_see("acme");
        }
        // An origin that's nobody's reaches nothing.
        app.get("/api/whoami")
            .header("origin", "https://nobody.test")
            .await
            .assert_not_found();
        // A central origin, an opaque one, and none at all run centrally.
        for origin in [format!("http://{central}"), "null".to_owned()] {
            app.get("/api/whoami")
                .header("origin", &origin)
                .await
                .assert_ok()
                .assert_see("central");
        }
        app.get("/api/whoami")
            .await
            .assert_ok()
            .assert_see("central");
        // On a `web` route, where a browser's session comes along, the origin names nobody.
        app.get("/whoami")
            .header("origin", "https://acme.test")
            .await
            .assert_ok()
            .assert_see("central");
        // A trailing dot names the same host.
        app.get("/api/whoami")
            .header("origin", "https://acme.test.")
            .await
            .assert_ok()
            .assert_see("acme");
        // Anything a browser wouldn't send isn't guessed at: no scheme, a path, or a user name
        // in front of another host.
        for origin in [
            "acme.test",
            "https://acme.test/projects",
            "https://acme.test@globex.test",
            "https://acme.test:port",
            "https://acme.test:",
            "https://.",
        ] {
            app.get("/api/whoami")
                .header("origin", origin)
                .await
                .assert_not_found();
        }
        // The response depends on the origin, so a cache in front of the application must
        // keep one for each.
        app.get("/api/whoami")
            .header("origin", "https://acme.test")
            .await
            .assert_header("vary", "Origin");
        // A `404` depends on it as much, and a cache must not give one origin's to another.
        app.get("/api/whoami")
            .header("origin", "https://nobody.test")
            .await
            .assert_not_found()
            .assert_header("vary", "Origin");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_header_and_an_origin_must_name_the_same_tenant() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_HEADER", "X-Tenant"), ("TENANCY_ORIGIN", "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        tenant("acme").await?;
        tenant("globex").await?;

        app.get("/api/whoami")
            .header("origin", "https://acme.test")
            .header("x-tenant", "acme")
            .await
            .assert_ok()
            .assert_see("acme");
        // A page on globex's domain can't act for acme by setting the header.
        app.get("/api/whoami")
            .header("origin", "https://globex.test")
            .header("x-tenant", "acme")
            .await
            .assert_not_found();
        // Nor can a page that's nobody's.
        app.get("/api/whoami")
            .header("origin", "https://nobody.test")
            .header("x-tenant", "acme")
            .await
            .assert_not_found()
            .assert_header("vary", "X-Tenant, Origin");

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn the_origin_is_ignored_unless_turned_on(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenant("acme").await?;

    app.get("/api/whoami")
        .header("origin", "https://acme.test")
        .await
        .assert_ok()
        .assert_see("central");

    Ok(())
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
    assert_eq!(tenancy::redis::key("visits"), "visits");
    assert_eq!(
        acme.run(async { tenancy::redis::key("visits") }).await,
        format!("tenant:acme:{}:visits", acme.id)
    );
    assert_eq!(
        acme.run(async { tenancy::cache::key("report") }).await,
        format!("tenant:acme:{}:report", acme.id)
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_broadcast_channel_names_the_tenant(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    assert_eq!(tenancy::broadcast::channel("orders"), "orders");
    assert_eq!(tenancy::broadcast::prefix(), "");
    assert_eq!(
        acme.run(async { tenancy::broadcast::channel("orders.42") })
            .await,
        format!("acme@{}.orders.42", acme.id)
    );
    assert_eq!(
        acme.run(async { format!("{}orders", tenancy::broadcast::prefix()) })
            .await,
        acme.run(async { tenancy::broadcast::channel("orders") })
            .await
    );

    Ok(())
}

#[laravel::test]
async fn a_tenants_channel_can_be_joined_only_from_that_tenant() -> laravel::Result<()> {
    let app = common::configure_with([
        ("BROADCAST_CONNECTION", "reverb"),
        ("REVERB_APP_ID", "1"),
        ("REVERB_APP_KEY", "key"),
        ("REVERB_APP_SECRET", "secret"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let join = |channel: &str| {
            app.post("/broadcasting/auth")
                .header("sec-fetch-site", "same-origin")
                .form([("socket_id", "1234.5678"), ("channel_name", channel)])
        };

        let acme_orders = format!("private-acme@{}.orders", acme.id);
        join(&acme_orders).for_tenant(&acme).await.assert_ok();
        // Another tenant's channel, from acme's domain.
        join(&format!("private-globex@{}.orders", globex.id))
            .for_tenant(&acme)
            .await
            .assert_forbidden();
        // A tenant's channel named by its key alone, as a deleted tenant with the key had it too.
        join("private-acme.orders")
            .for_tenant(&acme)
            .await
            .assert_forbidden();
        // A tenant's channel, from a central domain.
        join(&acme_orders).await.assert_forbidden();
        // A handler whose pattern has no tenant to check.
        join("private-orders")
            .for_tenant(&acme)
            .await
            .assert_server_error();

        Ok(())
    })
    .await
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
        format!("tenants/acme/{}/logo.png", acme.id)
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

/// Puts `tenant` down until `span` from now.
async fn down_for(
    tenant: &mut Tenant,
    span: impl Into<laravel::time::ZonedDateTimeArithmetic>,
) -> laravel::Result<()> {
    let until = laravel::now().checked_add(span)?.timestamp();

    update!(tenant {
        name: format!("Down until {until}")
    })
    .await
}

/// The seconds a response says to wait.
fn retry_after(response: &laravel::testing::TestResponse) -> i64 {
    response
        .header("retry-after")
        .expect("a `Retry-After` header")
        .parse()
        .expect("whole seconds")
}

#[laravel::test]
async fn a_down_tenant_says_when_to_retry_only_on_its_own_responses() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_HEADER", "X-Tenant")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let mut acme = tenant("acme").await?;
        let mut globex = tenant("globex").await?;
        let mut initech = tenant("initech").await?;
        down_for(&mut acme, 10.minutes()).await?;
        down_for(&mut globex, 2.hours()).await?;
        update!(initech { name: "Down" }).await?;
        let open = tenant("umbrella").await?;

        // However the request names its tenant, it's told about that one.
        for (slug, longest) in [("acme", 600), ("globex", 7200)] {
            let named = [
                app.get("/whoami")
                    .header("host", format!("{slug}.test"))
                    .await,
                app.get(format!("/{slug}/dashboard")).await,
                app.get("/api/whoami").header("x-tenant", slug).await,
            ];
            for response in &named {
                response.assert_status(503);
                let seconds = retry_after(response);
                assert!(
                    (longest - 60..=longest).contains(&seconds),
                    "{slug}: {seconds}"
                );
            }
            named[2].assert_header("vary", "X-Tenant");
        }
        let subdomain = app.get("/whoami").for_tenant(&acme).await;
        subdomain.assert_status(503);
        assert!(retry_after(&subdomain) <= 600);

        // A tenant that's down with no end in sight, one that's up, one that isn't there, and the
        // central application say nothing.
        app.get("/whoami")
            .for_tenant(&initech)
            .await
            .assert_status(503)
            .assert_header_missing("retry-after");
        app.get("/whoami")
            .for_tenant(&open)
            .await
            .assert_ok()
            .assert_header_missing("retry-after");
        app.get("/whoami")
            .header("host", "nobody.test")
            .await
            .assert_not_found()
            .assert_header_missing("retry-after");
        app.get("/whoami")
            .await
            .assert_ok()
            .assert_see("central")
            .assert_header_missing("retry-after");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_retry_hint_counts_down_and_never_brings_a_tenant_back_up() -> laravel::Result<()> {
    // A server that remembers its lookups still counts from now, not from when it looked.
    let app = common::configure_with([("TENANCY_LOOKUP_CACHE", "3600")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let mut acme = tenant("acme").await?;
        down_for(&mut acme, 10.minutes()).await?;

        let first = app.get("/whoami").for_tenant(&acme).await;
        first.assert_status(503);
        app.travel(5.minutes());
        let later = app.get("/whoami").for_tenant(&acme).await;
        later.assert_status(503);
        assert!(retry_after(&first) - retry_after(&later) >= 299);
        app.travel(6.minutes());
        app.get("/whoami")
            .for_tenant(&acme)
            .await
            .assert_status(503)
            .assert_header_missing("retry-after");

        // Up again, the time it was expected back isn't mentioned.
        let mut globex = tenant("globex").await?;
        down_for(&mut globex, 10.minutes()).await?;
        update!(globex { name: "Up" }).await?;
        app.get("/whoami")
            .for_tenant(&globex)
            .await
            .assert_ok()
            .assert_header_missing("retry-after");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_request_for_two_tenants_isnt_told_when_the_other_is_back() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_HEADER", "X-Tenant"), ("TENANCY_ORIGIN", "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        tenant("acme").await?;
        let mut globex = tenant("globex").await?;
        down_for(&mut globex, 10.minutes()).await?;

        app.get("/api/whoami")
            .header("origin", "https://globex.test")
            .await
            .assert_status(503)
            .assert_header_present("retry-after");
        app.get("/api/whoami")
            .header("origin", "https://globex.test")
            .header("x-tenant", "acme")
            .await
            .assert_status(503)
            .assert_header_missing("retry-after");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_error_about_a_down_tenant_carries_no_hint_into_other_work() -> laravel::Result<()> {
    let app = common::create_from(
        common::configure_providing(common::provider().public_slugs("sites"))
            .with_env("TENANCY_CENTRAL_DOMAINS", "example.com"),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let mut acme = tenant("acme").await?;
        acme.set_public_slug("north").await?;
        down_for(&mut acme, 10.minutes()).await?;

        app.get("/whoami")
            .header("host", "north.sites.example.com")
            .await
            .assert_status(503)
            .assert_header_present("retry-after");
        // A central page that builds the tenant's link gets the same error, and returns it. The
        // central application isn't the one that's down.
        app.get("/central/links/acme")
            .header("host", "example.com")
            .await
            .assert_status(503)
            .assert_header_missing("retry-after");

        Ok(())
    })
    .await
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

    // It expires after a minute, by Laravel's clock.
    let expired = tenancy::impersonation::token(&acme, 1, "/dashboard").await?;
    app.travel(2.minutes());
    app.get(format!("/impersonate/{expired}"))
        .for_tenant(&acme)
        .await
        .assert_forbidden();

    Ok(())
}

#[laravel::test(app = common::create)]
async fn an_impersonation_token_says_who_is_impersonating(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    acme.run(async {
        create!(common::User {
            name: "User",
            email: "alice@acme.test",
            password: "secret"
        })
        .await
    })
    .await?;

    let by = tenancy::impersonation::token(&acme, 1, "/dashboard")
        .impersonator(7)
        .await?;
    app.get(format!("/impersonate/{by}"))
        .for_tenant(&acme)
        .await
        .assert_ok()
        .assert_see("/dashboard by Some(7)");
    let plain = tenancy::impersonation::token(&acme, 1, "/dashboard").await?;
    app.get(format!("/impersonate/{plain}"))
        .for_tenant(&acme)
        .await
        .assert_ok()
        .assert_see("/dashboard by None");

    // A table of tokens made before it had the impersonator's column still makes and redeems
    // the tokens it can hold, and says what's missing for the rest.
    laravel::db::manager()
        .default_connection()?
        .query("ALTER TABLE tenant_impersonation_tokens DROP COLUMN impersonator_id")
        .statement()
        .await?;
    let old = tenancy::impersonation::token(&acme, 1, "/dashboard").await?;
    app.get(format!("/impersonate/{old}"))
        .for_tenant(&acme)
        .await
        .assert_ok()
        .assert_see("/dashboard by None");
    let error = tenancy::impersonation::token(&acme, 1, "/dashboard")
        .impersonator(7)
        .await
        .expect_err("there's nowhere to keep the impersonator");
    assert!(
        format!("{error:#}").contains("impersonator_id"),
        "{error:#}"
    );

    // The migration the upgrade guide gives adds the column back, and does nothing on a table
    // that has it, as one `table!` made from scratch does.
    for _ in 0..2 {
        add_impersonator_id().await?;
    }
    let by = tenancy::impersonation::token(&acme, 1, "/dashboard")
        .impersonator(7)
        .await?;
    app.get(format!("/impersonate/{by}"))
        .for_tenant(&acme)
        .await
        .assert_ok()
        .assert_see("/dashboard by Some(7)");

    Ok(())
}

async fn alice_at(tenant: &Tenant) -> laravel::Result<()> {
    tenant
        .run(async {
            create!(common::User {
                name: "User",
                email: "alice@acme.test",
                password: "secret"
            })
            .await
        })
        .await
        .map(drop)
}

/// The path of a URL, for a test request.
fn path_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);

    &rest[rest.find('/').expect("a path")..]
}

#[laravel::test(app = common::create)]
async fn a_sign_in_link_from_central_signs_in_at_the_tenants_domain(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    alice_at(&acme).await?;

    let url = tenancy::impersonation::url::<common::User>(&acme, 1, "/dashboard")
        .impersonator(7)
        .await?;
    assert!(
        url.starts_with(acme.url("/").trim_end_matches('/')),
        "{url}"
    );
    let signed_in = app.get(path_of(&url)).for_tenant(&acme).await;
    signed_in.assert_redirect_to("/dashboard");
    // The token is in the URL, so the response isn't kept, and the next page isn't told it.
    assert_eq!(signed_in.header("cache-control"), Some("no-store"));
    assert_eq!(signed_in.header("referrer-policy"), Some("no-referrer"));
    app.get("/me")
        .with_cookies_from(&signed_in)
        .for_tenant(&acme)
        .await
        .assert_see("alice@acme.test");
    app.get("/impersonator")
        .with_cookies_from(&signed_in)
        .for_tenant(&acme)
        .await
        .assert_see("Some(7)");

    // Signed in as someone else another way, the session's impersonator isn't theirs.
    acme.run(async {
        create!(common::User {
            name: "Bob",
            email: "bob@acme.test",
            password: "secret"
        })
        .await
    })
    .await?;
    let bob = app
        .get("/login/2")
        .with_cookies_from(&signed_in)
        .for_tenant(&acme)
        .await;
    bob.assert_see("bob@acme.test");
    app.get("/impersonator")
        .with_cookies_from(&bob)
        .for_tenant(&acme)
        .await
        .assert_see("None");

    // Signed in again without an impersonator, the session no longer names one.
    let url = tenancy::impersonation::url::<common::User>(&acme, 1, "/dashboard").await?;
    let again = app
        .get(path_of(&url))
        .with_cookies_from(&signed_in)
        .for_tenant(&acme)
        .await;
    app.get("/impersonator")
        .with_cookies_from(&again)
        .for_tenant(&acme)
        .await
        .assert_see("None");

    // A token for a user the tenant doesn't have signs nobody in.
    let url = tenancy::impersonation::url::<common::User>(&acme, 99, "/dashboard").await?;
    app.get(path_of(&url))
        .for_tenant(&acme)
        .await
        .assert_forbidden();

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_table_of_impersonation_tokens_signs_nobody_in(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    alice_at(&acme).await?;

    let token = tenancy::impersonation::token(&acme, 1, "/dashboard").await?;
    let rows = laravel::db::table("tenant_impersonation_tokens")
        .into_query()
        .select()
        .await?;
    let stored: String = rows.first().expect("a token").try_get("token")?;
    assert_ne!(stored, token);
    // What's kept doesn't work as a token.
    app.get(format!("/impersonate/{stored}"))
        .for_tenant(&acme)
        .await
        .assert_forbidden();
    app.get(format!("/impersonate/{token}"))
        .for_tenant(&acme)
        .await
        .assert_ok();

    Ok(())
}

#[laravel::test(app = common::create)]
async fn an_impersonation_token_only_sends_its_bearer_to_a_path_on_the_tenants_domain(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    for elsewhere in [
        "https://evil.test/",
        "//evil.test/",
        "/\\evil.test",
        "dashboard",
        "/a\nb",
    ] {
        let error = tenancy::impersonation::token(&acme, 1, elsewhere)
            .await
            .expect_err(elsewhere);
        assert!(
            error.to_string().contains("a path on the tenant's domain"),
            "{error}"
        );
    }
    tenancy::impersonation::token(&acme, 1, "/dashboard?tab=1").await?;

    Ok(())
}

/// The migration the upgrade guide gives for a table of impersonation tokens made before 0.16.
async fn add_impersonator_id() -> laravel::Result<()> {
    let connection = laravel::db::manager().default_connection()?;
    if connection
        .schema()
        .has_column("tenant_impersonation_tokens", "impersonator_id")
        .await?
    {
        return Ok(());
    }

    connection
        .schema()
        .alter("tenant_impersonation_tokens", |table| {
            table.string("impersonator_id").length(191).nullable();
        })
        .await
}

#[laravel::test]
async fn a_requests_tenant_can_be_remembered_for_a_while() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_LOOKUP_CACHE", "60")]);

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
async fn expired_lookups_stop_answering_even_without_another_insertion() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_LOOKUP_CACHE", "1")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        app.get("/whoami")
            .for_tenant(&acme)
            .await
            .assert_ok()
            .assert_see("acme");
        app.get("/whoami")
            .header("host", "acme.test")
            .await
            .assert_ok()
            .assert_see("acme");

        // A change in another process wouldn't invalidate this process's cached entries.
        Tenant::query().delete().await?;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        app.get("/whoami")
            .for_tenant(&acme)
            .await
            .assert_not_found();
        app.get("/whoami")
            .header("host", "acme.test")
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

        // Changing addresses inside the same IPv6 /64 doesn't start another allowance.
        let address =
            |network, host| std::net::Ipv6Addr::new(0x2001, 0xdb8, 0, network, 0, 0, 0, host);
        for host in [1, 2] {
            app.get("/throttled")
                .with_ip(address(1, host))
                .for_tenant(&acme)
                .await
                .assert_ok();
        }
        app.get("/throttled")
            .with_ip(address(1, 3))
            .for_tenant(&acme)
            .await
            .assert_status(429);
        app.get("/throttled")
            .with_ip(address(1, 3))
            .for_tenant(&globex)
            .await
            .assert_ok();
        app.get("/throttled")
            .with_ip(address(2, 1))
            .for_tenant(&acme)
            .await
            .assert_ok();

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

#[laravel::test]
async fn a_rate_limit_keyed_with_the_tenants_cache_key_counts_each_tenant_apart()
-> laravel::Result<()> {
    use laravel::rate_limit::{self, Limit};

    // The store every tenant shares, where a key of the user's ID alone would be one count.
    let app = common::configure_with([("CACHE_STORE", "memory")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let attempt = || async {
            let key = tenancy::cache::key("login:1");

            Ok::<_, laravel::Error>(
                rate_limit::attempt(&key, Limit::per_minute(1))
                    .await?
                    .is_ok(),
            )
        };

        // User 1 spends `acme`'s only attempt, and `globex`'s user 1 still has theirs.
        assert!(acme.run(attempt()).await?);
        assert!(!acme.run(attempt()).await?);
        assert!(globex.run(attempt()).await?);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_subdomain_of_a_central_domain_inside_another_names_its_tenant() -> laravel::Result<()> {
    // Whichever order the central domains are listed in, a host is under the longest it ends with.
    for domains in ["example.com,app.example.com", "app.example.com,example.com"] {
        let app = common::configure_with([("TENANCY_CENTRAL_DOMAINS", domains)]);

        app.scope(async || {
            app.command("migrate --force").await.assert_successful();
            tenant("acme").await?;

            app.get("/whoami")
                .header("host", "acme.app.example.com")
                .await
                .assert_ok()
                .assert_see("acme");
            app.get("/whoami")
                .header("host", "app.example.com")
                .await
                .assert_ok()
                .assert_see("central");

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

#[laravel::test]
async fn the_reserved_keys_can_be_added_to_or_freed() -> laravel::Result<()> {
    let app = common::configure_with([
        ("TENANCY_RESERVED_KEYS", "shop, Blog"),
        (
            "TENANCY_CENTRAL_DOMAINS",
            "example.com,partners.example.com",
        ),
    ]);

    app.scope(async || {
        assert!(tenancy::is_reserved("shop"));
        assert!(tenancy::is_reserved("blog"));
        // Naming keys of your own keeps the built-in ones.
        assert!(tenancy::is_reserved("www"));
        assert!(tenancy::is_reserved("PARTNERS"));

        Ok::<_, laravel::Error>(())
    })
    .await?;

    // A host isn't a key, so it would reserve nothing, and the application won't start.
    let app = common::configure_with([("TENANCY_RESERVED_KEYS", "www.example.com")]);
    let booted = std::panic::AssertUnwindSafe(app.scope(async || {}))
        .catch_unwind()
        .await;
    assert!(booted.is_err());

    // A built-in key is freed in code.
    let builder = common::configure().with_config(|config, _| {
        config
            .section_mut::<tenancy::TenancyConfig>()
            .reserved_keys
            .retain(|key| key != "www");
    });
    let app = common::create_from(builder);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        assert!(!tenancy::is_reserved("www"));
        assert!(tenancy::is_reserved("api"));
        let www = tenant("www").await?;
        app.get("/whoami")
            .for_tenant(&www)
            .await
            .assert_ok()
            .assert_see("www");

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_sign_up_form_can_check_a_key() -> laravel::Result<()> {
    use laravel::validation::{Validate, ValidationError};

    #[derive(Validate)]
    struct SignUp {
        #[validate(required, tenancy::validation::TenantKey)]
        slug: String,
    }

    let invalid = async |slug: &str| {
        let checked = SignUp {
            slug: slug.to_owned(),
        }
        .validate()
        .await;

        matches!(checked, Err(ValidationError::Invalid(_)))
    };

    assert!(!invalid("acme").await);
    assert!(invalid("www").await);
    assert!(invalid("Acme").await);
    assert!(invalid("acme.example").await);

    Ok(())
}

#[laravel::test]
async fn a_lookup_that_finishes_after_its_tenant_is_deleted_isnt_remembered() -> laravel::Result<()>
{
    let app = common::configure_with([("TENANCY_LOOKUP_CACHE", "60")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;

        // A request has read `acme` from the central database, and is still on its way when the
        // tenant is deleted.
        let (reached, release) = common::hold_next_lookup();
        let request = app.get("/whoami").header("host", "acme.test");
        let deleted = async {
            let _ = reached.await;
            acme.drop_database().await?;
            Tenant::query().delete().await?;
            let _ = release.send(());

            Ok::<_, laravel::Error>(())
        };
        let (_, deleted) = futures_util::join!(request.into_future(), deleted);
        deleted?;

        // The next request isn't answered from what that lookup found.
        app.get("/whoami")
            .header("host", "acme.test")
            .await
            .assert_not_found();

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn only_a_tenants_own_users_can_be_impersonated(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    // A central user's key, signed in at the tenant, would be whoever has that key there.
    let error = tenancy::impersonation::url::<common::CentralUser>(&acme, 1, "/dashboard")
        .await
        .expect_err("a central user isn't the tenant's");
    assert!(format!("{error:#}").contains("`central`"), "{error:#}");

    Ok(())
}

/// The impersonation sign-ins listeners were told about, as
/// `tenant-key:tenant-id:user:impersonator:tenant-the-listener-ran-as`.
static SIGNED_IN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn signed_in_at(key: &str) -> Vec<String> {
    SIGNED_IN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|line| line.split(':').next() == Some(key))
        .cloned()
        .collect()
}

/// Records each sign-in, and fails for the tenant `sign-in-failing` once it has.
async fn record_sign_in(
    event: laravel::event::Event<tenancy::events::ImpersonationSignedIn>,
) -> laravel::Result<()> {
    SIGNED_IN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(format!(
            "{}:{}:{}:{:?}:{:?}",
            event.tenant_key(),
            event.tenant_id(),
            event.user_id(),
            event.impersonator_id(),
            tenancy::key()
        ));
    if event.tenant_key() == "sign-in-failing" {
        return Err(laravel::Error::msg("the audit log is down"));
    }

    Ok(())
}

fn recording_sign_ins() -> Application {
    common::create_from(common::configure().with_events(|events, _| {
        events.listen(record_sign_in);
    }))
}

#[laravel::test(app = recording_sign_ins)]
async fn only_a_successful_impersonation_sign_in_announces_the_two_parties(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("sign-in-acme").await?;
    let globex = tenant("sign-in-globex").await?;
    alice_at(&acme).await?;
    alice_at(&globex).await?;

    // Making a token, redeeming one without signing in, a token for a user who isn't there,
    // and a token taken to another tenant announce nothing.
    let url = tenancy::impersonation::url::<common::User>(&acme, 1, "/dashboard").await?;
    let token = path_of(&url)
        .rsplit('/')
        .next()
        .expect("a token")
        .to_owned();
    app.get(format!("/impersonate/{token}"))
        .for_tenant(&acme)
        .await
        .assert_ok();
    let missing = tenancy::impersonation::url::<common::User>(&acme, 99, "/dashboard").await?;
    app.get(path_of(&missing))
        .for_tenant(&acme)
        .await
        .assert_forbidden();
    let stolen = tenancy::impersonation::url::<common::User>(&acme, 1, "/dashboard").await?;
    let stolen = stolen.replace("sign-in-acme", "sign-in-globex");
    app.get(path_of(&stolen))
        .for_tenant(&globex)
        .await
        .assert_forbidden();
    assert!(signed_in_at("sign-in-acme").is_empty());
    assert!(signed_in_at("sign-in-globex").is_empty());

    let url = tenancy::impersonation::url::<common::User>(&acme, 1, "/dashboard")
        .impersonator(7)
        .await?;
    app.get(path_of(&url))
        .for_tenant(&acme)
        .await
        .assert_redirect_to("/dashboard");

    // Once, centrally, naming the tenant, the user, and who's impersonating them.
    assert_eq!(
        signed_in_at("sign-in-acme"),
        [format!("sign-in-acme:{}:1:Some(\"7\"):None", acme.id)]
    );
    assert!(signed_in_at("sign-in-globex").is_empty());

    Ok(())
}

#[laravel::test(app = recording_sign_ins)]
async fn a_sign_in_event_names_the_user_as_the_user_model_does(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("sign-in-spelled").await?;
    alice_at(&acme).await?;

    // An id with space around it, as a form field may carry it, finds the user whose id is 1,
    // so the event names them as 1, the way the rest of the application knows them.
    let url = tenancy::impersonation::url::<common::User>(&acme, " 1", "/dashboard").await?;
    app.get(path_of(&url))
        .for_tenant(&acme)
        .await
        .assert_redirect_to("/dashboard");

    assert_eq!(
        signed_in_at("sign-in-spelled"),
        [format!("sign-in-spelled:{}:1:None:None", acme.id)]
    );

    Ok(())
}

#[laravel::test(app = recording_sign_ins)]
async fn a_failed_observer_preserves_the_signed_in_session_and_headers(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let failing = tenant("sign-in-failing").await?;
    alice_at(&failing).await?;

    let url = tenancy::impersonation::url::<common::User>(&failing, 1, "/dashboard").await?;
    let signed_in = app.get(path_of(&url)).for_tenant(&failing).await;

    signed_in.assert_redirect_to("/dashboard");
    assert_eq!(signed_in.header("cache-control"), Some("no-store"));
    assert_eq!(signed_in.header("referrer-policy"), Some("no-referrer"));
    app.get("/me")
        .with_cookies_from(&signed_in)
        .for_tenant(&failing)
        .await
        .assert_see("alice@acme.test");
    assert_eq!(signed_in_at("sign-in-failing").len(), 1);

    Ok(())
}

#[laravel::event::listener(queued)]
async fn audit_sign_in(_: laravel::event::Event<tenancy::events::ImpersonationSignedIn>) {}

#[laravel::test]
async fn a_queued_sign_in_record_holds_only_who_signed_in_as_whom() -> laravel::Result<()> {
    let app = common::create_from(
        common::configure()
            .with_envs([("QUEUE_CONNECTION", "database")])
            .with_events(|events, _| {
                events.listen(audit_sign_in);
            }),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("sign-in-queued").await?;
        alice_at(&acme).await?;

        let url = tenancy::impersonation::url::<common::User>(&acme, 1, "/dashboard")
            .impersonator(7)
            .await?;
        let token = path_of(&url).rsplit('/').next().expect("a token").to_owned();
        let signed_in = app.get(path_of(&url)).for_tenant(&acme).await;
        signed_in.assert_redirect_to("/dashboard");

        let payloads = tenancy::central(async {
            laravel::db::table("jobs").pluck::<String>("payload").await
        })
        .await?;
        let [payload] = payloads.try_into().expect("one queued listener");
        assert!(
            payload.contains(&format!(
                r#""signed_in":{{"version":"1","tenant_key":"sign-in-queued","tenant_id":"{}","user_id":"1","impersonator_id":"7"}}"#,
                acme.id
            )),
            "{payload}"
        );
        // Neither the token, where it sends them, nor anything of the session.
        assert!(!payload.contains(&token), "{payload}");
        assert!(!payload.contains("/dashboard"), "{payload}");
        assert!(!payload.contains("alice"), "{payload}");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenant_key_is_rejected_in_the_callers_language() -> laravel::Result<()> {
    use laravel::validation::{Validate, ValidationError};
    struct Translations;
    impl laravel::foundation::ServiceProvider for Translations {
        fn register(&self, app: &mut laravel::container::Registrar) {
            app.translations(laravel::embed!("tests/lang"));
        }
    }
    #[derive(Validate)]
    struct SignUp {
        #[validate(required, tenancy::validation::TenantKey)]
        slug: String,
    }

    let app = common::create_from(common::configure().with_providers(|providers| {
        providers.add(Translations);
    }));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let check = async |locale: &str, message: &str| {
            laravel::lang::set_locale(locale);
            tokio::task::yield_now().await;
            let form = SignUp {
                slug: "www".to_owned(),
            };
            let Err(ValidationError::Invalid(invalid)) = form.validate().await else {
                panic!("a reserved tenant key was accepted")
            };
            assert_eq!(invalid.errors()["slug"], [message]);
        };
        let globex = tenant("globex").await?;
        tokio::join!(
            acme.run(check("fr", "Ce nom est déjà pris.")),
            globex.run(check("en", "The slug has already been taken."))
        );
        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_api_request_checks_credentials_only_at_the_identified_tenant() -> laravel::Result<()> {
    use common::User;
    let app = common::configure_with([("TENANCY_HEADER", "X-Tenant")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        for slug in ["acme", "globex"] {
            let tenant = tenant(slug).await?;
            tenant
                .run(async {
                    create!(User {
                        name: slug,
                        email: "sam@example.com",
                        password: slug
                    })
                    .await
                })
                .await?;
        }
        for (slug, password, expected) in [
            ("acme", "acme", "acme"),
            ("globex", "acme", "guest"),
            ("globex", "globex", "globex"),
            ("acme", "globex", "guest"),
        ] {
            let response = app
                .get(format!("/api/validate/{password}"))
                .header("x-tenant", slug)
                .await;
            response.assert_ok();
            assert_eq!(response.text(), expected);
        }
        Ok(())
    })
    .await
}

#[laravel::test]
async fn only_selected_central_hosts_issue_tenant_subdomains() -> laravel::Result<()> {
    let app = common::configure_with([
        (
            "TENANCY_CENTRAL_DOMAINS",
            "example.com,admin.example.com,shops.example.com",
        ),
        ("TENANCY_SUBDOMAIN_ROOTS", "SHOPS.example.com."),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        assert!(acme.url("/home").contains("://acme.shops.example.com"));
        app.get("/whoami")
            .header("host", "acme.admin.example.com")
            .await
            .assert_not_found();
        app.get("/whoami")
            .header("host", "admin.example.com")
            .await
            .assert_see("central");
        app.get("/whoami")
            .for_tenant(&acme)
            .await
            .assert_see("acme");
        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_custom_visit_checks_eligibility_before_reset_and_ends_on_this_device(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    for name in ["Visitor", "Archived"] {
        acme.run(async {
            create!(common::User {
                name: name,
                email: format!("{name}@example.com"),
                password: "secret"
            })
            .await
        })
        .await?;
    }
    let old = app.get("/remember").for_tenant(&acme).await;
    let refused = tenancy::impersonation::token(&acme, 2, "/dashboard").await?;
    let denied = app
        .get(format!("/custom-visit/{refused}"))
        .for_tenant(&acme)
        .with_cookies_from(&old)
        .await;
    denied.assert_forbidden();
    app.get("/recall")
        .for_tenant(&acme)
        .with_cookies_from(&denied)
        .await
        .assert_see("acme");
    let token = tenancy::impersonation::token(&acme, 1, "/dashboard")
        .impersonator(7)
        .await?;
    let visit = app
        .get(format!("/custom-visit/{token}"))
        .for_tenant(&acme)
        .with_cookies_from(&old)
        .await;
    visit.assert_redirect_to("/dashboard");
    assert_eq!(
        app.get("/recall")
            .for_tenant(&acme)
            .with_cookies_from(&visit)
            .await
            .text(),
        ""
    );
    let ended = app
        .get("/finish-visit")
        .for_tenant(&acme)
        .with_cookies_from(&visit)
        .await;
    ended.assert_see("Some(7)");
    app.get("/me")
        .for_tenant(&acme)
        .with_cookies_from(&ended)
        .await
        .assert_see("guest");
    Ok(())
}

#[laravel::test(app = common::create)]
async fn only_the_initiating_tenant_browser_can_claim_a_central_result_once(
    app: Application,
) -> laravel::Result<()> {
    use tenancy::handoff;
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    let start = app.get("/handoff/start").for_tenant(&acme).await;
    start.assert_ok();
    let reference = start.text();
    let path = format!("/handoff/return/{reference}");
    assert!(!handoff::complete(&reference, "other", "wrong").await?);
    assert!(handoff::complete(&reference, "test", "only-acme").await?);
    assert!(!handoff::complete(&reference, "test", "again").await?);
    let other = app.get("/handoff/start").for_tenant(&globex).await;
    assert_eq!(
        app.get(&path)
            .for_tenant(&globex)
            .with_cookies_from(&other)
            .await
            .text(),
        ""
    );
    assert_eq!(app.get(&path).for_tenant(&acme).await.text(), "");
    let take = async || {
        app.get(&path)
            .for_tenant(&acme)
            .with_cookies_from(&start)
            .await
            .text()
    };
    let (a, b) = tokio::join!(take(), take());
    let mut results = [a, b];
    results.sort();
    assert_eq!(results, ["", "only-acme"]);

    let started = app.get("/handoff/start").for_tenant(&acme).await;
    let expired = started.text();
    assert!(handoff::complete(&expired, "test", "too late").await?);
    app.travel(6.minutes());
    let response = app
        .get(format!("/handoff/return/{expired}"))
        .for_tenant(&acme)
        .with_cookies_from(&started)
        .await;
    response.assert_ok();
    assert_eq!(response.text(), "");
    Ok(())
}

#[laravel::test]
async fn lookup_invalidation_matches_the_lean_model() -> laravel::Result<()> {
    for line in include_str!("../proofs/lookup.txt").lines() {
        let [ttl, first, second] = line
            .split_whitespace()
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let app = common::configure_with([("TENANCY_LOOKUP_CACHE", ttl)]);
        app.scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = tenant("acme").await?;
            let globex = tenant("globex").await?;
            for t in [&acme, &globex] {
                app.get("/whoami")
                    .for_tenant(t)
                    .await
                    .assert_ok()
                    .assert_see(&t.slug);
            }
            // Only acme is invalidated in this process. Remove both catalog rows
            // directly so that another lookup cannot silently refill the cache.
            acme.drop_database().await?;
            Tenant::query().delete().await?;
            for (t, cached) in [(&acme, first), (&globex, second)] {
                let response = app.get("/projects").for_tenant(t).await;
                if cached.parse::<bool>().unwrap() {
                    response.assert_ok();
                } else {
                    response.assert_not_found();
                }
            }
            Ok::<_, laravel::Error>(())
        })
        .await?;
    }
    Ok(())
}

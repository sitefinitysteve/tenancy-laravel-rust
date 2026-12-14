//! Signed URLs that only the tenant they were signed for can use.

mod common;

use common::{Tenant, tenant};
use tenancy::testing::prelude::*;

/// The path and query of `url`, for the test client.
fn path_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);

    rest.find('/')
        .map_or_else(|| "/".to_owned(), |at| rest[at..].to_owned())
}

#[laravel::test(app = common::create)]
async fn a_signed_link_works_only_for_the_tenant_it_was_signed_for(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let link = acme
        .run(async { tenancy::url::signed_route(common::signed_by_path, [("tenant", "acme")]) })
        .await?;
    assert!(link.contains(&format!("_tenant={}", acme.id)), "{link}");
    let path = path_of(&link);

    app.get(&path)
        .await
        .assert_ok()
        .assert_see(r#"for Some("acme")"#);

    // The tenant is deleted and its key given to a new one: the old link is the old tenant's.
    acme.drop_database().await?;
    tenancy::central(async {
        Tenant::query()
            .filter(Tenant::id.eq(acme.id))
            .delete()
            .await
    })
    .await?;
    let next = tenant("acme").await?;
    assert_ne!(acme.id, next.id);
    app.get(&path).await.assert_status(403);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_signed_links_tenant_cant_be_changed_or_doubled(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    let path = path_of(
        &acme
            .run(async { tenancy::url::signed_route(common::signed_by_path, [("tenant", "acme")]) })
            .await?,
    );

    // Rewriting the tenant breaks the signature, as rewriting any parameter does.
    let rewritten = path.replace(
        &format!("_tenant={}", acme.id),
        &format!("_tenant={}", globex.id),
    );
    app.get(&rewritten).await.assert_status(403);
    // A second `_tenant` could be read as either, so it's refused.
    app.get(format!("{path}&_tenant={}", acme.id))
        .await
        .assert_status(403);
    // And another tenant's path, with acme's tenant, never reaches globex.
    app.get(path.replacen("/acme/", "/globex/", 1))
        .await
        .assert_status(403);

    Ok(())
}

#[laravel::test]
async fn a_signed_api_link_cant_be_taken_to_another_tenant_by_its_header() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_HEADER", "X-Tenant")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        tenant("globex").await?;
        let path = path_of(
            &acme
                .run(async {
                    tenancy::url::signed_route(common::signed_by_header, Vec::<(&str, &str)>::new())
                })
                .await?,
        );

        app.get(&path)
            .header("x-tenant", "acme")
            .await
            .assert_ok()
            .assert_see(r#"for Some("acme")"#);
        // The host, the path, and the query are the same, so the signature is valid: only the
        // tenant it names stops it.
        app.get(&path)
            .header("x-tenant", "globex")
            .await
            .assert_status(403);
        // Nor does it run centrally.
        app.get(&path).await.assert_status(403);

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_tenants_link_is_signed_only_as_that_tenant(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    let error = tenancy::url::signed_route(common::signed_by_path, [("tenant", "acme")])
        .expect_err("central work has no tenant to sign for");
    assert!(error.to_string().contains("centrally"), "{error}");
    let error = acme
        .run(async {
            tenancy::url::signed_route(
                common::signed_by_path,
                [("tenant", "acme"), ("_tenant", "7")],
            )
        })
        .await
        .expect_err("the parameter is the package's");
    assert!(error.to_string().contains("_tenant"), "{error}");

    // A link that expires carries the tenant too.
    let link = acme
        .run(async {
            tenancy::url::temporary_signed_route(
                common::signed_by_path,
                laravel::time::Timestamp::now() + std::time::Duration::from_secs(60),
                [("tenant", "acme")],
            )
        })
        .await?;
    app.get(path_of(&link)).await.assert_ok();

    Ok(())
}

#[laravel::test]
async fn the_signature_must_cover_a_links_tenant() -> laravel::Result<()> {
    let app = common::configure_with([("APP_SIGNED_URL_IGNORE", "utm_source,_tenant")]);

    let error = app
        .boot()
        .await
        .expect_err("the application refuses to boot");
    assert!(
        format!("{error:#}").contains("APP_SIGNED_URL_IGNORE"),
        "{error:#}"
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenants_signed_link_never_runs_centrally(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    // Central data a stray request would find.
    laravel::model::create!(common::Project {
        name: "Central secret"
    })
    .await?;

    // Signed off a request, as a queued job would, the links are built on the central domain.
    for handler in ["anywhere", "ungrouped"] {
        let link = acme
            .run(async {
                match handler {
                    "anywhere" => tenancy::url::signed_route(
                        common::signed_anywhere,
                        Vec::<(&str, &str)>::new(),
                    ),
                    _ => tenancy::url::signed_route(
                        common::signed_anywhere_ungrouped,
                        Vec::<(&str, &str)>::new(),
                    ),
                }
            })
            .await?;
        let response = app.get(path_of(&link)).await;
        // Refused for where it was brought, not for a bad signature: the signature is good.
        response
            .assert_status(403)
            .assert_see("this link was signed for a tenant");
        assert!(!response.text().contains("Central secret"), "{handler}");
    }

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_route_cant_take_a_signed_links_tenant_for_its_own(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    let error = acme
        .run(async {
            tenancy::url::signed_route(common::signed_claiming, Vec::<(&str, &str)>::new())
        })
        .await
        .expect_err("the route's own `_tenant` would leave the link without its tenant");
    assert!(format!("{error:#}").contains("`_tenant`"), "{error:#}");

    Ok(())
}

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

#[laravel::test]
async fn a_tenants_signed_link_never_runs_centrally() -> laravel::Result<()> {
    use common::{Project, SIGNED_ENTERED, SIGNED_READS, names};
    use laravel::model::create;
    use std::sync::atomic::Ordering;

    for strict in ["false", "true"] {
        let app = common::configure_with([
            ("TENANCY_STRICT", strict),
            ("TENANCY_HEADER", "X-Tenant"),
            ("QUEUE_CONNECTION", "database"),
        ]);
        app.scope(async || {
            app.command("migrate --database central --force")
                .await
                .assert_successful();
            let acme = tenant("acme").await?;
            let globex = tenant("globex").await?;
            tenancy::central(async {
                create!(Project {
                    name: "Central secret"
                })
                .await
            })
            .await?;
            globex
                .run(async {
                    create!(Project {
                        name: "Globex secret"
                    })
                    .await
                })
                .await?;
            acme.run(async {
                create!(Project {
                    name: "Acme secret"
                })
                .await
            })
            .await?;
            SIGNED_ENTERED.store(0, Ordering::SeqCst);
            SIGNED_READS.store(0, Ordering::SeqCst);

            // A link on the central domain to a route that can't tell which tenant it's for isn't
            // made: the route's handler could run before any refusal.
            let [web, ungrouped, lookalike, api] = acme
                .run(async {
                    let params = Vec::<(&str, &str)>::new;
                    [
                        tenancy::url::signed_route(common::signed_anywhere, params()),
                        tenancy::url::signed_route(common::signed_anywhere_ungrouped, params()),
                        tenancy::url::signed_route(
                            common::signed_anywhere_lookalike,
                            [("tenant", "acme")],
                        ),
                        tenancy::url::signed_route(common::signed_anywhere_by_header, params()),
                    ]
                })
                .await;
            for refused in [web, ungrouped, lookalike] {
                let error = refused.expect_err("the route can't identify the link's tenant");
                assert!(
                    format!("{error:#}").contains("can't tell which tenant"),
                    "{error:#}"
                );
            }

            // Links like those, made by hand or before they were refused, are refused when
            // they're used, before their handler runs. So are links to routes whose parameter
            // happens to be called `{tenant}`: the name doesn't identify a tenant.
            let id = acme.id.to_string();
            let by_hand = [
                laravel::url::signed_route(common::signed_anywhere, [("_tenant", id.as_str())])?,
                laravel::url::signed_route(
                    common::signed_anywhere_ungrouped,
                    [("_tenant", id.as_str())],
                )?,
                laravel::url::signed_route(
                    common::signed_anywhere_lookalike,
                    [("tenant", "acme"), ("_tenant", id.as_str())],
                )?,
            ];
            let api = path_of(&api?);
            let mut paths: Vec<String> = by_hand.iter().map(|link| path_of(link)).collect();
            paths.push(format!("/central/tenants/acme?_tenant={id}"));
            paths.push(api.clone());
            for path in paths {
                let response = app.get(&path).await;
                response
                    .assert_status(403)
                    .assert_see("this link was signed for a tenant");
                response.assert_dont_see("Central secret");
            }
            app.get(&api)
                .header("x-tenant", "globex")
                .await
                .assert_status(403);
            assert_eq!(SIGNED_ENTERED.load(Ordering::SeqCst), 0, "handlers entered");
            assert_eq!(SIGNED_READS.load(Ordering::SeqCst), 0, "protected reads");
            assert_eq!(tenancy::central(names()).await?, ["Central secret"]);
            assert_eq!(globex.run(names()).await?, ["Globex secret"]);
            assert_eq!(acme.run(names()).await?, ["Acme secret"]);
            let jobs = || tenancy::central(async { laravel::db::table("jobs").count().await });
            assert_eq!(jobs().await?, 0);

            app.get(&api)
                .header("x-tenant", "acme")
                .await
                .assert_ok()
                .assert_see("Acme secret");
            assert_eq!(SIGNED_ENTERED.load(Ordering::SeqCst), 1);
            assert_eq!(SIGNED_READS.load(Ordering::SeqCst), 1);
            assert_eq!(
                acme.run(names()).await?,
                ["Acme secret", "handler", "finished"]
            );
            assert_eq!(jobs().await?, 1);
            Ok::<_, laravel::Error>(())
        })
        .await?;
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

#[laravel::test]
async fn a_signed_link_is_refused_wherever_an_unchecked_route_could_answer_it()
-> laravel::Result<()> {
    use common::SIGNED_LOOSE;
    use std::sync::atomic::Ordering;

    /// Which routes in neither group, that don't identify a tenant, the application has.
    #[derive(Clone, Copy, PartialEq)]
    enum Unchecked {
        /// A catch-all on another central domain, and a parameter after text.
        Routes,
        /// Those, a fallback under a prefix, and a fallback for every path.
        Fallbacks,
        /// Those, and a catch-all that could answer the tenant's own route's path.
        Overlapping,
    }
    let application = |unchecked: Unchecked| {
        common::create_from(
            common::configure()
                .with_envs([
                    ("APP_URL", "http://example.com"),
                    ("TENANCY_CENTRAL_DOMAINS", "example.com,admin.example.com"),
                ])
                .with_routing(move |routing, _| {
                    routing.routes(move |route| {
                        route.domain("admin.example.com").group(|route| {
                            route.get("/{*rest}", common::signed_loose);
                        });
                        route.get("/reports/invoice-{id}", common::signed_loose);
                        // An ordinary route whose parameter is called `{fallback}`, beside one
                        // that surely matches its paths for another method.
                        route.get("/files/{fallback}", common::signed_loose);
                        route.post("/files/{name}", common::signed_loose);
                        // Laravel matches a parameter to an empty segment, as in `//report`.
                        route.get("/{name}/report", common::signed_loose);
                        if unchecked != Unchecked::Routes {
                            route.prefix("/reports").group(|route| {
                                route.fallback(common::signed_loose);
                            });
                            route.fallback(common::signed_loose);
                        }
                        if unchecked == Unchecked::Overlapping {
                            route.get("/{tenant}/{*rest}", common::signed_loose);
                        }
                    });
                }),
        )
    };

    for unchecked in [Unchecked::Routes, Unchecked::Fallbacks] {
        let app = application(unchecked);
        app.scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = tenant("acme").await?;
            let link = acme
                .run(async {
                    tenancy::url::signed_route(common::signed_by_path, [("tenant", "acme")])
                })
                .await?;
            assert!(
                link.starts_with("http://example.com/acme/signed?"),
                "{link}"
            );
            SIGNED_LOOSE.store(0, Ordering::SeqCst);

            // The tenant's own route matches, so neither the other domain's catch-all nor a
            // fallback could answer it.
            app.get(&link)
                .await
                .assert_ok()
                .assert_see(r#"for Some("acme")"#);

            let id = acme.id;
            let mut refused = vec![
                format!("http://admin.example.com/acme/signed?_tenant={id}"),
                format!("http://example.com/reports/invoice-7?_tenant={id}"),
                format!("http://example.com/files/document?_tenant={id}"),
                format!("http://example.com//report?_tenant={id}"),
            ];
            if unchecked == Unchecked::Fallbacks {
                refused.extend([
                    format!("http://example.com/reports?_tenant={id}"),
                    format!("http://example.com/reports/2026?_tenant={id}"),
                    format!("http://example.com/nowhere/at/all?_tenant={id}"),
                ]);
            }
            for url in refused {
                app.get(&url)
                    .await
                    .assert_status(403)
                    .assert_see("this link was signed for a tenant");
            }
            assert_eq!(SIGNED_LOOSE.load(Ordering::SeqCst), 0, "handlers entered");

            // Without a tenant's link, they answer as usual.
            app.get("http://example.com/reports/invoice-7")
                .await
                .assert_ok()
                .assert_see("loose");
            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    // Laravel doesn't say which route it'll pick before the handler runs, so a link that a route
    // in neither group could answer is refused, even when Laravel would pick the tenant's route.
    let app = application(Unchecked::Overlapping);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let link = acme
            .run(async { tenancy::url::signed_route(common::signed_by_path, [("tenant", "acme")]) })
            .await?;
        SIGNED_LOOSE.store(0, Ordering::SeqCst);
        app.get(&link).await.assert_status(403);
        assert_eq!(SIGNED_LOOSE.load(Ordering::SeqCst), 0, "handlers entered");
        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_api_link_is_signed_only_when_the_api_can_identify_its_tenant() -> laravel::Result<()> {
    for (envs, signs) in [
        ([("TENANCY_HEADER", ""), ("TENANCY_ORIGIN", "false")], false),
        (
            [("TENANCY_HEADER", "X-Tenant"), ("TENANCY_ORIGIN", "false")],
            true,
        ),
        ([("TENANCY_HEADER", ""), ("TENANCY_ORIGIN", "true")], true),
    ] {
        let envs: Vec<_> = envs
            .into_iter()
            .filter(|(name, value)| !(*name == "TENANCY_HEADER" && value.is_empty()))
            .collect();
        let app = common::create_from(common::configure().with_envs(envs));
        app.scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = tenant("acme").await?;
            let signed = acme
                .run(async {
                    tenancy::url::signed_route(common::signed_by_header, Vec::<(&str, &str)>::new())
                })
                .await;
            assert_eq!(signed.is_ok(), signs, "{signed:?}");
            if let Err(error) = signed {
                assert!(format!("{error:#}").contains("TENANCY_HEADER"), "{error:#}");
            }
            Ok::<_, laravel::Error>(())
        })
        .await?;
    }
    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_on_its_own_domain_signs_links_there(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    // The route doesn't identify a tenant on a central domain, and needn't: the link is on the
    // tenant's own.
    let link = app.get("/sign/report").for_tenant(&acme).await;
    link.assert_ok();
    let link = link.text();
    assert!(
        link.starts_with("http://acme.") && link.contains("/signed/report?"),
        "{link}"
    );

    app.get(&link)
        .await
        .assert_ok()
        .assert_see(r#"report for Some("acme")"#);
    Ok(())
}

#[laravel::test]
async fn a_signed_link_on_a_central_domain_keeps_the_central_session() -> laravel::Result<()> {
    // The session is read on the central connection before the tenant is identified by path, and
    // saved there: it's the central host's session, whichever tenant the link is for.
    let app = common::configure_with([("SESSION_DRIVER", "database")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let remembered = app.get("/central/remember").await;
        remembered.assert_ok();
        let link = acme
            .run(async {
                tenancy::url::signed_route(common::signed_recall_by_path, [("tenant", "acme")])
            })
            .await?;

        app.get(path_of(&link))
            .with_cookies_from(&remembered)
            .await
            .assert_ok()
            .assert_see(r#"central for Some("acme")"#);
        let sessions = laravel::db::table("sessions").count();
        assert_eq!(tenancy::central(sessions).await?, 1);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_api_link_identified_by_path_still_needs_the_api_to_identify_its_tenant()
-> laravel::Result<()> {
    for header in [false, true] {
        let envs: &[(&'static str, &'static str)] = if header {
            &[("TENANCY_HEADER", "X-Tenant")]
        } else {
            &[]
        };
        let app = common::create_from(common::configure().with_envs(envs.iter().copied()));
        app.scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = tenant("acme").await?;
            let signed = acme
                .run(async {
                    tenancy::url::signed_route(common::signed_api_by_path, [("tenant", "acme")])
                })
                .await;
            if !header {
                // The `api` group asks for a header before the path is read.
                let error = signed.expect_err("the api can't identify the tenant");
                assert!(format!("{error:#}").contains("TENANCY_HEADER"), "{error:#}");
                return Ok(());
            }
            let path = path_of(&signed?);
            app.get(&path)
                .header("x-tenant", "acme")
                .await
                .assert_ok()
                .assert_see(r#"for Some("acme")"#);
            app.get(&path).await.assert_status(403);
            Ok::<_, laravel::Error>(())
        })
        .await?;
    }
    Ok(())
}

#[derive(laravel::queue::Queueable)]
struct SignOnHost;

#[laravel::queue::job]
impl SignOnHost {
    fn middleware(&self) -> impl laravel::queue::IntoMiddleware {
        tenancy::queue::TenantAware.required()
    }
    async fn handle(self) -> laravel::Result<()> {
        use common::Project;
        use laravel::model::create;
        let shop = tenancy::key().expect("tenant job");
        let link = tenancy::url::signed_route(common::signed_on_host, [("shop", shop)])?;
        create!(Project { name: link }).await?;
        Ok(())
    }
}

#[laravel::test]
async fn a_worker_can_sign_a_route_with_an_explicit_tenant_host() -> laravel::Result<()> {
    let app = common::configure_with([
        ("APP_URL", "http://example.com"),
        ("TENANCY_CENTRAL_DOMAINS", "example.com"),
        ("QUEUE_CONNECTION", "database"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let tenants = [tenant("acme").await?, tenant("globex").await?];
        for tenant in &tenants {
            tenant.run(async { SignOnHost.dispatch().await }).await?;
        }
        app.command("queue:work --stop-when-empty").await;
        for tenant in tenants {
            let key = tenant.slug.as_str();
            let link = tenant
                .run(common::names())
                .await?
                .pop()
                .expect("worker signed");
            assert!(
                link.starts_with(&format!("http://{key}.example.com/worker-link?")),
                "{link}"
            );
            app.get(path_of(&link))
                .for_tenant(&tenant)
                .await
                .assert_ok()
                .assert_see(key);
        }
        Ok(())
    })
    .await
}

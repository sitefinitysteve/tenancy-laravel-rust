//! The ways one tenant's work could reach another tenant's data, or the central database's, each
//! shown not to.
//!
//! The central database has a `projects` table too, so a query that strays there finds rows
//! instead of failing.

mod common;

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Explode, Project, RecordTenant, Tenant, User, here, names, tenant};
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, StreamExt};
use laravel::config::database::{ConnectionConfig, Source};
use laravel::context::Context;
use laravel::db;
use laravel::model::{create, update};
use tenancy::testing::prelude::*;

fn at(slug: &str) -> (Option<String>, String) {
    (Some(slug.to_owned()), format!("tenant_{slug}"))
}

fn central() -> (Option<String>, String) {
    (None, "central".to_owned())
}

#[laravel::test(app = common::create)]
async fn a_spawned_task_keeps_its_tenant(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    let (carried, spawned, outliving) = acme
        .run(async {
            let context = Context::current().expect("a context");
            let carried = tokio::spawn(context.scope(async { here() })).await;
            let spawned = laravel::task::spawn(async { here() }).await;
            // Still running after `run` has returned.
            let outliving = laravel::task::spawn(async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                create!(Project { name: "Late" }).await.map(|_| here())
            });

            (carried, spawned, outliving)
        })
        .await;

    assert_eq!(here(), central());
    assert_eq!(carried.expect("no panic"), at("acme"));
    assert_eq!(spawned.expect("no panic"), at("acme"));
    assert_eq!(outliving.await.expect("no panic")?, at("acme"));
    assert_eq!(acme.run(names()).await?, ["Late"]);
    assert!(names().await?.is_empty());

    Ok(())
}

/// The names of the projects `connection` reaches.
async fn projects_on(connection: db::Connection) -> laravel::Result<Vec<String>> {
    let rows = connection
        .query("SELECT name FROM projects")
        .select()
        .await?;

    rows.iter().map(|row| row.try_get::<String>(0)).collect()
}

#[laravel::test(app = common::create)]
async fn a_tenants_connection_kept_from_its_work_reaches_nothing_from_other_work(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;

    // A handle on the tenant's connection, kept after the tenant's work is done, as a cache or a
    // struct field could keep it.
    let kept = acme
        .run(async {
            create!(Project { name: "Rocket" }).await?;
            db::manager().default_connection()
        })
        .await?;

    // Another tenant's work, central work, and a task outside the application can't read the
    // tenant's projects through it, or open a transaction on it.
    let refused = |result: laravel::Result<Vec<String>>| {
        let error = result.expect_err("refused");
        assert!(format!("{error:#}").contains("was refused"), "{error:#}");
    };
    refused(globex.run(projects_on(kept.clone())).await);
    refused(tenancy::central(projects_on(kept.clone())).await);
    refused(projects_on(kept.clone()).await);
    refused(
        tokio::spawn(projects_on(kept.clone()))
            .await
            .expect("no panic"),
    );
    let transaction = globex
        .run(kept.transaction(async |_| Ok::<_, laravel::Error>(())))
        .await;
    let error = transaction.expect_err("refused");
    assert!(format!("{error:#}").contains("was refused"), "{error:#}");
    // Central work started inside the tenant's own work isn't the tenant's work.
    refused(acme.run(tenancy::central(projects_on(kept.clone()))).await);

    // The tenant's own work still uses it, a spawned task of that work included.
    assert_eq!(acme.run(projects_on(kept.clone())).await?, ["Rocket"]);
    let spawned = acme
        .run(async { laravel::task::spawn(projects_on(kept.clone())).await })
        .await
        .expect("no panic")?;
    assert_eq!(spawned, ["Rocket"]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_task_without_a_context_reaches_nothing(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    // `tokio::spawn` leaves the application behind, and the tenant with it. Nothing there may
    // fall back to the central database, or to a name that every tenant shares.
    let (query, cache, storage, channel, redis) = acme
        .run(async {
            (
                tokio::spawn(async { names().await.map(drop) }).await,
                tokio::spawn(async { tenancy::cache::key("report") }).await,
                tokio::spawn(async { tenancy::storage::path("logo.png") }).await,
                tokio::spawn(async { tenancy::broadcast::channel("orders") }).await,
                tokio::spawn(async { tenancy::redis::key("visits") }).await,
            )
        })
        .await;

    assert!(query.is_err());
    assert!(cache.is_err());
    assert!(storage.is_err());
    assert!(channel.is_err());
    assert!(redis.is_err());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn tenants_interleaved_on_one_task_stay_apart(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;

    async fn work(slug: &str) -> laravel::Result<()> {
        for round in 0..25 {
            assert_eq!(here(), at(slug));
            create!(Project {
                name: format!("{slug}-{round}")
            })
            .await?;
            tokio::task::yield_now().await;
            tenancy::central(async {
                assert_eq!(here(), central());
                tokio::task::yield_now().await;
            })
            .await;
        }

        Ok(())
    }

    let (first, second, ()) =
        tokio::join!(acme.run(work("acme")), globex.run(work("globex")), async {
            for _ in 0..50 {
                assert_eq!(here(), central());
                tokio::task::yield_now().await;
            }
        });
    first?;
    second?;

    let mut places: FuturesUnordered<_> = [
        acme.run(async { here() }).boxed(),
        globex.run(async { here() }).boxed(),
        tenancy::central(async { here() }).boxed(),
    ]
    .into_iter()
    .collect();
    let mut seen = Vec::new();
    while let Some(place) = places.next().await {
        seen.push(place);
    }
    seen.sort();
    assert_eq!(seen, [central(), at("acme"), at("globex")]);

    tokio::select! {
        place = acme.run(async { tokio::task::yield_now().await; here() }) => assert_eq!(place, at("acme")),
        place = globex.run(async { tokio::task::yield_now().await; here() }) => assert_eq!(place, at("globex")),
    }
    assert_eq!(here(), central());

    for (tenant, slug) in [(&acme, "acme"), (&globex, "globex")] {
        let names = tenant.run(names()).await?;
        assert_eq!(names.len(), 25);
        assert!(names.iter().all(|name| name.starts_with(slug)));
    }
    assert!(names().await?.is_empty());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn nested_scopes_each_run_as_their_own_tenant(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;

    let (outer, inner, innermost, again) = acme
        .run(async {
            let (inner, innermost) = globex
                .run(async { (here(), acme.run(async { here() }).await) })
                .await;

            (here(), inner, innermost, acme.run(async { here() }).await)
        })
        .await;

    assert_eq!(outer, at("acme"));
    assert_eq!(inner, at("globex"));
    assert_eq!(innermost, at("acme"));
    assert_eq!(again, at("acme"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn another_connection_inside_a_tenant_is_still_the_tenant(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;

    let (key, back) = acme
        .run(async {
            // Work an application sends to another connection still belongs to the tenant, and
            // `run` brings it back to the tenant's own database.
            db::using_connection(common::connection("globex"), async {
                (tenancy::key(), acme.run(async { here() }).await)
            })
            .await
        })
        .await;
    drop(globex);

    assert_eq!(key.as_deref(), Some("acme"));
    assert_eq!(back, at("acme"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_transaction_stays_in_its_own_database(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    let committed = Arc::new(Mutex::new(Vec::new()));

    let rolled_back = acme
        .run(async {
            db::transaction(async |_| {
                create!(Project {
                    name: "Rolled back"
                })
                .await?;
                globex
                    .run(async { create!(Project { name: "Globex" }).await })
                    .await?;
                tenancy::central(async { create!(Project { name: "Central" }).await }).await?;

                Err::<(), _>(laravel::abort_with(500, "roll back"))
            })
            .await
        })
        .await;

    assert!(rolled_back.is_err());
    assert!(acme.run(names()).await?.is_empty());
    assert_eq!(globex.run(names()).await?, ["Globex"]);
    assert_eq!(names().await?, ["Central"]);

    let places = Arc::clone(&committed);
    acme.run(async {
        db::transaction(async |_| {
            create!(Project { name: "Committed" }).await?;
            db::after_commit(move || async move {
                places.lock().unwrap().push(here());
                create!(Project {
                    name: "After commit"
                })
                .await
                .map(drop)
            })
            .await
        })
        .await
    })
    .await?;

    assert_eq!(*committed.lock().unwrap(), [at("acme")]);
    assert_eq!(acme.run(names()).await?, ["Committed", "After commit"]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_panic_or_a_cancelled_future_leaves_no_tenant_behind(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    let panicked = AssertUnwindSafe(acme.run(async {
        tokio::task::yield_now().await;
        panic!("inside run");
    }))
    .catch_unwind()
    .await;
    assert!(panicked.is_err());
    assert_eq!(here(), central());

    // Cancel only once the work has written to the tenant's database, so the
    // future is always dropped partway through, however long the pool takes
    // to open.
    let (wrote, written) = tokio::sync::oneshot::channel::<()>();
    let cancelled = tokio::select! {
        finished = acme.run(async move {
            create!(Project { name: "Before" }).await?;
            let _ = wrote.send(());
            tokio::time::sleep(Duration::from_secs(5)).await;

            create!(Project { name: "Never" }).await
        }) => Some(finished),
        _ = written => None,
    };
    assert!(cancelled.is_none());
    assert_eq!(here(), central());
    assert!(names().await?.is_empty());
    assert_eq!(acme.run(names()).await?, ["Before"]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_body_read_after_the_request_reads_the_tenants_database(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;
    create!(Project { name: "Central" }).await?;

    let response = app.get("/lazy.txt").for_tenant(&acme).await;

    response.assert_ok();
    assert_eq!(
        response.text(),
        "key=Some(\"acme\") connection=tenant_acme projects=[Rocket]"
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn an_applications_global_middleware_runs_as_the_requests_tenant(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;
    create!(Project { name: "Central" }).await?;

    let response = app
        .get("/projects")
        .header("x-audit", "1")
        .for_tenant(&acme)
        .await;
    response.assert_ok().assert_see("Rocket");

    // A middleware the application appends runs inside the tenant, before and after the rest of
    // the request, so what it reads and memoizes is the tenant's.
    response.assert_header(
        "x-audit",
        "key=Some(\"acme\") connection=tenant_acme projects=[Rocket]",
    );
    // One it puts ahead of every other runs around identification. Once the rest of the request
    // has returned to it, it's back on the central database, and doesn't believe it's the tenant.
    response.assert_header(
        "x-outermost",
        "key=None connection=central projects=[Central,ran as central]",
    );

    // The job the first middleware dispatched inside `tenancy::central` ran centrally, which the
    // outermost one could already see.
    assert_eq!(names().await?, ["Central", "ran as central"]);
    assert_eq!(acme.run(names()).await?, ["Rocket"]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_route_in_no_group_still_runs_as_the_hosts_tenant(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;
    create!(Project { name: "Central" }).await?;

    // A route outside the `web` and `api` groups, such as a package's, is on the tenant's domain
    // all the same. It mustn't run as the central application there.
    let response = app.get("/ungrouped").for_tenant(&acme).await;
    response.assert_ok();
    assert_eq!(
        response.text(),
        "key=Some(\"acme\") connection=tenant_acme projects=[Rocket]"
    );
    // Nor does a subdomain that isn't a tenant reach it.
    app.get("/ungrouped")
        .header("host", "nobody.localhost")
        .await
        .assert_not_found();

    let response = app.get("/ungrouped").await;
    assert_eq!(
        response.text(),
        "key=None connection=central projects=[Central]"
    );

    Ok(())
}

#[laravel::test]
async fn a_central_session_isnt_taken_at_a_tenant() -> laravel::Result<()> {
    let app = common::configure_with([("SESSION_DRIVER", "cookie")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let remembered = app.get("/central/remember").await;
        app.get("/central/recall")
            .with_cookies_from(&remembered)
            .await
            .assert_see("central");

        // A cookie from the central domain, sent to a tenant.
        let elsewhere = app
            .get("/recall")
            .with_cookies_from(&remembered)
            .for_tenant(&acme)
            .await;
        assert_eq!(elsewhere.text(), "");

        Ok(())
    })
    .await
}

async fn a_session_stays_in_its_tenant(driver: &'static str) -> laravel::Result<()> {
    let app = common::configure_with([("SESSION_DRIVER", driver)]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        let remembered = app.get("/remember").for_tenant(&acme).await;
        remembered.assert_ok();
        app.get("/recall")
            .with_cookies_from(&remembered)
            .for_tenant(&acme)
            .await
            .assert_see("acme");
        // The same cookie, sent to another tenant and to the central application.
        let elsewhere = app
            .get("/recall")
            .with_cookies_from(&remembered)
            .for_tenant(&globex)
            .await;
        assert_eq!(elsewhere.text(), "");
        let central = app
            .get("/central/recall")
            .with_cookies_from(&remembered)
            .await;
        central.assert_ok();
        assert_eq!(central.text(), "");

        // Two tenants seeded alike: the same user ID, and the same password hash.
        let alice = acme
            .run(async {
                create!(User {
                    name: "Alice",
                    email: "alice@acme.test",
                    password: "secret"
                })
                .await
            })
            .await?;
        let hash = alice.password.clone();
        let bob = globex
            .run(async {
                create!(User {
                    name: "Bob",
                    email: "bob@globex.test",
                    password: hash
                })
                .await
            })
            .await?;
        assert_eq!(alice.id, bob.id);

        let login = app.get("/login").for_tenant(&acme).await;
        login.assert_ok().assert_see("alice@acme.test");
        app.get("/me")
            .with_cookies_from(&login)
            .for_tenant(&acme)
            .await
            .assert_see("alice@acme.test");
        app.get("/me")
            .with_cookies_from(&login)
            .for_tenant(&globex)
            .await
            .assert_see("guest");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_cookie_session_stays_in_its_tenant() -> laravel::Result<()> {
    a_session_stays_in_its_tenant("cookie").await
}

#[laravel::test]
async fn a_memory_session_stays_in_its_tenant() -> laravel::Result<()> {
    a_session_stays_in_its_tenant("memory").await
}

#[laravel::test(app = common::create)]
async fn a_session_can_be_kept_in_the_tenant_its_path_names(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenant("acme").await?;
    tenant("globex").await?;

    let remembered = app.get("/scoped/acme/remember").await;
    remembered.assert_ok();
    app.get("/scoped/acme/recall")
        .with_cookies_from(&remembered)
        .await
        .assert_see("acme");
    let elsewhere = app
        .get("/scoped/globex/recall")
        .with_cookies_from(&remembered)
        .await;
    assert_eq!(elsewhere.text(), "");
    // Nor does it follow its cookie to a central route, whatever the route's parameter is called.
    for route in ["/central/recall", "/central/tenants/acme"] {
        let central = app.get(route).with_cookies_from(&remembered).await;
        central.assert_ok();
        assert_eq!(central.text(), "");
    }

    Ok(())
}

#[laravel::test]
async fn a_session_doesnt_outlive_its_tenant() -> laravel::Result<()> {
    let app = common::configure_with([("SESSION_DRIVER", "cookie")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let first = tenant("acme").await?;
        let on_domain = app.get("/remember").for_tenant(&first).await;
        let on_path = app.get("/scoped/acme/remember").await;
        app.get("/recall")
            .with_cookies_from(&on_domain)
            .for_tenant(&first)
            .await
            .assert_see("acme");

        // The tenant is deleted, and its key is given to a new customer.
        first.drop_database().await?;
        Tenant::query().delete().await?;
        let second = tenant("acme").await?;
        assert_ne!(first.id, second.id);

        // The new tenant doesn't take over the sessions that began at the old one.
        let after = app
            .get("/recall")
            .with_cookies_from(&on_domain)
            .for_tenant(&second)
            .await;
        after.assert_ok();
        assert_eq!(after.text(), "");
        let after = app
            .get("/scoped/acme/recall")
            .with_cookies_from(&on_path)
            .await;
        after.assert_ok();
        assert_eq!(after.text(), "");

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn an_impersonation_token_doesnt_outlive_its_tenant(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let first = tenant("acme").await?;
    let token = tenancy::impersonation::token(&first, 1, "/dashboard").await?;

    // The tenant is deleted, and its key is given to a new customer, who has a user 1 too.
    first.drop_database().await?;
    Tenant::query().delete().await?;
    let second = tenant("acme").await?;
    assert_ne!(first.id, second.id);
    second
        .run(async {
            create!(User {
                name: "User",
                email: "carol@acme.test",
                password: "secret"
            })
            .await
        })
        .await?;

    // The token made for the old tenant doesn't sign anyone in at the new one.
    app.get(format!("/impersonate/{token}"))
        .for_tenant(&second)
        .await
        .assert_forbidden();

    Ok(())
}

#[laravel::test]
async fn no_tenant_can_take_over_a_central_domain() -> laravel::Result<()> {
    let app =
        common::configure_with([("TENANCY_CENTRAL_DOMAINS", "example.com,admin.example.com")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // A tenant can't be given the key, and one that has it anyway isn't found by it.
        let admin = create!(Tenant {
            slug: "admin",
            name: "admin"
        })
        .await?;
        assert!(admin.create_database().await.is_err());

        app.get("/whoami")
            .header("host", "admin.example.com")
            .await
            .assert_ok()
            .assert_see("central");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_reserved_key_names_no_tenant() -> laravel::Result<()> {
    // `www` is reserved out of the box, and `partners` because `partners.example.com` is a
    // central domain under another.
    let app = common::configure_with([
        (
            "TENANCY_CENTRAL_DOMAINS",
            "example.com,partners.example.com",
        ),
        ("TENANCY_HEADER", "X-Tenant"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        assert!(tenancy::is_reserved("www"));
        assert!(tenancy::is_reserved("partners"));
        assert!(!tenancy::is_reserved("acme"));

        for key in ["www", "partners"] {
            // Creating the tenant is refused.
            let reserved = create!(Tenant {
                slug: key,
                name: key
            })
            .await?;
            assert!(reserved.create_database().await.is_err());

            // A tenant that has the key anyway, from before it was reserved, isn't found by it:
            // not by header, or path.
            app.get("/api/whoami")
                .header("x-tenant", key)
                .await
                .assert_not_found();
            app.get(format!("/{key}/dashboard"))
                .await
                .assert_not_found();
        }
        // Nor by subdomain. `partners.example.com` is central.
        app.get("/whoami")
            .header("host", "www.example.com")
            .await
            .assert_not_found();
        app.get("/whoami")
            .header("host", "partners.example.com")
            .await
            .assert_ok()
            .assert_see("central");

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_key_that_differs_only_in_case_isnt_another_tenant(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;

    // `Acme` would share `acme`'s connection, and its database wherever names ignore case. MySQL's
    // unique index refuses the row itself. Where the row can exist, the package refuses to run it.
    let imposter = create!(Tenant {
        slug: "Acme",
        name: "Imposter"
    })
    .await;
    if let Ok(imposter) = imposter {
        assert!(imposter.create_database().await.is_err());
        let ran = AssertUnwindSafe(imposter.run(names())).catch_unwind().await;
        assert!(ran.is_err());
    }

    app.get("/Acme/dashboard").await.assert_not_found();
    assert_eq!(acme.run(names()).await?, ["Rocket"]);

    Ok(())
}

#[laravel::test]
async fn a_header_cant_name_a_tenant_by_another_spelling() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_HEADER", "X-Tenant")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        tenant("acme").await?;

        // A row whose key breaks the rules exists, so only the rules keep the header from it.
        create!(Tenant {
            slug: "Loud",
            name: "Loud"
        })
        .await?;

        for key in ["Loud", "Acme", "acme ", "../acme", "acme/x", ""] {
            app.get("/api/whoami")
                .header("x-tenant", key)
                .await
                .assert_not_found();
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenants_job_waits_in_the_central_database() -> laravel::Result<()> {
    let app = common::configure_with([("QUEUE_CONNECTION", "database")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;

        // Workers look for jobs in the central database. Without the provider's setting, the
        // database queue would follow the tenant's connection.
        acme.run(async { RecordTenant.dispatch().await.map(drop) })
            .await?;

        assert_eq!(db::table("jobs").count().await?, 1);

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_failed_hook_can_run_as_the_jobs_tenant(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    let dispatched = acme.run(async { Explode.dispatch().await.map(drop) }).await;

    assert!(dispatched.is_err());
    assert_eq!(acme.run(names()).await?, ["failed as acme"]);
    assert!(names().await?.is_empty());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_handler_can_take_the_current_tenant(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    app.get("/settings")
        .for_tenant(&acme)
        .await
        .assert_ok()
        .assert_see("acme");
    app.get("/central/settings").await.assert_not_found();

    Ok(())
}

/// Runs only with `TENANCY_TEST_ISOLATION=schema`, on PostgreSQL.
#[laravel::test(app = common::create)]
async fn a_tenants_schema_is_all_its_connection_sees(app: Application) -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    async fn place() -> laravel::Result<(String, String)> {
        let rows = db::manager()
            .default_connection()?
            .query("select current_database(), current_schema()")
            .select()
            .await?;
        let row = rows.first().expect("a row");

        Ok((row.try_get(0)?, row.try_get(1)?))
    }

    let (central_database, central_schema) = place().await?;
    let (database, schema) = acme.run(place()).await?;
    // The tenant shares the central database, and has a schema of its own there.
    assert_eq!(database, central_database);
    assert_eq!(central_schema, "public");
    assert!(schema.starts_with("tenant_test_") && schema.ends_with("_acme"));

    // The central application's tables aren't on the tenant's search path, so a table name with
    // no schema in front of it can't reach them.
    let tenants = acme.run(async { db::table("tenants").count().await }).await;
    assert!(tenants.is_err());

    acme.drop_database().await?;
    // Its schema is gone, and the tenant with it.
    let gone = acme.try_run(names()).await;
    assert!(!matches!(gone, Ok(Ok(_))));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn central_leaves_the_tenant_behind_from_anywhere(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;

    acme.run(async {
        // On the central connection by hand, the context is still the tenant's.
        db::using_connection("central", async {
            tenancy::central(async {
                assert_eq!(here(), central());
                RecordTenant.dispatch().await.map(drop)
            })
            .await
        })
        .await
    })
    .await?;
    // On another tenant's connection by hand, `central` still means central.
    let place = db::using_connection(
        common::connection("globex"),
        tenancy::central(async { here() }),
    )
    .await;
    drop(globex);

    assert_eq!(place, central());
    assert_eq!(names().await?, ["ran as central"]);
    assert!(acme.run(names()).await?.is_empty());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenants_domain_cant_be_asked_for_another_tenants_path(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    tenant("globex").await?;

    app.get("/globex/dashboard")
        .for_tenant(&acme)
        .await
        .assert_not_found();
    app.get("/acme/dashboard")
        .for_tenant(&acme)
        .await
        .assert_ok();

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_host_with_a_trailing_dot_is_the_same_host(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let host = format!(
        "{}.{}.",
        acme.slug,
        laravel::config()
            .app
            .url
            .split_once("://")
            .map_or("", |(_, host)| host)
    );

    app.get("/whoami")
        .header("host", host)
        .await
        .assert_ok()
        .assert_see("acme");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn no_tenant_can_be_given_the_central_database(app: Application) -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|isolation| isolation != "database") {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    create!(Project { name: "Central" }).await?;
    // On a server, the harness names the central database after the test run.
    let central = match std::env::var("TENANCY_TEST_SERVER") {
        Ok(server) if server.starts_with("postgres") => {
            value("select current_database()".to_owned()).await?
        }
        Ok(_) => value("select database()".to_owned()).await?,
        Err(_) => "central".to_owned(),
    };

    // The central database under any spelling, and the databases a server keeps for itself.
    let names = [
        central.clone(),
        central.to_uppercase(),
        "postgres".to_owned(),
        "template1".to_owned(),
        "mysql".to_owned(),
        "information_schema".to_owned(),
    ];
    for (number, database) in names.into_iter().enumerate() {
        let imposter = create!(Tenant {
            slug: format!("imposter{number}"),
            name: database.to_string(),
            database: Some(database.to_string())
        })
        .await?;

        assert!(imposter.create_database().await.is_err(), "{database}");
        assert!(imposter.drop_database().await.is_err(), "{database}");
        assert!(imposter.try_run(names_of()).await.is_err(), "{database}");
    }

    // The central database is still there, with its row.
    assert_eq!(common::names().await?, ["Central"]);

    Ok(())
}

/// An app whose writes go to `DB_WRITE_URL`, which names another database than `DATABASE_URL`.
fn writing_elsewhere() -> Application {
    let directory = tempfile::tempdir().expect("a temporary directory").keep();
    let write = format!("sqlite://{}/primary.sqlite?mode=rwc", directory.display());

    common::create_from(common::configure().with_env("DB_WRITE_URL", write))
}

/// Runs on SQLite, where a write URL can name a database that's made when it's first used.
#[laravel::test(app = writing_elsewhere)]
async fn no_tenant_can_be_given_the_database_the_central_write_url_names(
    app: Application,
) -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    create!(Project { name: "Central" }).await?;

    let imposter = create!(Tenant {
        slug: "imposter".to_owned(),
        name: "Imposter".to_owned(),
        database: Some("primary".to_owned())
    })
    .await?;
    let error = imposter.create_database().await.expect_err("central");
    assert!(
        error.to_string().contains("central application's data"),
        "{error}"
    );
    assert!(imposter.try_run(names_of()).await.is_err());
    assert_eq!(common::names().await?, ["Central"]);

    Ok(())
}

/// Whether the tests run on PostgreSQL or MySQL with a database for each tenant: not a schema
/// each, and not SQLite's files.
fn a_database_each_on_a_server() -> bool {
    std::env::var("TENANCY_TEST_SERVER").is_ok()
        && std::env::var("TENANCY_TEST_ISOLATION")
            .ok()
            .is_none_or(|mode| mode == "database")
}

/// Makes a database, or schema, called `database`, runs `sql` in it, and leaves it behind with no
/// tenant, as a restored backup or a deleted tenant's database would be.
async fn leave_behind(slug: &str, database: &str, sql: &[&str]) -> laravel::Result<()> {
    let builder = create!(Tenant {
        slug: slug,
        name: slug,
        database: Some(database.to_owned())
    })
    .await?;
    builder.create_database().await?;
    for sql in sql {
        builder.run(execute(*sql)).await?;
    }

    builder.delete().await
}

#[laravel::test(app = common::create)]
async fn a_database_a_deleted_tenant_left_behind_never_reaches_the_next_owner_of_its_key(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let first = tenant("acme").await?;
    first
        .run(async { create!(Project { name: "Rocket" }).await })
        .await?;
    // Deleted without its database being dropped, so the database stays under the key's name.
    first.delete().await?;

    let next = create!(Tenant {
        slug: "acme",
        name: "Acme again"
    })
    .await?;
    for error in [
        next.create_database().await.expect_err("not made its own"),
        next.try_run(names_of()).await.expect_err("not run on"),
        next.drop_database().await.expect_err("not dropped for it"),
    ] {
        assert!(
            format!("{error:#}").contains("belongs to another tenant"),
            "{error:#}"
        );
    }
    let migrated = app.command("tenants:migrate --tenant acme").await;
    assert_ne!(migrated.exit_code(), 0);

    Ok(())
}

#[laravel::test]
async fn a_database_that_doesnt_say_whose_it_is_runs_only_once_adopted() -> laravel::Result<()> {
    // Checked every time work starts as the tenant, as in a new process.
    let app = common::configure_with([("TENANCY_CHECK_INTERVAL", "0")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        // As a database made before the package recorded whose each one is: its tables, and no
        // record. Taken away outside the tenant's pool: in a schema, from the central database.
        let schema = std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|mode| mode == "schema");
        if schema {
            let schema: Option<String> = acme
                .run(async {
                    db::manager()
                        .default_connection()?
                        .query("SELECT current_schema()")
                        .scalar()
                        .await
                })
                .await?;
            let sql = format!(
                "DROP TABLE \"{}\".tenancy_identity",
                schema.expect("a schema")
            );
            tenancy::central(execute(sql)).await?;
        } else {
            let config = db::manager().configuration(&common::connection("acme"))?;
            let own = db::manager().connect(config)?;
            let removed = own
                .query("DROP TABLE tenancy_identity")
                .statement()
                .await
                .map(drop);
            own.close().await;
            removed?;
        }

        let error = acme.try_run(names_of()).await.expect_err("not run on");
        assert!(
            format!("{error:#}").contains("tenants:adopt --tenant acme"),
            "{error:#}"
        );
        assert!(acme.create_database().await.is_err());
        assert!(acme.drop_database().await.is_err());

        app.command("tenants:adopt --tenant acme --force")
            .await
            .assert_successful();
        assert_eq!(acme.try_run(names_of()).await??, ["Rocket"]);

        Ok(())
    })
    .await
}

/// Runs `sql` on the tenant's record of whose its database is, as the application and outside
/// the tenant's pool, with `{table}` naming the record's table.
async fn on_record(tenant: &Tenant, sql: &str) -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|mode| mode == "schema") {
        let schema = tenant
            .run(value("SELECT current_schema()".to_owned()))
            .await?;
        let sql = sql.replace("{table}", &format!("\"{schema}\".tenancy_identity"));
        return tenancy::central(execute(sql)).await;
    }
    let postgres =
        std::env::var("TENANCY_TEST_SERVER").is_ok_and(|url| url.starts_with("postgres"));
    let table = if postgres {
        "public.tenancy_identity"
    } else {
        "tenancy_identity"
    };
    let config = db::manager().configuration(&common::connection(&tenant.slug))?;
    let own = db::manager().connect(config)?;
    let done = own
        .query(db::AssertSqlSafe(sql.replace("{table}", table)))
        .statement()
        .await
        .map(drop);
    own.close().await;

    done
}

#[laravel::test]
async fn a_record_that_names_its_tenant_twice_still_runs_but_one_naming_two_tenants_never_does()
-> laravel::Result<()> {
    // Checked every time work starts as the tenant, as in a new process.
    let app = common::configure_with([("TENANCY_CHECK_INTERVAL", "0")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        // As two `create_database()` calls at once can leave it.
        let again = format!("INSERT INTO {{table}} (tenant_id) VALUES ('{}')", acme.id);
        on_record(&acme, &again).await?;
        assert_eq!(acme.try_run(names_of()).await??, ["Rocket"]);

        // A record that names another tenant as well says nothing about whose the database is.
        on_record(&acme, "INSERT INTO {table} (tenant_id) VALUES ('999999')").await?;
        let error = acme.try_run(names_of()).await.expect_err("not run on");
        assert!(
            format!("{error:#}").contains("more than one tenant"),
            "{error:#}"
        );
        assert!(acme.drop_database().await.is_err());
        assert!(acme.create_database().await.is_err());

        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn creating_a_tenants_database_twice_at_once_leaves_it_working(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    for slug in ["acme", "globex", "initech"] {
        let tenant = create!(Tenant {
            slug: slug,
            name: slug
        })
        .await?;
        // One call may lose a race to the other, as a retried job and a sign-up can, but the
        // tenant is never left unable to run.
        let _ = tokio::join!(tenant.create_database(), tenant.create_database());
        tenant.create_database().await?;
        tenant
            .run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        assert_eq!(tenant.run(names_of()).await?, ["Rocket"]);
    }

    Ok(())
}

#[laravel::test(app = common::create)]
async fn tenants_adopt_never_takes_another_tenants_database_or_a_copy_of_the_central_one(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let (left, mirror) = ("left".to_owned(), "mirror".to_owned());
    // A database a deleted tenant left behind, with that tenant's data, and a copy of the
    // central database: what marks it is a tenants table.
    leave_behind(
        "former",
        &left,
        &["INSERT INTO projects (name) VALUES ('Secret')"],
    )
    .await?;
    leave_behind("copier", &mirror, &["CREATE TABLE tenants (id integer)"]).await?;

    for (slug, database, refusal) in [
        ("heir", &left, "belongs to another tenant"),
        ("twin", &mirror, "a copy of it"),
    ] {
        let tenant = create!(Tenant {
            slug: slug,
            name: slug,
            database: Some(database.clone())
        })
        .await?;
        let adopted = app
            .command(&format!("tenants:adopt --tenant {slug} --force"))
            .await;
        assert_ne!(adopted.exit_code(), 0, "{slug} was given {database}");
        adopted.assert_error_output_contains(refusal);
        // Nothing was written: the tenant still can't run on it.
        let error = tenant.try_run(names_of()).await.expect_err("not run on");
        assert!(format!("{error:#}").contains(refusal), "{error:#}");
    }

    Ok(())
}

/// Runs only on SQLite.
#[laravel::test(app = common::create)]
async fn a_tenants_sqlite_connection_cant_reach_another_database_file(
    app: Application,
) -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let central = tenancy::central(value(
        "SELECT file FROM pragma_database_list WHERE name = 'main'".to_owned(),
    ))
    .await?;
    let copy = tempfile::tempdir()?.keep().join("copy.sqlite");

    async fn ran(sql: String) -> bool {
        let connection = db::manager().default_connection().expect("a connection");
        connection
            .query(db::AssertSqlSafe(sql))
            .unprepared()
            .await
            .is_ok()
    }

    // Joining the central database to the tenant's connection, however it's written, or writing a
    // copy of the tenant's database somewhere else.
    for sql in [
        format!("ATTACH DATABASE '{central}' AS central"),
        format!("/* hi */ attach '{central}' as central"),
        format!("SELECT 1; ATTACH '{central}' AS central"),
        format!("VACUUM INTO '{}'", copy.display()),
    ] {
        assert!(!acme.run(ran(sql.clone())).await, "{sql} ran");
    }
    assert!(
        !acme
            .run(ran("SELECT count(*) FROM central.tenants".to_owned()))
            .await
    );
    assert!(!copy.exists());

    // Loading an extension could open any file too. SQLite turns the function off unless a
    // connection turns it on, and nothing in Laravel Rust does: this fails if that ever changes.
    let loaded = acme
        .run(async {
            let connection = db::manager().default_connection().expect("a connection");
            connection
                .query(db::AssertSqlSafe(
                    "SELECT load_extension('missing')".to_owned(),
                ))
                .unprepared()
                .await
        })
        .await;
    let error = loaded.expect_err("load_extension ran").to_string();
    assert!(error.contains("not authorized"), "{error}");

    // A column named after the words is ordinary.
    for sql in [
        "CREATE TABLE notes (attach text, detach text)",
        "INSERT INTO notes (attach) VALUES ('ATTACH DATABASE x AS y')",
        "SELECT attach, detach FROM notes",
    ] {
        assert!(acme.run(ran(sql.to_owned())).await, "{sql} was refused");
    }

    Ok(())
}

#[laravel::test(app = common::create)]
async fn no_tenant_can_use_a_copy_of_the_central_database(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let mut twin = tenant("twin").await?;
    let mut lodger = tenant("lodger").await?;
    // In a test, the package gives each stored name the test's own prefix, so they're cleaned up
    // with the run's other databases.
    let (mirror, spare) = ("mirror".to_owned(), "spare".to_owned());
    // What marks a database as the central one, or a copy of it, is a tenants table. This one
    // has no rows and few of the columns, as a backup from long ago would: nothing in it says
    // which tenants exist now.
    leave_behind("copier", &mirror, &["CREATE TABLE tenants (id integer)"]).await?;
    leave_behind("builder", &spare, &["CREATE TABLE renters (id integer)"]).await?;

    // The tenant's row is edited to point at the copy.
    update!(twin {
        database: Some(mirror.clone())
    })
    .await?;
    let error = twin
        .try_run(async {})
        .await
        .expect_err("the tenant is refused the copy");
    assert!(format!("{error:#}").contains("a copy of it"), "{error:#}");
    // Nor can the row get the copy dropped: it may as well be the central database itself.
    let error = twin
        .drop_database()
        .await
        .expect_err("the copy isn't dropped");
    assert!(format!("{error:#}").contains("a copy of it"), "{error:#}");
    let error = twin
        .try_run(async {})
        .await
        .expect_err("the copy is still there");
    assert!(format!("{error:#}").contains("a copy of it"), "{error:#}");

    // A database with no tenants table isn't taken for a copy of the central one. This one is
    // still refused: it's the database of the tenant that left it behind.
    update!(lodger {
        database: Some(spare.clone())
    })
    .await?;
    let error = lodger
        .try_run(execute("SELECT id FROM renters"))
        .await
        .expect_err("the database is another tenant's");
    assert!(!format!("{error:#}").contains("a copy of it"), "{error:#}");
    assert!(
        format!("{error:#}").contains("belongs to another tenant"),
        "{error:#}"
    );

    if a_database_each_on_a_server()
        && std::env::var("TENANCY_TEST_SERVER").is_ok_and(|server| server.starts_with("postgres"))
    {
        // A copy whose tables are in a schema of their own, as with `TENANCY_CENTRAL_SCHEMA`:
        // a query with no schema in front of it wouldn't find them.
        let tucked = "tucked".to_owned();
        leave_behind(
            "tucker",
            &tucked,
            &[
                "CREATE SCHEMA core",
                "CREATE TABLE core.tenants (id integer)",
            ],
        )
        .await?;
        update!(twin {
            database: Some(tucked.clone())
        })
        .await?;
        assert!(twin.try_run(async {}).await.is_err());
    }

    Ok(())
}

#[laravel::test]
async fn a_database_that_becomes_a_copy_of_the_central_one_is_refused_when_its_next_checked()
-> laravel::Result<()> {
    // Checked every time work starts as the tenant, instead of once a minute.
    let app = common::configure_with([("TENANCY_CHECK_INTERVAL", "0")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        // The central database is restored over the tenant's, while the tenant's pool is open.
        acme.run(execute("CREATE TABLE tenants (id integer)"))
            .await?;

        let error = acme
            .try_run(async {})
            .await
            .expect_err("the tenant is refused what its database has become");
        assert!(format!("{error:#}").contains("a copy of it"), "{error:#}");
        // The tenants around it carry on.
        assert!(globex.try_run(names_of()).await?.is_ok());

        // It runs again once its database is its own. Repaired from a connection of the test's
        // own: the tenant's pool takes queries only from the tenant's work, which can't run.
        tenancy::central(async {
            let config = db::manager().configuration(&common::connection("acme"))?;
            let repair = db::manager().connect(config)?;
            let dropped = repair.query("DROP TABLE tenants").statement().await;
            repair.close().await;
            dropped
        })
        .await?;
        assert_eq!(acme.try_run(names_of()).await??, ["Rocket"]);

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_tenant_whose_database_cant_be_checked_doesnt_run(
    app: Application,
) -> laravel::Result<()> {
    // SQLite makes a file that's missing, and a schema that's missing holds nothing, so only a
    // database on a server can be out of reach.
    if !a_database_each_on_a_server() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    // Its database was never made.
    let ghost = create!(Tenant {
        slug: "ghost",
        name: "Ghost"
    })
    .await?;

    // Work that runs no query of its own is still refused: nothing has shown that the tenant's
    // connection doesn't reach the central database.
    let error = ghost
        .try_run(async {})
        .await
        .expect_err("a database that can't be checked can't be used");
    assert!(
        format!("{error:#}").contains("couldn't be checked"),
        "{error:#}"
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn no_two_tenants_can_share_a_database(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let initech = tenant("initech").await?;
    // In a test, the package gives a stored name the test's own prefix, so it's cleaned up with
    // the run's other databases.
    let shared = "shared".to_owned();
    let acme = create!(Tenant {
        slug: "acme",
        name: "Acme",
        database: Some(shared.clone())
    })
    .await?;
    acme.create_database().await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;

    // Given the same database by its column, as a mistake or an edited row would.
    let globex = create!(Tenant {
        slug: "globex",
        name: "Globex",
        database: Some(shared.clone())
    })
    .await?;
    assert!(globex.create_database().await.is_err());
    assert!(globex.try_run(async {}).await.is_err());
    assert!(globex.drop_database().await.is_err());

    // Given the database another tenant has by its key, under the name the key gives it.
    let hooli = create!(Tenant {
        slug: "hooli",
        name: "Hooli",
        database: Some("tenant_initech".to_owned())
    })
    .await?;
    assert!(hooli.create_database().await.is_err());
    assert!(hooli.try_run(async {}).await.is_err());
    assert!(hooli.drop_database().await.is_err());

    // A server of the tenant's own doesn't make the name its own: one server can be written
    // many ways, so two spellings can't be told from two servers.
    let remote = create!(Tenant {
        slug: "remote",
        name: "Remote",
        database: Some(shared.clone())
    })
    .await?;
    assert!(remote.create_database().await.is_err());
    assert!(remote.try_run(async {}).await.is_err());
    assert!(remote.drop_database().await.is_err());

    // Neither tenant's data was touched.
    assert_eq!(acme.run(names_of()).await?, ["Rocket"]);
    assert!(initech.run(names_of()).await?.is_empty());

    Ok(())
}

#[laravel::test]
async fn two_tests_that_store_the_same_database_name_dont_share_a_database() -> laravel::Result<()>
{
    // Two applications, as two of an application's tests are, whose tenants both keep the name
    // `ledger` in their column.
    let mut databases = Vec::new();
    for product in ["Rocket", "Anvil"] {
        let app = common::create();
        let (database, seen) = app
            .scope(async || {
                app.command("migrate --force").await.assert_successful();
                let acme = create!(Tenant {
                    slug: "acme",
                    name: "Acme",
                    database: Some("ledger".to_owned())
                })
                .await?;
                acme.create_database().await?;
                acme.run(async { create!(Project { name: product }).await })
                    .await?;

                Ok::<_, laravel::Error>((
                    acme.run(database_name()).await?,
                    acme.run(names_of()).await?,
                ))
            })
            .await?;

        // The second test doesn't find what the first one left.
        assert_eq!(seen, [product]);
        databases.push(database);
    }

    // Each has the name its test gave it, which a later run cleans up like any tenant's.
    assert_ne!(databases[0], databases[1]);
    for database in &databases {
        assert!(
            database.starts_with("tenant_test_") && database.ends_with("-ledger"),
            "{database}"
        );
    }

    Ok(())
}

#[laravel::test(app = common::create)]
async fn no_two_tenants_can_run_under_one_key(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;
    let globex = tenant("globex").await?;

    // An application whose key column has no unique index, and a second row with `acme`'s key.
    let drop = match std::env::var("TENANCY_TEST_SERVER") {
        Ok(server) if server.starts_with("mysql") => "DROP INDEX tenants_slug_unique ON tenants",
        Ok(_) => "ALTER TABLE tenants DROP CONSTRAINT tenants_slug_unique",
        Err(_) => "DROP INDEX tenants_slug_unique",
    };
    execute(drop).await?;
    // It names a database of its own, so it doesn't even share the first row's pool.
    let twin = create!(Tenant {
        slug: "acme",
        name: "Twin",
        database: Some("elsewhere".to_owned())
    })
    .await?;

    // Found by creating its database: the first row isn't run again, though its pool was checked
    // a moment ago, because this process knows now that its key isn't its own.
    assert!(twin.create_database().await.is_err());
    assert!(acme.try_run(async {}).await.is_err());
    // The second row would get the first one's connection, and its database with it.
    let error = twin
        .try_run(async {})
        .await
        .expect_err("a second tenant can't run under the key");
    assert!(format!("{error:#}").contains("more than one"), "{error:#}");
    assert!(twin.drop_database().await.is_err());
    // Tenants whose keys are their own carry on.
    assert!(globex.try_run(names_of()).await?.is_ok());

    twin.delete().await?;
    assert_eq!(acme.run(names_of()).await?, ["Rocket"]);

    Ok(())
}

#[laravel::test]
async fn a_replica_thats_behind_cant_hide_the_tenant_a_database_belongs_to() -> laravel::Result<()>
{
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        // Shown with two SQLite files. The queries are the same on every server.
        return Ok(());
    }
    // The central database's reads go to a replica that has the tables and none of the rows, as
    // one that's fallen behind has for the tenants saved since.
    let directory = tempfile::tempdir().expect("a temporary directory").keep();
    let replica = format!("sqlite://{}/replica.sqlite?mode=rwc", directory.display());
    let reads = replica.clone();
    let app = common::create_from(common::configure().with_config(move |config, _| {
        let central = config
            .database
            .connections
            .get_mut("central")
            .expect("the central connection");
        central.read = Some(laravel::config::database::Endpoint::new(reads.clone()));
        central.sticky = false;
    }));

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let behind = db::manager().connect(ConnectionConfig::new(replica))?;
        behind
            .query(
                "CREATE TABLE tenants (id integer primary key, slug text, name text, \
                 database text, closes_at text, created_at text, updated_at text)",
            )
            .statement()
            .await?;
        behind.close().await;

        let acme = create!(Tenant {
            slug: "acme",
            name: "Acme",
            database: Some("tenant_shared".to_owned())
        })
        .await?;
        acme.create_database().await?;
        let globex = create!(Tenant {
            slug: "globex",
            name: "Globex",
            database: Some("tenant_shared".to_owned())
        })
        .await?;
        let twin = create!(Tenant {
            slug: "globex",
            name: "Twin"
        })
        .await;

        // The replica knows neither tenant. The writer does.
        assert!(globex.create_database().await.is_err());
        assert!(globex.try_run(async {}).await.is_err());
        assert!(globex.drop_database().await.is_err());
        assert!(twin.is_err(), "the key's unique index is on the writer");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn no_connection_of_the_applications_can_pass_for_a_tenants_pool() -> laravel::Result<()> {
    // Queries on tenants' pools are told apart by the connection's name, so a connection of the
    // application's with a name like one would have its queries refused, or taken for a tenant's.
    let elsewhere = tempfile::tempdir().expect("a temporary directory").keep();
    let url = format!("sqlite://{}/elsewhere.sqlite?mode=rwc", elsewhere.display());
    let app = common::create_from(common::configure().with_config(move |config, _| {
        config
            .database
            .add_connection("tenant_acme#1", ConnectionConfig::new(url));
    }));

    let error = app
        .boot()
        .await
        .expect_err("the application refuses to boot");
    assert!(
        format!("{error:#}").contains("`tenant_acme#1`"),
        "{error:#}"
    );

    Ok(())
}

#[laravel::test]
async fn no_tenant_can_be_given_a_connection_the_application_configures() -> laravel::Result<()> {
    // The application has a connection of its own with the name `acme`'s would have.
    let elsewhere = tempfile::tempdir().expect("a temporary directory").keep();
    let url = format!("sqlite://{}/elsewhere.sqlite?mode=rwc", elsewhere.display());
    let app = common::create_from(common::configure().with_config(move |config, _| {
        config
            .database
            .add_connection("tenant_acme", ConnectionConfig::new(url));
    }));

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = create!(Tenant {
            slug: "acme",
            name: "acme"
        })
        .await?;
        let globex = tenant("globex").await?;

        let error = acme
            .try_run(names_of())
            .await
            .expect_err("acme can't use the application's connection");
        assert!(
            format!("{error:?}").contains("already configures"),
            "{error:?}"
        );
        // A tenant whose connection name is free still runs.
        assert!(globex.try_run(names_of()).await.is_ok());

        Ok(())
    })
    .await
}

async fn names_of() -> laravel::Result<Vec<String>> {
    common::names().await
}

#[laravel::test(app = common::create)]
async fn a_test_can_seed_a_tenants_session(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    // A seeded session says which tenant it belongs to, as a real one does.
    let recalled = app
        .get("/recall")
        .with_tenant_session(&acme, serde_json::json!({ "secret": "seeded" }))
        .for_tenant(&acme)
        .await;
    assert_eq!(recalled.text(), "seeded");

    // One that names the tenant's key without its primary key, as a session from before the
    // package recorded primary keys does, could be a deleted tenant's that had the key.
    let replaced = app
        .get("/recall")
        .with_session(serde_json::json!({ "_tenant": "acme", "secret": "seeded" }))
        .for_tenant(&acme)
        .await;
    assert_eq!(replaced.text(), "");

    // One that doesn't say is taken for a session from somewhere else.
    let replaced = app
        .get("/recall")
        .with_session(serde_json::json!({ "secret": "seeded" }))
        .for_tenant(&acme)
        .await;
    assert_eq!(replaced.text(), "");

    Ok(())
}

#[laravel::test]
async fn only_so_many_tenants_keep_a_connection_open() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_MAX_OPEN_TENANTS", "2")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let open = || {
            db::manager()
                .connection_names()
                .into_iter()
                .filter(|name| name.starts_with("tenant_"))
                .filter_map(|name| name.split_once('#').map(|(tenant, _)| tenant.to_owned()))
                .collect::<Vec<_>>()
        };
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        // Work that's still running as `acme` while other tenants come and go.
        let (started, waiting) = tokio::sync::oneshot::channel::<()>();
        let (finish, finished) = tokio::sync::oneshot::channel::<()>();
        // The task is handed back still running, which is the point: it outlives `run`.
        #[allow(clippy::async_yields_async)]
        let busy = acme.run(async {
            laravel::task::spawn(async {
                let _ = started.send(());
                let _ = finished.await;

                names().await
            })
        });
        let busy = busy.await;
        let _ = waiting.await;

        for slug in ["globex", "initech", "umbrella", "hooli"] {
            let other = tenant(slug).await?;
            assert!(other.run(names()).await?.is_empty());
            assert!(open().len() <= 2, "{:?}", open());
            // The tenant with work in flight is never the one whose connection closes.
            assert!(open().contains(&"tenant_acme".to_owned()));
        }

        let _ = finish.send(());
        assert_eq!(busy.await.expect("no panic")?, ["Rocket"]);

        // A tenant whose connection was closed opens it again when it's next used.
        let globex = common::Tenant::query()
            .filter(common::Tenant::slug.eq("globex"))
            .first_or_fail()
            .await?;
        assert!(globex.run(names()).await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn one_bad_tenant_neednt_stop_the_rest(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenant("acme").await?;
    create!(Tenant {
        slug: "Not A Key",
        name: "Broken"
    })
    .await?;

    let mut outcomes = Vec::new();
    for tenant in Tenant::query().order_by(Tenant::id).get().await? {
        outcomes.push(tenant.try_run(async { here() }).await.is_ok());
    }

    assert_eq!(outcomes, [true, false]);

    Ok(())
}

/// The name of the database, or schema, the caller's connection uses.
async fn database_name() -> laravel::Result<String> {
    if std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|mode| mode == "schema") {
        return value("select current_schema()".to_owned()).await;
    }
    match std::env::var("TENANCY_TEST_SERVER") {
        Ok(server) if server.starts_with("postgres") => {
            value("select current_database()".to_owned()).await
        }
        Ok(_) => value("select database()".to_owned()).await,
        Err(_) => {
            let file =
                value("select file from pragma_database_list where name = 'main'".to_owned())
                    .await?;
            let name = file.rsplit('/').next().unwrap_or_default();

            Ok(name.trim_end_matches(".sqlite").to_owned())
        }
    }
}

/// Runs `sql` on the caller's connection, and returns its first value as text.
async fn value(sql: String) -> laravel::Result<String> {
    let rows = db::manager()
        .default_connection()?
        .query(db::AssertSqlSafe(sql))
        .select()
        .await?;

    rows.first().expect("a row").try_get(0)
}

async fn execute(sql: impl Into<String>) -> laravel::Result<()> {
    db::manager()
        .default_connection()?
        .query(db::AssertSqlSafe(sql.into()))
        .statement()
        .await
        .map(drop)
}

#[laravel::test]
async fn the_public_schema_cant_be_on_a_tenants_search_path() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_SEARCH_PATH", "extensions,public")]);

    // A tenant that's missing a table would read the central table of the same name, so the
    // application doesn't start.
    let booted = AssertUnwindSafe(app.scope(async || {}))
        .catch_unwind()
        .await;
    assert!(booted.is_err());

    Ok(())
}

/// Runs only with `TENANCY_TEST_ISOLATION=schema`, on PostgreSQL.
#[laravel::test]
async fn a_tenant_sees_the_schemas_added_to_its_search_path() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_SEARCH_PATH", "extensions")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // What an extension installed in a schema of its own would provide.
        execute("create schema extensions").await?;
        execute(
            "create function extensions.shout(text) returns text language sql \
             as 'select upper($1)'",
        )
        .await?;
        let acme = tenant("acme").await?;

        let shouted = acme.run(value("select shout('rocket')".to_owned())).await?;
        assert_eq!(shouted, "ROCKET");
        // The central tables are still out of reach by name.
        let tenants = acme.run(async { db::table("tenants").count().await }).await;
        assert!(tenants.is_err());

        Ok(())
    })
    .await
}

/// Runs only with `TENANCY_TEST_ISOLATION=schema`, on PostgreSQL.
#[laravel::test]
async fn a_tenants_own_role_cant_reach_another_schema() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_SCHEMA_ROLES", "true")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        let schema = |tenant| async move {
            let tenant: &Tenant = tenant;

            tenant
                .run(value("select current_schema()".to_owned()))
                .await
        };
        let (ours, theirs) = (schema(&acme).await?, schema(&globex).await?);

        // The tenant's connection runs as a role named after its schema.
        assert_eq!(
            acme.run(value("select current_user".to_owned())).await?,
            ours
        );
        assert_eq!(acme.run(names()).await?, ["Rocket"]);
        // Naming another tenant's schema, or the central one, outright is refused by PostgreSQL.
        let other = acme
            .run(value(format!("select name from \"{theirs}\".projects")))
            .await;
        let central = acme
            .run(value("select slug from public.tenants".to_owned()))
            .await;
        assert!(other.is_err());
        assert!(central.is_err());

        // The role goes with the schema.
        acme.drop_database().await?;
        let roles = value(format!(
            "select count(*)::text from pg_roles where rolname = '{ours}'"
        ))
        .await?;
        assert_eq!(roles, "0");

        Ok(())
    })
    .await
}

/// What a tenant's connection reaches after each statement that resets a PostgreSQL session,
/// run on the one connection its pool has: another tenant's schema, and the central tenants table.
async fn reached_after_resets(acme: &Tenant, theirs: &str) -> laravel::Result<Vec<String>> {
    let mut reached = Vec::new();
    for reset in [
        "RESET ROLE",
        "RESET ALL",
        "DISCARD ALL",
        "RESET SESSION AUTHORIZATION",
        "SET ROLE NONE",
    ] {
        let theirs = theirs.to_owned();
        let found = acme
            .run(async move {
                // Refused or not, the reset is tried first.
                let _ = execute(reset).await;
                let other =
                    value(format!("select count(*)::text from \"{theirs}\".projects")).await;
                let central = value("select count(*)::text from public.tenants".to_owned()).await;

                (other.is_ok(), central.is_ok())
            })
            .await;
        if found.0 {
            reached.push(format!("{reset}: another tenant's schema"));
        }
        if found.1 {
            reached.push(format!("{reset}: the central tenants table"));
        }
    }

    Ok(reached)
}

#[laravel::test]
async fn a_tenants_shared_login_can_reset_its_role_without_login_roles() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    // The documented limit of `TENANCY_SCHEMA_ROLES` on its own: the connection signs in as your
    // application's role, which can become every tenant's, and can go back to itself.
    let app = common::configure_with([
        ("TENANCY_SCHEMA_ROLES", "true"),
        ("TENANCY_MAX_CONNECTIONS", "1"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let theirs = globex
            .run(value("select current_schema()".to_owned()))
            .await?;

        let reached = reached_after_resets(&acme, &theirs).await?;
        assert!(!reached.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn with_login_roles_a_tenant_cant_reset_its_way_out_of_its_schema() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([
        ("TENANCY_SCHEMA_ROLES", "true"),
        ("TENANCY_SCHEMA_USERS", "true"),
        ("TENANCY_MAX_CONNECTIONS", "1"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        let ours = acme
            .run(value("select current_schema()".to_owned()))
            .await?;
        let theirs = globex
            .run(value("select current_schema()".to_owned()))
            .await?;

        // The connection signs in as the tenant's own role, so there's no other role to go
        // back to.
        let users = acme
            .run(value(
                "select session_user || ',' || current_user".to_owned(),
            ))
            .await?;
        assert_eq!(users, format!("{ours},{ours}"));
        assert_eq!(acme.run(names()).await?, ["Rocket"]);

        let reached = reached_after_resets(&acme, &theirs).await?;
        assert!(reached.is_empty(), "{reached:?}");
        // After all of that, the tenant still works, and sees its own data and no one else's.
        let seen = acme.run(names()).await?;
        assert!(!seen.contains(&"Reactor".to_owned()), "{seen:?}");

        // The role can't sign in once the tenant is gone.
        acme.drop_database().await?;
        let roles = value(format!(
            "select count(*)::text from pg_roles where rolname = '{ours}'"
        ))
        .await?;
        assert_eq!(roles, "0");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn with_login_roles_a_tenant_never_takes_over_a_role_it_didnt_make() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([
        ("TENANCY_SCHEMA_ROLES", "true"),
        ("TENANCY_SCHEMA_USERS", "true"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let ours = acme
            .run(value("select current_schema()".to_owned()))
            .await?;
        let prefix = ours.strip_suffix("acme").expect("the prefix").to_owned();
        let password = |role: String| async move {
            value(format!(
                "select coalesce(rolpassword, '') from pg_authid where rolname = '{role}'"
            ))
            .await
        };

        // A role that signs in, in the package's namespace, that the package didn't make.
        let theirs = format!("{prefix}reporting");
        execute(format!("create role \"{theirs}\" login password 'theirs'")).await?;
        let before = password(theirs.clone()).await?;
        let insider = create!(Tenant {
            slug: "insider",
            name: theirs.to_string(),
            database: Some("tenant_reporting".to_owned())
        })
        .await?;
        let created = insider.create_database().await;
        let ran = insider.try_run(async {}).await;
        let dropped = insider.drop_database().await;
        let after = password(theirs.clone()).await?;
        let kept = value(format!(
            "select count(*)::text from pg_roles where rolname = '{theirs}'"
        ))
        .await?;
        execute(format!("drop role \"{theirs}\"")).await?;
        assert!(created.is_err());
        assert!(ran.is_err());
        assert!(dropped.is_err());
        // Its password wasn't touched, and it's still there.
        assert_eq!(before, after);
        assert_eq!(kept, "1");

        // The role of a deleted tenant, left behind, isn't a later tenant's with the same key.
        let left = format!("{prefix}leftover");
        execute(format!("create role \"{left}\" nologin")).await?;
        execute(format!(
            "comment on role \"{left}\" is 'tenancy: the role of the tenant 999999'"
        ))
        .await?;
        execute(format!("alter role \"{left}\" login")).await?;
        let later = create!(Tenant {
            slug: "leftover",
            name: "Later",
        })
        .await?;
        let created = later.create_database().await;
        execute(format!("drop role \"{left}\"")).await?;
        assert!(created.is_err());

        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test]
async fn with_login_roles_the_server_never_sees_a_password_and_migrate_sets_it_again()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([
        ("TENANCY_SCHEMA_ROLES", "true"),
        ("TENANCY_SCHEMA_USERS", "true"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        let ours = acme
            .run(value("select current_schema()".to_owned()))
            .await?;

        // The role's password, as PostgreSQL stores it, is a SCRAM verifier: the password the
        // package worked out never reached the server.
        let stored = value(format!(
            "select rolpassword from pg_authid where rolname = '{ours}'"
        ))
        .await?;
        assert!(stored.starts_with("SCRAM-SHA-256$4096:"), "{stored}");

        // `tenants:migrate` sets it again, so a role whose password has drifted signs in again.
        execute(format!("alter role \"{ours}\" password 'drifted'")).await?;
        app.command("tenants:migrate").await.assert_successful();
        assert_ne!(
            value(format!(
                "select rolpassword from pg_authid where rolname = '{ours}'"
            ))
            .await?,
            stored
        );
        assert_eq!(acme.run(names()).await?, ["Rocket"]);

        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test]
async fn with_login_roles_dropping_a_tenant_ends_its_connections_in_other_processes()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([
        ("TENANCY_SCHEMA_ROLES", "true"),
        ("TENANCY_SCHEMA_USERS", "true"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let ours = acme
            .run(value("select current_schema()".to_owned()))
            .await?;

        // A connection signed in as the tenant's role that this process's pools know nothing
        // about, as another process's would be.
        execute(format!("alter role \"{ours}\" password 'elsewhere'")).await?;
        let database = value("select current_database()".to_owned()).await?;
        let server = std::env::var("TENANCY_TEST_SERVER").expect("a server");
        let host = server
            .rsplit_once('@')
            .map_or(server.trim_start_matches("postgres://"), |(_, host)| host)
            .trim_end_matches('/');
        let mut config =
            ConnectionConfig::new(format!("postgres://{ours}:elsewhere@{host}/{database}"));
        config.max_connections = 1;
        let elsewhere = db::manager().connect(config)?;
        let rows = elsewhere
            .query("select current_user::text")
            .select()
            .await?;
        let signed_in: String = rows.first().expect("a row").try_get(0)?;
        assert_eq!(signed_in, ours);

        acme.drop_database().await?;

        // The connection was ended with the role, and the role can't sign in again.
        assert!(
            elsewhere.query("select 1").select().await.is_err(),
            "a connection as a deleted tenant's role outlived it"
        );
        elsewhere.close().await;

        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test]
async fn a_role_left_behind_by_another_tenant_is_never_taken_over() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_SCHEMA_ROLES", "true")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let ours = acme
            .run(value("select current_schema()".to_owned()))
            .await?;
        let prefix = ours.strip_suffix("acme").expect("the prefix").to_owned();
        // A role that can't sign in, marked as an earlier tenant's, under the name the next
        // tenant with the key `globex` would use.
        let left = format!("{prefix}globex");
        execute(format!("create role \"{left}\" nologin")).await?;
        execute(format!(
            "comment on role \"{left}\" is 'tenancy: the role of the tenant 999999'"
        ))
        .await?;

        let error = tenant("globex")
            .await
            .expect_err("the role is another tenant's");
        assert!(format!("{error:#}").contains(&left), "{error:#}");
        // Still the earlier tenant's, untouched.
        assert_eq!(
            value(format!(
                "select shobj_description(oid, 'pg_authid') from pg_roles where rolname = '{left}'"
            ))
            .await?,
            "tenancy: the role of the tenant 999999"
        );
        execute(format!("drop role \"{left}\"")).await?;

        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test]
async fn an_unmarked_role_is_only_taken_as_the_tenants_when_it_owns_just_the_tenants_schema()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([
        ("TENANCY_SCHEMA_ROLES", "true"),
        ("TENANCY_SCHEMA_USERS", "true"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        create!(Project { name: "Central" }).await?;
        let acme = tenant("acme").await?;
        let ours = acme
            .run(value("select current_schema()".to_owned()))
            .await?;
        let prefix = ours.strip_suffix("acme").expect("the prefix").to_owned();

        // A role that can't sign in and has no powers, but was granted the central projects:
        // a reporting group someone made under a name a tenant could be given.
        let reporting = format!("{prefix}globex");
        execute(format!("create role \"{reporting}\" nologin")).await?;
        execute(format!("grant select on projects to \"{reporting}\"")).await?;
        let globex = create!(Tenant {
            slug: "globex",
            name: "Globex"
        })
        .await?;
        let error = globex
            .create_database()
            .await
            .expect_err("the role reaches central data");
        assert!(format!("{error:#}").contains(&reporting), "{error:#}");
        let can_sign_in = value(format!(
            "select rolcanlogin::text from pg_roles where rolname = '{reporting}'"
        ))
        .await?;
        assert_eq!(can_sign_in, "false");
        execute(format!("revoke select on projects from \"{reporting}\"")).await?;
        // Without the grant it still owns no schema of its own, so it's no tenant's either.
        let error = globex
            .create_database()
            .await
            .expect_err("the role owns no schema");
        assert!(format!("{error:#}").contains(&reporting), "{error:#}");
        execute(format!("drop role \"{reporting}\"")).await?;

        // A tenant's own role from before roles were marked, which couldn't sign in, owns the
        // tenant's schema: it's still the tenant's, and is marked as it's used again.
        execute(format!("comment on role \"{ours}\" is null")).await?;
        execute(format!("alter role \"{ours}\" nologin password null")).await?;
        app.command("tenants:migrate").await.assert_successful();
        assert_eq!(
            value(format!(
                "select shobj_description(oid, 'pg_authid') from pg_roles where rolname = '{ours}'"
            ))
            .await?,
            format!("tenancy: the role of the tenant {}", acme.id)
        );

        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test]
async fn a_tenants_role_is_dropped_only_while_no_other_process_is_working_on_it()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_SCHEMA_ROLES", "true")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let ours = acme
            .run(value("select current_schema()".to_owned()))
            .await?;

        // Another process making or dropping the same role holds its lock, on a session of its
        // own.
        let database = value("select current_database()".to_owned()).await?;
        let server = std::env::var("TENANCY_TEST_SERVER").expect("a server");
        let mut config =
            ConnectionConfig::new(format!("{}/{database}", server.trim_end_matches('/')));
        config.max_connections = 1;
        let other = db::manager().connect(config)?;
        let lock = format!("hashtext('tenancy: the role {ours}')");
        other
            .query(db::AssertSqlSafe(format!(
                "select pg_advisory_lock({lock})::text"
            )))
            .select()
            .await?;

        let dropping = {
            let acme = acme.clone();
            laravel::task::spawn(async move { acme.drop_database().await })
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        let schemas = format!("select count(*)::text from pg_namespace where nspname = '{ours}'");
        assert_eq!(value(schemas.clone()).await?, "1", "the drop didn't wait");

        other
            .query(db::AssertSqlSafe(format!(
                "select pg_advisory_unlock({lock})::text"
            )))
            .select()
            .await?;
        other.close().await;
        dropping.await.expect("no panic")?;
        assert_eq!(value(schemas).await?, "0");

        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test]
async fn a_twin_that_names_a_role_it_didnt_make_stops_the_first_tenant_too() -> laravel::Result<()>
{
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_SCHEMA_ROLES", "true")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let ours = acme
            .run(value("select current_schema()".to_owned()))
            .await?;
        let prefix = ours.strip_suffix("acme").expect("the prefix").to_owned();
        let theirs = format!("{prefix}reporting");
        execute(format!("create role \"{theirs}\" login")).await?;
        execute("ALTER TABLE tenants DROP CONSTRAINT tenants_slug_unique").await?;
        // A second row with `acme`'s key, naming a role that can sign in: in this test,
        // `tenant_reporting` is the schema, and so the role, `theirs`.
        let twin = create!(Tenant {
            slug: "acme",
            name: "Twin",
            database: Some("tenant_reporting".to_owned())
        })
        .await?;

        let twin_ran = twin.try_run(async {}).await;
        // The first row's pool was checked a moment ago, but the key isn't its own any more.
        let acme_ran = acme.try_run(async {}).await;
        execute(format!("drop role \"{theirs}\"")).await?;
        let error = twin_ran.expect_err("the twin is refused");
        assert!(format!("{error:#}").contains("more than one"), "{error:#}");
        assert!(acme_ran.is_err());

        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test]
async fn a_tenant_cant_become_a_role_it_didnt_make() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_SCHEMA_ROLES", "true")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let ours = acme
            .run(value("select current_schema()".to_owned()))
            .await?;
        let prefix = ours.strip_suffix("acme").expect("the prefix").to_owned();

        // A role that isn't the package's, in the package's namespace: it can sign in.
        let theirs = format!("{prefix}reporting");
        execute(format!("create role \"{theirs}\" login")).await?;
        // In this test, `tenant_reporting` is the schema, and so the role, `theirs`.
        let insider = create!(Tenant {
            slug: "insider",
            name: theirs.to_string(),
            database: Some("tenant_reporting".to_owned())
        })
        .await?;
        // Its connection would become the role, which it mustn't, even without its schema made.
        let ran = AssertUnwindSafe(insider.run(value("select current_user".to_owned())))
            .catch_unwind()
            .await;
        let created = insider.create_database().await;
        let dropped = insider.drop_database().await;
        let kept = value(format!(
            "select count(*)::text from pg_roles where rolname = '{theirs}'"
        ))
        .await;
        execute(format!("drop role \"{theirs}\"")).await?;
        assert!(ran.is_err());
        assert!(created.is_err());
        assert!(dropped.is_err());
        assert_eq!(kept?, "1");

        // A role outside the namespace, such as the one the application signs in as, can't be
        // named at all.
        let user = value("select current_user".to_owned()).await?;
        for (slug, role) in [("outsider", "reporting"), ("owner", user.as_str())] {
            let outsider = create!(Tenant {
                slug: slug,
                name: role.to_string(),
                database: Some(role.to_string())
            })
            .await?;
            assert!(outsider.create_database().await.is_err());
            assert!(outsider.drop_database().await.is_err());
            let ran = AssertUnwindSafe(outsider.run(names())).catch_unwind().await;
            assert!(ran.is_err());
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_request_that_writes_is_refused_with_another_tenants_session() -> laravel::Result<()> {
    let app = common::configure_with([("SESSION_DRIVER", "cookie")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let remembered = app.get("/remember").for_tenant(&acme).await;

        // Its own tenant takes the session, forgery token and all.
        app.post("/record")
            .with_cookies_from(&remembered)
            .for_tenant(&acme)
            .await
            .assert_ok();
        // Another tenant refuses to act on it, as it would a stale forgery token.
        app.post("/record")
            .with_cookies_from(&remembered)
            .for_tenant(&globex)
            .await
            .assert_status(403)
            .assert_header("x-csrf-error", "token-mismatch");
        assert!(globex.run(names()).await?.is_empty());
        // A request with no session of its own is still welcome.
        app.post("/record").for_tenant(&globex).await.assert_ok();

        Ok(())
    })
    .await
}

/// Runs only with `TENANCY_TEST_ISOLATION=schema`, on PostgreSQL.
#[laravel::test]
async fn a_schema_on_the_search_path_cant_be_a_tenants() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_SEARCH_PATH", "extensions")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        execute("create schema extensions").await?;
        let imposter = create!(Tenant {
            slug: "imposter",
            name: "extensions",
        database: Some("extensions".to_owned())
        })
        .await?;

        assert!(imposter.create_database().await.is_err());
        assert!(imposter.drop_database().await.is_err());
        let schemas = value(
            "select count(*)::text from information_schema.schemata where schema_name = 'extensions'"
                .to_owned(),
        )
        .await?;
        assert_eq!(schemas, "1");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_renamed_tenant_keeps_its_data_in_a_test_that_refreshes_the_database()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_err() {
        return Ok(());
    }
    let app = common::configure_refreshed();

    // A tenant whose database is named in its column, as a pending tenant's is, keeps it when
    // its key changes. Each pool of a refreshed test is a transaction that never commits, so a
    // new pool for the new key wouldn't see the tables and rows the old one wrote.
    app.scope(async || {
        let mut acme = create!(Tenant {
            slug: "acme",
            name: "Acme",
            database: Some("ledger".to_owned())
        })
        .await?;
        acme.create_database().await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        let globex = tenant("globex").await?;
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;

        acme.rename("acme-corp").await?;
        assert_eq!(acme.run(names()).await?, ["Rocket"]);
        assert_eq!(globex.run(names()).await?, ["Reactor"]);

        // A new tenant that takes the old key gets a database of its own, not the renamed one's.
        let newcomer = tenant("acme").await?;
        assert!(newcomer.run(names()).await?.is_empty());
        assert_eq!(acme.run(names()).await?, ["Rocket"]);

        Ok(())
    })
    .await
}

/// Runs only with `TENANCY_TEST_ISOLATION=schema`, on PostgreSQL.
#[laravel::test]
async fn schema_tenants_share_a_refreshed_test_database() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_refreshed();

    app.scope(async || {
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        assert_eq!(acme.run(names()).await?, ["Rocket"]);
        assert!(globex.run(names()).await?.is_empty());
        // The tenants' schemas are in the copy of the database the test runs on.
        assert_eq!(
            acme.run(value("select current_database()".to_owned()))
                .await?,
            value("select current_database()".to_owned()).await?
        );

        Ok(())
    })
    .await
}

/// Runs only with `TENANCY_TEST_ISOLATION=schema`, on PostgreSQL.
#[laravel::test]
async fn the_central_application_can_live_in_a_schema_of_its_own() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    // With the central tables out of `public`, `public` can be on a tenant's search path, which
    // is where extensions are installed unless you say otherwise.
    let app = common::configure_with([
        ("TENANCY_CENTRAL_SCHEMA", "central"),
        ("TENANCY_SEARCH_PATH", "public"),
    ]);

    app.scope(async || {
        // The schema is made for a database that's new, so its first migration can run.
        app.command("migrate --force").await.assert_successful();
        create!(Project { name: "Central" }).await?;
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        // The central tables are in `central`, each tenant's in its own, and `public` is empty.
        assert_eq!(
            value("select current_schema()".to_owned()).await?,
            "central"
        );
        assert_eq!(names().await?, ["Central"]);
        assert_eq!(acme.run(names()).await?, ["Rocket"]);
        let public = value(
            "select count(*)::text from information_schema.tables where table_schema = 'public'"
                .to_owned(),
        )
        .await?;
        assert_eq!(public, "0");
        // A tenant still sees what's in `public`, and not the central tables.
        execute(
            "create function public.shout(text) returns text language sql \
             as 'select upper($1)'",
        )
        .await?;
        assert_eq!(
            acme.run(value("select shout('rocket')".to_owned())).await?,
            "ROCKET"
        );
        let tenants = acme.run(async { db::table("tenants").count().await }).await;
        assert!(tenants.is_err());

        // No tenant can be given the central schema, by whatever name it has.
        let imposter = create!(Tenant {
            slug: "imposter",
            name: "central",
            database: Some("central".to_owned())
        })
        .await?;
        assert!(imposter.create_database().await.is_err());
        assert!(imposter.drop_database().await.is_err());
        assert_eq!(names().await?, ["Central"]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_queue_that_would_follow_a_tenants_connection_stops_the_application()
-> laravel::Result<()> {
    // A database queue added in the application's own configuration, after the provider pointed
    // the ones it could see at the central connection.
    let builder = common::configure().with_config(|config, _| {
        config
            .queue
            .add_connection("imports", laravel::config::queue::DatabaseQueue::new());
    });
    let app = common::create_from(builder);

    // A tenant's jobs on it would wait in the tenant's database, where no worker looks.
    let booted = AssertUnwindSafe(app.scope(async || {}))
        .catch_unwind()
        .await;
    assert!(booted.is_err());

    Ok(())
}

/// With Laravel's `refresh_database`, on a server, and a database for each tenant. On MySQL, a
/// tenant's migrations can't run in the transaction the test's connection is kept in.
#[laravel::test]
async fn tenants_with_databases_work_in_a_refreshed_test_database() -> laravel::Result<()> {
    let on_a_server = std::env::var("TENANCY_TEST_SERVER").is_ok();
    let by_database =
        !std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|isolation| isolation != "database");
    if !on_a_server || !by_database {
        return Ok(());
    }
    let app = common::configure_refreshed();

    app.scope(async || {
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        assert_eq!(acme.run(names()).await?, ["Rocket"]);
        assert!(globex.run(names()).await?.is_empty());
        app.get("/projects")
            .for_tenant(&acme)
            .await
            .assert_ok()
            .assert_see("Rocket");
        // A row a migration wrote is there too, for each tenant.
        for tenant in [&acme, &globex] {
            let settings = tenant
                .run(async { db::table("settings").count().await })
                .await?;
            assert_eq!(settings, 1);
        }

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_migration_that_writes_rows_writes_them_for_its_tenant(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;

    // Each tenant's migrations wrote the tenant's own row, and no other's.
    for tenant in [&acme, &globex] {
        let settings = tenant
            .run(async { db::table("settings").count().await })
            .await?;
        assert_eq!(settings, 1);
    }

    Ok(())
}

/// Whether the tests run on a MySQL or MariaDB server, with a database for each tenant.
fn on_mysql_databases() -> bool {
    let server = std::env::var("TENANCY_TEST_SERVER").unwrap_or_default();
    let isolation = std::env::var("TENANCY_TEST_ISOLATION").unwrap_or_default();

    (server.starts_with("mysql:") || server.starts_with("mariadb:"))
        && matches!(isolation.as_str(), "" | "database")
}

/// Runs only on MySQL or MariaDB, with a database for each tenant.
#[laravel::test]
async fn a_tenants_database_user_reaches_no_other_database() -> laravel::Result<()> {
    if !on_mysql_databases() {
        return Ok(());
    }

    // Without users of their own, every tenant's connection signs in as the application, which
    // can name any database on the server. With them, the server refuses.
    for (setting, separate) in [("false", false), ("true", true)] {
        let app = common::configure_with([("TENANCY_DATABASE_USERS", setting)]);
        app.scope(async || {
            app.command("migrate --force").await.assert_successful();
            // A query log, as an application keeps one.
            let logged = Arc::new(Mutex::new(Vec::<String>::new()));
            let log = Arc::clone(&logged);
            db::listen(move |query| {
                log.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(query.sql.clone());
            });
            let central = value("SELECT DATABASE()".to_owned()).await?;
            let acme = tenant("acme").await?;
            let globex = tenant("globex").await?;
            globex
                .run(async { create!(Project { name: "Reactor" }).await })
                .await?;
            let globex_database = globex.run(value("SELECT DATABASE()".to_owned())).await?;

            async fn reaches(sql: String) -> bool {
                let rows = db::manager()
                    .default_connection()
                    .expect("a connection")
                    .query(db::AssertSqlSafe(sql))
                    .select()
                    .await;

                rows.is_ok()
            }

            for database in [&globex_database, &central] {
                let sql = format!("SELECT name FROM `{database}`.projects");
                assert_eq!(
                    acme.run(reaches(sql)).await,
                    !separate,
                    "with TENANCY_DATABASE_USERS={setting}, acme reaching `{database}`"
                );
            }
            // The password is written into the statements that set it, which the log never sees.
            let logged = logged
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            assert!(!logged.is_empty(), "the query log heard nothing at all");
            assert!(
                !logged.iter().any(|sql| sql.contains("IDENTIFIED BY")),
                "a tenant's password reached the query log"
            );
            // The tenant's own database still works, migrations and all.
            assert_eq!(acme.run(async { Project::query().count().await }).await?, 0);

            // MySQL reads `_` in a granted database's name as any one character, so a grant on
            // `a_b`'s database would also cover `a1b`'s, were it written as it reads.
            let underscored = tenant("a_b").await?;
            let other = tenant("a1b").await?;
            let other_database = other.run(value("SELECT DATABASE()".to_owned())).await?;
            let sql = format!("SELECT name FROM `{other_database}`.projects");
            assert_eq!(
                underscored.run(reaches(sql)).await,
                !separate,
                "with TENANCY_DATABASE_USERS={setting}, a_b reaching a1b's database"
            );

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// Whether the tests run on a PostgreSQL server, with a database for each tenant.
fn on_postgres_databases() -> bool {
    let server = std::env::var("TENANCY_TEST_SERVER").unwrap_or_default();
    let isolation = std::env::var("TENANCY_TEST_ISOLATION").unwrap_or_default();

    server.starts_with("postgres") && matches!(isolation.as_str(), "" | "database")
}

/// Runs only on PostgreSQL, with a database for each tenant.
#[laravel::test]
async fn a_tenants_postgresql_role_can_manage_nothing_beyond_its_own_database()
-> laravel::Result<()> {
    if !on_postgres_databases() {
        return Ok(());
    }

    // Without roles of their own, every tenant's connection signs in as the application, which
    // owns every tenant's database and can change it. With them, the server refuses.
    for (setting, separate) in [("false", false), ("true", true)] {
        let app = common::configure_with([("TENANCY_DATABASE_USERS", setting)]);
        app.scope(async || {
            app.command("migrate --force").await.assert_successful();
            let logged = Arc::new(Mutex::new(Vec::<String>::new()));
            let log = Arc::clone(&logged);
            db::listen(move |query| {
                log.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(query.sql.clone());
            });
            let central = value("SELECT current_database()".to_owned()).await?;
            let central_user = value("SELECT current_user::text".to_owned()).await?;
            let acme = tenant("acme").await?;
            let globex = tenant("globex").await?;
            let globex_database = globex.run(database_name()).await?;
            let acme_database = acme.run(database_name()).await?;

            async fn allowed(sql: String) -> bool {
                db::manager()
                    .default_connection()
                    .expect("a connection")
                    .query(db::AssertSqlSafe(sql))
                    .statement()
                    .await
                    .is_ok()
            }

            for (what, sql) in [
                (
                    "change another tenant's database",
                    format!("ALTER DATABASE \"{globex_database}\" SET work_mem = '8MB'"),
                ),
                (
                    "change the central database",
                    format!("ALTER DATABASE \"{central}\" SET work_mem = '8MB'"),
                ),
                (
                    "change the application's role",
                    format!("ALTER ROLE \"{central_user}\" SET work_mem = '8MB'"),
                ),
                (
                    "create a database",
                    format!("CREATE DATABASE \"{acme_database}_extra\""),
                ),
            ] {
                assert_eq!(
                    acme.run(allowed(sql)).await,
                    !separate,
                    "with TENANCY_DATABASE_USERS={setting}, acme could {what}"
                );
            }
            for sql in [
                format!("ALTER DATABASE \"{globex_database}\" RESET work_mem"),
                format!("ALTER DATABASE \"{central}\" RESET work_mem"),
                format!("ALTER ROLE \"{central_user}\" RESET work_mem"),
                format!("DROP DATABASE IF EXISTS \"{acme_database}_extra\""),
            ] {
                execute(sql).await?;
            }
            let reaches_globex = acme
                .run(value(format!(
                    "SELECT has_database_privilege(current_user, '{globex_database}', 'CONNECT')::text"
                )))
                .await?;
            assert_eq!(reaches_globex, if separate { "false" } else { "true" });

            if separate {
                // The tenant's tables are its role's own, and its migrations ran as it.
                let owner = acme
                    .run(value(
                        "SELECT tableowner::text FROM pg_tables WHERE tablename = 'projects'"
                            .to_owned(),
                    ))
                    .await?;
                assert_eq!(owner, acme_database);
                acme.run(async { create!(Project { name: "Rocket" }).await })
                    .await?;
                assert_eq!(acme.run(names_of()).await?, ["Rocket"]);
                // The record of whose the database is isn't the role's to read or change.
                assert!(
                    acme.try_run(execute("DELETE FROM tenancy_identity"))
                        .await?
                        .is_err()
                );
                // The role goes with its database.
                acme.drop_database().await?;
                let left = value(format!(
                    "SELECT count(*)::text FROM pg_roles WHERE rolname = '{acme_database}'"
                ))
                .await?;
                assert_eq!(left, "0");
            }
            let logged = logged
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            assert!(!logged.is_empty(), "the query log heard nothing at all");
            assert!(
                !logged.iter().any(|sql| sql.contains("PASSWORD")),
                "a tenant's password verifier reached the query log"
            );

            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

/// Runs only on PostgreSQL, with a database for each tenant.
#[laravel::test]
async fn turning_postgresql_roles_on_hands_an_existing_database_to_its_tenant()
-> laravel::Result<()> {
    if !on_postgres_databases() {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_DATABASE_USERS", "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        let database = acme.run(database_name()).await?;
        // As a database made before the setting was on: everything in it is the application's.
        let server = std::env::var("TENANCY_TEST_SERVER").expect("a server");
        let mut config =
            ConnectionConfig::new(format!("{}/{database}", server.trim_end_matches('/')));
        config.max_connections = 1;
        let own = db::manager().connect(config)?;
        let taken = async {
            for table in ["projects", "migrations"] {
                own.query(db::AssertSqlSafe(format!(
                    "ALTER TABLE {table} OWNER TO CURRENT_USER"
                )))
                .statement()
                .await?;
            }
            Ok::<_, laravel::Error>(())
        }
        .await;
        own.close().await;
        taken?;
        assert!(acme.try_run(names_of()).await?.is_err());

        app.command("tenants:migrate --tenant acme --force")
            .await
            .assert_successful();
        assert_eq!(acme.try_run(names_of()).await??, ["Rocket"]);

        Ok::<_, laravel::Error>(())
    })
    .await
}

/// Runs only on PostgreSQL, with a database for each tenant.
#[laravel::test]
async fn no_tenant_gets_a_postgresql_role_while_every_role_may_create_in_the_central_database()
-> laravel::Result<()> {
    if !on_postgres_databases() {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_DATABASE_USERS", "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // As on a server upgraded from PostgreSQL 14, which keeps the old default for the
        // databases it had.
        execute("GRANT CREATE ON SCHEMA public TO PUBLIC").await?;
        let acme = create!(Tenant {
            slug: "acme",
            name: "acme"
        })
        .await?;
        let error = acme.create_database().await.expect_err("no role given");
        assert!(
            format!("{error:#}").contains("REVOKE CREATE ON SCHEMA public FROM PUBLIC"),
            "{error:#}"
        );

        execute("REVOKE CREATE ON SCHEMA public FROM PUBLIC").await?;
        acme.create_database().await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        assert_eq!(acme.run(names_of()).await?, ["Rocket"]);

        Ok::<_, laravel::Error>(())
    })
    .await
}

/// Runs only on PostgreSQL, with a database for each tenant.
#[laravel::test]
async fn a_record_a_tenants_postgresql_role_forges_is_never_read() -> laravel::Result<()> {
    if !on_postgres_databases() {
        return Ok(());
    }
    let app = common::configure_with([
        ("TENANCY_DATABASE_USERS", "true"),
        ("TENANCY_CHECK_INTERVAL", "0"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let central_user = value("SELECT current_user::text".to_owned()).await?;
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        // The tenant's role may make schemas in its database. One named after the application's
        // role comes first on the application's search path there.
        for sql in [
            format!("CREATE SCHEMA \"{central_user}\""),
            format!(
                "CREATE TABLE \"{central_user}\".tenancy_identity (tenant_id varchar(255) NOT NULL)"
            ),
            format!("INSERT INTO \"{central_user}\".tenancy_identity VALUES ('999999')"),
        ] {
            acme.run(execute(sql)).await?;
        }

        assert_eq!(acme.try_run(names_of()).await??, ["Rocket"]);
        acme.drop_database().await?;

        Ok::<_, laravel::Error>(())
    })
    .await
}

/// Runs only on PostgreSQL, with a database for each tenant.
#[laravel::test]
async fn a_tenants_postgresql_role_granted_rights_elsewhere_still_goes_with_its_database()
-> laravel::Result<()> {
    if !on_postgres_databases() {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_DATABASE_USERS", "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let central = value("SELECT current_database()".to_owned()).await?;
        let acme = tenant("acme").await?;
        let role = acme.run(database_name()).await?;
        execute(format!(
            "GRANT CONNECT ON DATABASE \"{central}\" TO \"{role}\""
        ))
        .await?;

        acme.drop_database().await?;
        let left = value(format!(
            "SELECT count(*)::text FROM pg_roles WHERE rolname = '{role}'"
        ))
        .await?;
        assert_eq!(left, "0");
        // So the next tenant given the key gets a role of its own.
        acme.delete().await?;
        let next = tenant("acme").await?;
        next.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        assert_eq!(next.run(names_of()).await?, ["Rocket"]);

        Ok::<_, laravel::Error>(())
    })
    .await
}

/// Runs only on PostgreSQL, with a database for each tenant.
#[laravel::test]
async fn a_postgresql_role_a_deleted_tenant_left_behind_never_goes_to_the_next_owner_of_its_key()
-> laravel::Result<()> {
    if !on_postgres_databases() {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_DATABASE_USERS", "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let database = acme.run(database_name()).await?;
        // Its database dropped by hand and its row deleted, but its role left.
        execute(format!("DROP DATABASE \"{database}\" WITH (FORCE)")).await?;
        acme.delete().await?;

        let next = create!(Tenant {
            slug: "acme",
            name: "Acme again"
        })
        .await?;
        let error = next
            .create_database()
            .await
            .expect_err("not given the role");
        assert!(
            format!("{error:#}").contains("isn't one the package made for this tenant"),
            "{error:#}"
        );
        assert!(!matches!(next.try_run(names_of()).await, Ok(Ok(_))));

        for sql in [
            format!("DROP DATABASE IF EXISTS \"{database}\" WITH (FORCE)"),
            format!("DROP OWNED BY \"{database}\""),
            format!("DROP ROLE \"{database}\""),
        ] {
            execute(sql).await?;
        }

        Ok::<_, laravel::Error>(())
    })
    .await
}

/// Runs only on PostgreSQL, with a database for each tenant.
#[laravel::test]
async fn a_tenants_postgresql_role_reads_and_makes_nothing_in_the_central_database()
-> laravel::Result<()> {
    if !on_postgres_databases() {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_DATABASE_USERS", "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let central = value("SELECT current_database()".to_owned()).await?;
        let acme = tenant("acme").await?;
        let database = acme.run(database_name()).await?;

        // The tenant's own sign-in, pointed at the central database, which every role may
        // connect to unless you close it.
        let mut config = db::manager().configuration(&common::connection("acme"))?;
        config.read = None;
        config.write = None;
        config.max_connections = 1;
        if let Source::Url(url) = &mut config.source {
            let at = url
                .rfind(&format!("/{database}"))
                .expect("the database in the URL")
                + 1;
            url.replace_range(at..at + database.len(), &central);
        }
        let intruder = db::manager().connect(config)?;
        let signed_in: laravel::Result<Option<String>> =
            intruder.query("SELECT current_user::text").scalar().await;
        let read = intruder.query("SELECT name FROM projects").select().await;
        let tenants = intruder.query("SELECT id FROM tenants").select().await;
        let made = intruder
            .query("CREATE TABLE public.intruders (id integer)")
            .statement()
            .await;
        intruder.close().await;

        assert_eq!(signed_in?.as_deref(), Some(database.as_str()));
        assert!(read.is_err(), "the tenant's role read the central projects");
        assert!(tenants.is_err(), "the tenant's role read the tenants table");
        assert!(made.is_err(), "the tenant's role made a table in central");

        Ok::<_, laravel::Error>(())
    })
    .await
}

/// The major version of the `pg_dump` on the path, if there's one.
fn pg_dump_version() -> Option<u32> {
    let output = std::process::Command::new("pg_dump")
        .arg("--version")
        .output()
        .ok()?;
    let version = String::from_utf8_lossy(&output.stdout);
    let number = version.split_whitespace().nth(2)?;

    number.split('.').next()?.parse().ok()
}

/// Runs only on PostgreSQL, with a database for each tenant, where a `pg_dump` at least as new
/// as the server is on the path.
#[laravel::test]
async fn a_tenants_schema_is_dumped_with_postgresql_roles_on() -> laravel::Result<()> {
    if !on_postgres_databases() {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_DATABASE_USERS", "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let server: u32 = value("SHOW server_version_num".to_owned())
            .await?
            .parse()
            .expect("a version number");
        if pg_dump_version().is_none_or(|version| version < server / 10_000) {
            eprintln!("Skipped: no `pg_dump` as new as the server is on the path");
            return Ok(());
        }
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        let path = tempfile::tempdir()?.keep().join("tenant-schema.sql");

        app.command(&format!(
            "tenants:dump --tenant acme --path {}",
            path.display()
        ))
        .await
        .assert_successful();
        let dump = std::fs::read_to_string(&path)?;
        assert!(dump.contains("CREATE TABLE public.projects"), "{dump}");
        assert!(dump.contains("create_projects_table"));
        assert!(!dump.contains("Rocket"));

        Ok::<_, laravel::Error>(())
    })
    .await
}

/// A connection to the test server's `postgres` database as the test server's own account.
fn test_server_admin() -> laravel::Result<db::Connection> {
    let server = std::env::var("TENANCY_TEST_SERVER").expect("a server");
    let mut config = ConnectionConfig::new(format!("{}/postgres", server.trim_end_matches('/')));
    config.max_connections = 1;
    let manager = db::DatabaseManager::new(
        &laravel::config::database::Database::default(),
        env!("CARGO_MANIFEST_DIR"),
    );

    manager.connect(config)
}

/// Runs only on PostgreSQL, with a database for each tenant. The test server's account is a
/// superuser, which PostgreSQL lets do anything, so the application here signs in as an ordinary
/// role the test makes.
#[laravel::test]
async fn an_ordinary_application_role_gives_tenants_roles_but_never_a_database_it_cant_close()
-> laravel::Result<()> {
    if !on_postgres_databases() {
        return Ok(());
    }
    let server = std::env::var("TENANCY_TEST_SERVER").expect("a server");
    let (scheme, rest) = server
        .trim_end_matches('/')
        .split_once("://")
        .expect("a URL");
    let host = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
    let process = std::process::id();
    let (role, owner) = (
        format!("tenancy_test_app_{process}"),
        format!("tenancy_test_owner_{process}"),
    );
    let central = format!("tenancy_central_{process}_ordinary");
    let admin = test_server_admin()?;
    for sql in [
        format!("CREATE ROLE \"{role}\" LOGIN CREATEDB CREATEROLE PASSWORD 'ordinary'"),
        format!("CREATE ROLE \"{owner}\" NOLOGIN"),
    ] {
        admin.query(db::AssertSqlSafe(sql)).statement().await?;
    }

    let app = common::configure()
        .with_envs([
            ("TENANCY_DATABASE_USERS", "true"),
            ("TENANCY_ISOLATION", "database"),
        ])
        .with_env(
            "DATABASE_URL",
            format!("{scheme}://{role}:ordinary@{host}/{central}"),
        )
        .create();
    let tested = AssertUnwindSafe(app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // No superuser is needed to give tenants roles of their own.
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        assert_eq!(acme.run(names_of()).await?, ["Rocket"]);
        let database = acme.run(database_name()).await?;
        assert_eq!(
            acme.run(value("SELECT current_user::text".to_owned()))
                .await?,
            database
        );

        // The database is given to another role, which opens it to every role again. The
        // application's role may no longer take that away, and PostgreSQL only warns.
        for sql in [
            format!("ALTER DATABASE \"{database}\" OWNER TO \"{owner}\""),
            format!("GRANT CONNECT, TEMPORARY, CREATE ON DATABASE \"{database}\" TO \"{role}\""),
            format!("GRANT CONNECT ON DATABASE \"{database}\" TO PUBLIC"),
        ] {
            admin.query(db::AssertSqlSafe(sql)).statement().await?;
        }
        let error = acme.create_database().await.expect_err("not left open");
        assert!(
            format!("{error:#}").contains("couldn't be closed"),
            "{error:#}"
        );

        Ok::<_, laravel::Error>(())
    }))
    .catch_unwind()
    .await;
    drop(app);

    // Whatever happened, a panic included, what the test made goes: the databases the two roles
    // own, the tenants' roles the application's role was made a member of, then the two roles.
    let made = format!(
        "SELECT 'DROP DATABASE IF EXISTS ' || quote_ident(datname) || ' WITH (FORCE)' \
         FROM pg_database WHERE pg_get_userbyid(datdba) IN ('{role}', '{owner}') \
         UNION ALL SELECT 'DROP ROLE IF EXISTS ' || quote_ident(r.rolname) \
         FROM pg_auth_members m JOIN pg_roles r ON r.oid = m.roleid \
         JOIN pg_roles a ON a.oid = m.member WHERE a.rolname = '{role}'"
    );
    let mut cleanup = Vec::new();
    for row in admin.query(db::AssertSqlSafe(made)).select().await?.iter() {
        cleanup.push(row.try_get::<String>(0)?);
    }
    cleanup.extend([
        format!("DROP DATABASE IF EXISTS \"{central}\" WITH (FORCE)"),
        format!("DROP OWNED BY \"{owner}\""),
        format!("DROP ROLE IF EXISTS \"{owner}\""),
        format!("DROP OWNED BY \"{role}\""),
        format!("DROP ROLE IF EXISTS \"{role}\""),
    ]);
    for sql in cleanup {
        if let Err(error) = admin
            .query(db::AssertSqlSafe(sql.clone()))
            .statement()
            .await
        {
            eprintln!("Couldn't clean up with `{sql}`: {error:#}");
        }
    }
    admin.close().await;

    match tested {
        Ok(tested) => tested,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// Runs only on MySQL or MariaDB, with a database for each tenant.
#[laravel::test]
async fn a_tenant_cant_take_over_an_account_it_didnt_make() -> laravel::Result<()> {
    if !on_mysql_databases() {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_DATABASE_USERS", "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let central_user =
            value("SELECT SUBSTRING_INDEX(CURRENT_USER(), '@', 1)".to_owned()).await?;
        // A tenant's database named after the account the application signs in as, and one
        // outside `TENANCY_DATABASE_PREFIX`, where any other account might be.
        for (slug, database) in [
            ("taker", central_user.clone()),
            ("stray", "elsewhere".to_owned()),
        ] {
            let tenant = create!(Tenant {
                slug: slug,
                name: database.to_string(),
                database: Some(database.to_string())
            })
            .await?;
            assert!(
                tenant.create_database().await.is_err(),
                "the tenant `{slug}` was given the MySQL user `{database}`"
            );
        }
        // The application's own account is untouched, and still signs in.
        assert_eq!(value("SELECT 'still here'".to_owned()).await?, "still here");
        let fresh = db::manager().default_connection()?;
        assert!(fresh.query("SELECT 1").select().await.is_ok());

        Ok::<_, laravel::Error>(())
    })
    .await
}

/// Runs only on MySQL or MariaDB, with a database for each tenant.
#[laravel::test]
async fn a_database_whose_user_is_gone_can_still_be_dropped() -> laravel::Result<()> {
    if !on_mysql_databases() {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_DATABASE_USERS", "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let database = acme.run(database_name()).await?;
        // As after a `CREATE USER` that failed, or before `tenants:migrate` made the user.
        execute(format!("DROP USER '{database}'@'%'")).await?;

        // Looked at as the user that drops it, so the missing user doesn't keep it.
        acme.drop_database().await?;
        let left = value(format!(
            "SELECT CAST(count(*) AS CHAR) FROM information_schema.schemata WHERE schema_name = '{database}'"
        ))
        .await?;
        assert_eq!(left, "0");

        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test]
async fn database_users_need_a_server_and_a_database_for_each_tenant() -> laravel::Result<()> {
    if on_mysql_databases() || on_postgres_databases() {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_DATABASE_USERS", "true")]);

    let booted = AssertUnwindSafe(app.scope(async || {}))
        .catch_unwind()
        .await;
    assert!(booted.is_err());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenants_asset_is_served_only_to_that_tenant(app: Application) -> laravel::Result<()> {
    let _disk = laravel::storage::manager().fake("local")?;
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    for (tenant, logo) in [(&acme, "acme's logo"), (&globex, "globex's logo")] {
        tenant
            .run(async {
                laravel::storage::put(&tenancy::storage::path("public/logo.png"), logo).await?;
                // A file of the tenant's own, outside the folder that's served.
                laravel::storage::put(&tenancy::storage::path("invoice.pdf"), "private").await
            })
            .await?;
    }

    app.get("/tenancy/assets/logo.png")
        .for_tenant(&acme)
        .await
        .assert_ok()
        .assert_see("acme's logo");
    app.get("/tenancy/assets/logo.png")
        .for_tenant(&globex)
        .await
        .assert_ok()
        .assert_see("globex's logo");
    // Inside a `/{tenant}` prefix, where the route has a parameter besides the file's.
    app.get("/acme/assets/logo.png")
        .await
        .assert_ok()
        .assert_see("acme's logo");
    // Only the public folder is served: not even the tenant gets its other files this way.
    app.get("/tenancy/assets/invoice.pdf")
        .for_tenant(&acme)
        .await
        .assert_not_found();
    // No tenant's files are served on a central domain.
    app.get("/tenancy/assets/tenants/acme/logo.png")
        .await
        .assert_not_found();
    // Nor can a path climb out of the tenant's directory into another's.
    for path in [
        "/tenancy/assets/../globex/logo.png",
        "/tenancy/assets/..%2Fglobex%2Flogo.png",
        "/tenancy/assets/.%2F..%2Fglobex%2Flogo.png",
        "/tenancy/assets/.laravel-storage-upload",
    ] {
        app.get(path).for_tenant(&acme).await.assert_not_found();
    }

    Ok(())
}

/// Runs only on SQLite, whose dump needs no client but `sqlite3`.
#[laravel::test(app = common::create)]
async fn a_tenants_schema_is_dumped_without_its_data(app: Application) -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("tenant-schema.sql");

    app.command(&format!(
        "tenants:dump --tenant acme --path {}",
        path.display()
    ))
    .await
    .assert_successful();

    let dump = std::fs::read_to_string(&path)?;
    assert!(dump.contains("CREATE TABLE `projects`"));
    assert!(dump.contains("create_projects_table"));
    // Every new tenant is built from the dump, so no tenant's rows may be in it.
    assert!(!dump.contains("Rocket"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_search_finds_only_the_tenants_rows(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    // A search that strayed to the central database, or to another tenant's, would find these.
    create!(Project {
        name: "Rocket (central)"
    })
    .await?;
    acme.run(async {
        create!(Project {
            name: "Rocket (acme)"
        })
        .await
    })
    .await?;
    globex
        .run(async {
            create!(Project {
                name: "Rocket (globex)"
            })
            .await
        })
        .await?;

    async fn search() -> laravel::Result<Vec<String>> {
        Ok(common::SearchedProject::search("Rocket")
            .get()
            .await?
            .into_iter()
            .map(|project| project.name)
            .collect())
    }

    assert_eq!(acme.run(search()).await?, ["Rocket (acme)"]);
    assert_eq!(globex.run(search()).await?, ["Rocket (globex)"]);

    Ok(())
}

#[laravel::test]
async fn an_internal_error_doesnt_tell_a_client_how_tenants_are_kept() -> laravel::Result<()> {
    let app = common::configure_with([("APP_DEBUG", "false")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // A database name no tenant may have: the package refuses it, with a message for
        // developers that names it.
        let acme = create!(Tenant {
            slug: "acme",
            name: "not a name",
            database: Some("not a name".to_owned())
        })
        .await?;

        let response = app
            .get("/projects")
            .header("Accept", "application/json")
            .for_tenant(&acme)
            .await;
        response.assert_server_error();
        // With debug off, the client is told no more than that the server failed.
        response.assert_dont_see("not a name");
        response.assert_see("Server Error");

        Ok(())
    })
    .await
}

/// Waits for a decision, on a token that belongs to the tenant that started it.
#[derive(laravel::queue::Queueable)]
pub struct AwaitDecision;

#[laravel::workflow::workflow(name = "tests.await-decision")]
impl AwaitDecision {
    async fn handle(self, run: &laravel::workflow::Run) -> laravel::Result<()> {
        let _approved: bool = run.wait_for(tenancy::workflow::token("decision")).await?;

        Ok(())
    }
}

#[laravel::test]
async fn a_tenant_finds_only_its_own_workflow_runs() -> laravel::Result<()> {
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("WORKFLOW_STORE", "database"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        let start = || async { tenancy::workflow::start(AwaitDecision).await };
        let ours = acme.run(start()).await?;
        let theirs = globex.run(start()).await?;
        let central = start().await?;
        // The runs reach their waits.
        app.command("queue:work --stop-when-empty").await;

        let find = |id| async move {
            tenancy::workflow::find(id)
                .await
                .map(|run| run.map(|run| run.id()))
        };
        assert_eq!(acme.run(find(ours)).await?, Some(ours));
        assert_eq!(acme.run(find(theirs)).await?, None);
        assert_eq!(acme.run(find(central)).await?, None);
        assert_eq!(find(ours).await?, None);
        assert_eq!(find(central).await?, Some(central));

        // Each run waits on its own tenant's token, and one tenant's token finds only its run.
        let waiting = || async {
            tenancy::workflow::waiting_for(tenancy::workflow::token("decision"))
                .await
                .map(|run| run.map(|run| run.id()))
        };
        assert_eq!(acme.run(waiting()).await?, Some(ours));
        assert_eq!(globex.run(waiting()).await?, Some(theirs));
        assert_eq!(waiting().await?, Some(central));
        assert_ne!(
            acme.run(async { tenancy::workflow::token("decision") })
                .await,
            "decision"
        );

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn work_still_running_when_its_tenant_is_deleted_never_reaches_the_next_owner_of_the_key(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let first = tenant("acme").await?;
    first
        .run(async { create!(Project { name: "Old" }).await })
        .await?;

    // Work bound to the first `acme` that's still running, as a slow job or a streamed export
    // would be, when the tenant is deleted.
    let (started, waiting) = tokio::sync::oneshot::channel::<()>();
    let (finish, finished) = tokio::sync::oneshot::channel::<()>();
    #[allow(clippy::async_yields_async)]
    let straggler = first.run(async {
        laravel::task::spawn(async {
            let _ = started.send(());
            let _ = finished.await;

            let names = names().await;
            let current = Tenant::current().await.map(|tenant| tenant.map(|t| t.id));

            (names, current)
        })
    });
    let straggler = straggler.await;
    let _ = waiting.await;

    // The row is replaced outside the package while work is running. An ordinary drop
    // now waits for that work in every isolation mode.
    Tenant::query().delete().await?;
    let second = create!(Tenant {
        slug: "acme",
        name: "Next",
        database: Some("tenant_acme_next".to_owned())
    })
    .await?;
    second.create_database().await?;
    assert_ne!(first.id, second.id);
    second
        .run(async { create!(Project { name: "Secret" }).await })
        .await?;

    let _ = finish.send(());
    let (names, current) = straggler.await.expect("no panic");

    // The first tenant's work fails: it never reads the second tenant's data, or takes the
    // second tenant for its own.
    assert!(names.is_err(), "{names:?}");
    assert!(current.is_err(), "{current:?}");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn work_that_names_a_tenant_without_its_primary_key_isnt_taken_for_central(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenant("acme").await?;

    // Work that carries a tenant's key and not its primary key, as a forged or damaged job
    // would. It's neither that tenant's nor central, so it gets no central token.
    laravel::context::add_hidden("tenancy.tenant", "acme");
    let token = std::panic::catch_unwind(|| tenancy::workflow::token("decision"));

    assert!(token.is_err(), "it was given the token {token:?}");

    Ok(())
}

#[laravel::test]
async fn a_tenant_isnt_dropped_while_its_work_still_holds_its_database() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_DROP_WAIT", "1")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        // Work as `acme` with a transaction open, that goes on past the wait.
        let (started, waiting) = tokio::sync::oneshot::channel::<()>();
        let (finish, finished) = tokio::sync::oneshot::channel::<()>();
        let busy = acme.run(async {
            db::transaction(async |_| {
                create!(Project { name: "Busy" }).await?;
                let _ = started.send(());
                let _ = finished.await;

                Ok(())
            })
            .await
        });
        let dropped = async {
            let _ = waiting.await;
            let first = acme.drop_database().await;
            let _ = finish.send(());

            first
        };
        let (busy, first) = futures_util::join!(busy, dropped);

        // The drop gave up, and left the database as it was.
        let error = first.expect_err("the drop waits for the work, and gives up");
        assert!(
            format!("{error:#}").contains("TENANCY_DROP_WAIT"),
            "{error:#}"
        );
        busy?;
        assert_eq!(acme.run(names()).await?, ["Rocket", "Busy"]);

        // With the work done, it goes ahead.
        acme.drop_database().await?;

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenant_given_a_deleted_tenants_key_inherits_nothing_left_under_its_names()
-> laravel::Result<()> {
    // A cache store, a disk, and a broadcast server that every tenant shares.
    let app = common::configure_with([
        ("CACHE_STORE", "memory"),
        ("BROADCAST_CONNECTION", "reverb"),
        ("REVERB_APP_ID", "1"),
        ("REVERB_APP_KEY", "key"),
        ("REVERB_APP_SECRET", "secret"),
    ]);
    app.scope(async || {
        let _disk = laravel::storage::manager().fake("local")?;
        app.command("migrate --force").await.assert_successful();
        let first = tenant("acme").await?;

        // The first `acme` leaves things behind: a cache entry, a file, and a spent throttle.
        first
            .run(async {
                laravel::cache::put(&tenancy::cache::key("report"), "Old", 1.hours()).await?;
                laravel::storage::put(&tenancy::storage::path("invoice.pdf"), "Old").await
            })
            .await?;
        for _ in 0..2 {
            app.get("/throttled").for_tenant(&first).await.assert_ok();
        }
        let old_names = first
            .run(async {
                (
                    tenancy::redis::key("visits"),
                    tenancy::broadcast::channel("orders"),
                )
            })
            .await;

        // The tenant is deleted, and its key given to a new customer.
        first.drop_database().await?;
        Tenant::query().delete().await?;
        let second = tenant("acme").await?;
        assert_ne!(first.id, second.id);

        let (report, invoice, new_names) = second
            .run(async {
                Ok::<_, laravel::Error>((
                    laravel::cache::get::<String>(&tenancy::cache::key("report")).await?,
                    laravel::storage::exists(&tenancy::storage::path("invoice.pdf")).await?,
                    (
                        tenancy::redis::key("visits"),
                        tenancy::broadcast::channel("orders"),
                    ),
                ))
            })
            .await?;
        assert_eq!(report, None);
        assert!(!invoice);
        assert_ne!(old_names.0, new_names.0);
        assert_ne!(old_names.1, new_names.1);
        // The first tenant's requests don't count against the second's.
        app.get("/throttled").for_tenant(&second).await.assert_ok();
        // Nor can a page left open on the first tenant's channel be authorized to listen on.
        app.post("/broadcasting/auth")
            .header("sec-fetch-site", "same-origin")
            .form([
                ("socket_id", "1234.5678"),
                ("channel_name", &format!("private-{}", old_names.1)),
            ])
            .for_tenant(&second)
            .await
            .assert_forbidden();

        Ok(())
    })
    .await
}

/// Registers a finish callback that records, once the current work is done, which tenant it ran
/// as, in whichever database it reaches.
fn record_on_finish(label: &'static str) {
    laravel::context::on_finish(move || async move {
        let name = tenancy::key().unwrap_or_else(|| "central".to_owned());
        create!(Project {
            name: format!("{label} finished as {name}")
        })
        .await?;

        Ok(())
    });
}

#[laravel::test(app = common::create)]
async fn a_finish_callback_from_a_tenants_request_runs_as_that_tenant(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    // Laravel runs a request's finish callbacks once the whole request is done, after the
    // tenant's middleware has returned to the central database.
    app.post("/finish").for_tenant(&acme).await.assert_ok();

    assert_eq!(acme.run(names()).await?, ["finished as acme"]);
    assert!(names().await?.is_empty());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_finish_callback_runs_where_it_was_registered(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;

    acme.run(async {
        record_on_finish("acme's run");
        tenancy::central(async { record_on_finish("central inside acme") }).await;
        globex
            .run(async { record_on_finish("globex inside acme") })
            .await;
    })
    .await;

    assert_eq!(acme.run(names()).await?, ["acme's run finished as acme"]);
    assert_eq!(
        globex.run(names()).await?,
        ["globex inside acme finished as globex"]
    );
    assert_eq!(names().await?, ["central inside acme finished as central"]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_finish_callback_from_a_tenants_job_runs_as_that_tenant(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    acme.run(async { common::FinishLater.dispatch().await.map(drop) })
        .await?;

    assert_eq!(acme.run(names()).await?, ["job finished as acme"]);
    assert!(names().await?.is_empty());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_signed_up_during_a_central_request_gets_a_database_of_its_own(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();

    // Making and migrating a database inside a request is the deepest work the package does in
    // one: it once overflowed a debug build's stack in an application's sign-up page.
    app.post("/central/sign-up/acme").await.assert_ok();

    let acme = Tenant::query()
        .filter(Tenant::slug.eq("acme"))
        .first_or_fail()
        .await?;
    assert!(acme.run(names()).await?.contains(&"signed up".to_owned()));
    assert!(names().await?.is_empty());

    Ok(())
}

#[laravel::test]
async fn a_tenant_isnt_dropped_while_work_bound_to_it_could_still_write() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_DROP_WAIT", "1")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        // Work as `acme` that's between queries: it holds no connection, so the pool would let
        // it go, but it could take one again at any moment.
        let (started, waiting) = tokio::sync::oneshot::channel::<()>();
        let (finish, finished) = tokio::sync::oneshot::channel::<()>();
        let busy = acme.run(async {
            create!(Project { name: "Before" }).await?;
            let _ = started.send(());
            let _ = finished.await;
            create!(Project { name: "After" }).await.map(drop)
        });
        let dropped = async {
            let _ = waiting.await;
            let first = acme.drop_database().await;
            let _ = finish.send(());

            first
        };
        // Work that starts as `acme` while the drop is under way is refused.
        // The drop starts as soon as `Before` is written, and waits a second for the work.
        let refused = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            acme.try_run(names()).await
        };
        let (busy, first, refused) = futures_util::join!(busy, dropped, refused);

        let error = first.expect_err("the drop waits for the work, and gives up");
        assert!(
            format!("{error:#}").contains("TENANCY_DROP_WAIT"),
            "{error:#}"
        );
        let error = refused.expect_err("no work starts as a tenant that's being dropped");
        assert!(format!("{error:#}").contains("being deleted"), "{error:#}");
        // Its pool was withdrawn when the drop began, so the work's next query failed rather
        // than writing, and the data is as the drop found it.
        assert!(busy.is_err());
        assert_eq!(acme.run(names()).await?, ["Rocket", "Before"]);

        // With the work done, it goes ahead.
        acme.drop_database().await?;

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_tenant_cant_be_dropped_from_its_own_work(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;

    // It would wait for itself to finish. It's refused at once instead, and nothing goes.
    let started = std::time::Instant::now();
    let error = acme
        .run(async {
            create!(Project { name: "Rocket" }).await?;
            acme.drop_database().await
        })
        .await
        .expect_err("a tenant's own work can't drop it");

    assert!(format!("{error:#}").contains("its own work"), "{error:#}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(acme.run(names()).await?, ["Rocket"]);

    Ok(())
}

/// A counterexample on Laravel's own `memory` store, not one of the package's tenant stores
/// (`tests/cache.rs`): only `tenancy::cache::key` keeps tenants apart there.
#[laravel::test]
async fn a_shared_cache_store_keeps_tenants_apart_only_under_the_tenants_cache_key()
-> laravel::Result<()> {
    use laravel::cache;

    let app = common::configure_with([("CACHE_STORE", "memory")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let hour = Duration::from_secs(3600);

        // The key is made inside the tenant's work, where it names the tenant.
        acme.run(async { cache::put(&tenancy::cache::key("report"), "acme's", hour).await })
            .await?;
        let report = || async { cache::get::<String>(&tenancy::cache::key("report")).await };
        assert_eq!(globex.run(report()).await?, None);
        assert_eq!(
            tenancy::central(cache::get::<String>("report")).await?,
            None
        );
        assert_eq!(acme.run(report()).await?.as_deref(), Some("acme's"));

        // A key that doesn't name the tenant is one slot for every tenant: the store is shared.
        acme.run(cache::put("plain", "acme's", hour)).await?;
        assert_eq!(
            globex.run(cache::get::<String>("plain")).await?.as_deref(),
            Some("acme's")
        );

        Ok(())
    })
    .await
}

/// A counterexample on Laravel's own `memory` store, not one of the package's tenant stores,
/// which refuse a tenant's flush (`tests/cache.rs`).
#[laravel::test]
async fn a_tenant_flushing_a_shared_cache_store_clears_every_tenants_entries() -> laravel::Result<()>
{
    use laravel::cache;

    let app = common::configure_with([("CACHE_STORE", "memory")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let hour = Duration::from_secs(3600);
        let mine = || tenancy::cache::key("mine");
        globex
            .run(async { cache::put(&mine(), "globex's", hour).await })
            .await?;

        // Nothing stops a tenant's work from flushing a store every tenant shares.
        acme.run(cache::flush()).await?;
        assert_eq!(
            globex
                .run(async { cache::get::<String>(&mine()).await })
                .await?,
            None
        );

        Ok(())
    })
    .await
}

/// Runs in `database` and `schema` isolation, where each tenant's database cache is its own.
#[laravel::test]
async fn a_tenant_flushing_the_database_cache_clears_only_its_own_entries() -> laravel::Result<()> {
    use laravel::cache;

    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() == Ok("rows") {
        return Ok(());
    }
    let app = common::configure_with([("CACHE_STORE", "database")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let hour = Duration::from_secs(3600);
        globex.run(cache::put("report", "globex's", hour)).await?;
        tenancy::central(cache::put("report", "central's", hour)).await?;

        acme.run(cache::flush()).await?;
        assert_eq!(
            globex.run(cache::get::<String>("report")).await?.as_deref(),
            Some("globex's")
        );
        assert_eq!(
            tenancy::central(cache::get::<String>("report"))
                .await?
                .as_deref(),
            Some("central's")
        );

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_reconnecting_pool_never_reads_or_writes_the_next_owners_database(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    create!(Project { name: "Central" }).await?;
    let first = tenant("acme").await?;
    first
        .run(async { create!(Project { name: "Old" }).await })
        .await?;

    // Like another worker, keep a pool outside this application's registry. Replacing the
    // socket must preserve access for the same owner, and refuse it once the owner changes.
    let config = db::manager().configuration(&common::connection("acme"))?;
    let old = db::manager().connect(config)?;
    assert_eq!(projects_on(old.clone()).await?, ["Old"]);
    old.disconnect();
    assert_eq!(projects_on(old.clone()).await?, ["Old"]);
    old.disconnect();

    first.drop_database().await?;
    Tenant::query().delete().await?;
    let next = tenant("acme").await?;
    assert_ne!(first.id, next.id);
    next.run(async { create!(Project { name: "New" }).await })
        .await?;
    assert!(projects_on(old.clone()).await.is_err());
    assert!(
        old.query("UPDATE projects SET name = 'Late'")
            .statement()
            .await
            .is_err()
    );
    old.close().await;
    assert_eq!(next.run(names()).await?, ["New"]);
    assert_eq!(names().await?, ["Central"]);
    Ok(())
}

#[laravel::test]
async fn losing_the_session_that_locked_a_role_stops_the_drop() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_SCHEMA_ROLES", "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Old" }).await })
            .await?;
        let schema = acme
            .run(value("SELECT current_schema()".to_owned()))
            .await?;
        let database = value("SELECT current_database()".to_owned()).await?;
        let server = std::env::var("TENANCY_TEST_SERVER")?;
        let other = db::manager().connect(ConnectionConfig::new(format!(
            "{}/{database}",
            server.trim_end_matches('/')
        )))?;

        // End just this test's session after SET ROLE succeeds, before the DROP. The
        // application login could drop the schema itself if Laravel replayed the statement.
        let switch = format!("SET ROLE \"{schema}\"");
        let sql = format!(
            "SELECT pg_terminate_backend(pid, 5000)::text FROM pg_locks \
             WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND objid = hashtext('tenancy: the role {schema}')::oid"
        );
        let once = std::sync::atomic::AtomicBool::new(false);
        db::listen(move |query| {
            if query.sql != switch || once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let sql = sql.clone();
            let other = other.clone();
            let ended = std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime")
                    .block_on(async move {
                        let result = other.query(db::AssertSqlSafe(sql)).scalar::<String>().await;
                        other.close().await;
                        result
                    })
            })
            .join()
            .expect("the session ended")
            .expect("the lock holder");
            assert_eq!(ended.as_deref(), Some("true"));
        });
        let error = acme
            .drop_database()
            .await
            .expect_err("the role lock was lost");
        assert!(
            format!("{error:#}").contains("session was lost"),
            "{error:#}"
        );
        assert_eq!(acme.run(names()).await?, ["Old"]);
        assert_eq!(
            acme.run(value("SELECT current_user::text".to_owned()))
                .await?,
            schema
        );
        acme.drop_database().await?;
        assert_eq!(
            value(format!(
                "SELECT count(*)::text FROM pg_roles WHERE rolname = '{schema}'"
            ))
            .await?,
            "0"
        );
        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn adding_an_isolation_column_preserves_existing_tenants_and_prevents_target_changes(
    app: Application,
) -> laravel::Result<()> {
    if !std::env::var("TENANCY_TEST_SERVER").is_ok_and(|url| url.starts_with("postgres")) {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    create!(Tenant {
        slug: "existing",
        name: "Existing"
    })
    .await?;
    let default = if std::env::var("TENANCY_TEST_ISOLATION").as_deref() == Ok("schema") {
        tenancy::Isolation::Schema
    } else {
        tenancy::Isolation::Database
    };
    db::transaction(async |tx| {
        tenancy::add_isolation_column(tx, "tenants", "layout", default).await
    })
    .await?;
    let central = db::manager().default_connection()?;
    let stored = || {
        central
            .query("SELECT layout FROM tenants WHERE slug='existing'")
            .scalar::<String>()
    };
    assert_eq!(stored().await?, Some(default.to_string()));
    let change = central.query("UPDATE tenants SET layout = CASE layout WHEN 'schema' THEN 'database' ELSE 'schema' END").statement().await;
    assert!(change.is_err());
    assert_eq!(stored().await?, Some(default.to_string()));
    Ok(())
}

#[laravel::test]
async fn concurrent_schema_tenants_can_use_the_same_extension_schema() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([
        ("TENANCY_SCHEMA_ROLES", "true"),
        ("TENANCY_SCHEMA_USERS", "true"),
        ("TENANCY_SEARCH_PATH", "extensions"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        execute("CREATE SCHEMA extensions").await?;
        execute(
            "CREATE FUNCTION extensions.shout(text) RETURNS text LANGUAGE sql AS 'SELECT upper($1)'",
        )
        .await?;
        let mut tenants = Vec::new();
        for i in 0..12 {
            tenants.push(
                create!(Tenant {
                    slug: format!("shop{i}"),
                    name: "Shop"
                })
                .await?,
            );
        }
        app.command("tenants:migrate --concurrency 12")
            .await
            .assert_successful();
        for t in &tenants {
            let result = t.run(value("SELECT shout('rocket')".to_owned())).await?;
            assert_eq!(result, "ROCKET");
        }
        for result in futures_util::future::join_all(tenants.iter().map(|t| t.drop_database())).await {
            result?;
        }
        let result = value("SELECT extensions.shout('ready')".to_owned()).await?;
        assert_eq!(result, "READY");
        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn logout_keeps_new_flash_for_one_request_on_the_same_host_or_path(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    let remembered = app.get("/remember").for_tenant(&acme).await;
    let logout = app
        .get("/logout-test")
        .for_tenant(&acme)
        .with_cookies_from(&remembered)
        .await;
    logout.assert_ok();
    let next = app
        .get("/flashed")
        .for_tenant(&acme)
        .with_cookies_from(&logout)
        .await;
    assert_eq!(next.text(), "gone");
    assert_eq!(
        app.get("/flashed")
            .for_tenant(&acme)
            .with_cookies_from(&next)
            .await
            .text(),
        ""
    );
    let logout = app.get("/logout-test").for_tenant(&acme).await;
    assert_eq!(
        app.get("/flashed")
            .for_tenant(&globex)
            .with_cookies_from(&logout)
            .await
            .text(),
        ""
    );
    for prefix in ["/scoped/acme", ""] {
        let logout = app.get(format!("{prefix}/logout-test")).await;
        logout.assert_ok();
        assert_eq!(
            app.get(format!("{prefix}/flashed"))
                .with_cookies_from(&logout)
                .await
                .text(),
            "gone"
        );
    }
    Ok(())
}

#[laravel::test(app = common::create)]
async fn deferred_work_is_constructed_with_the_bound_id_and_connection(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    for t in [&acme, &globex] {
        t.try_run(tenancy::defer(|| {
            assert_eq!(tenancy::id(), Some(t.id.to_string()));
            db::transaction(async |_| {
                let id = laravel::task::spawn(async { tenancy::id() })
                    .await
                    .expect("spawn");
                assert_eq!(id, tenancy::id());
                assert_eq!(
                    tenancy::central(tenancy::defer(|| std::future::ready(tenancy::id()))).await,
                    None
                );
                create!(Project {
                    name: t.slug.clone()
                })
                .await?;
                Ok(())
            })
        }))
        .await??;
        assert_eq!(tenancy::id(), None);
    }
    assert_eq!(acme.run(names()).await?, ["acme"]);
    assert_eq!(globex.run(names()).await?, ["globex"]);
    assert!(names().await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn a_stateful_api_session_stays_on_the_tenant_it_began_on() -> laravel::Result<()> {
    let app = common::create_from(
        common::configure()
            .with_config(|config, _| {
                config.session.driver = laravel::config::session::Driver::Cookie;
                config.section_mut::<tenancy::TenancyConfig>().header = Some("X-Tenant".to_owned());
            })
            .with_middleware(|middleware, _| {
                middleware.stateful_api();
            })
            .with_routing(|routing, _| {
                routing.api(|route| {
                    route.get("/who", async |request: laravel::http::Request| {
                        let who = request
                            .session()
                            .ok()
                            .and_then(|session| session.get::<String>("secret"))
                            .unwrap_or_else(|| "guest".to_owned());
                        let where_at = tenancy::key().unwrap_or_else(|| "central".to_owned());
                        format!("{where_at}:{who}")
                    });
                    route.get("/token", async |request: laravel::http::Request| {
                        request
                            .session()
                            .map(|session| session.token().to_owned())
                            .unwrap_or_default()
                    });
                    route.post("/who", async |request: laravel::http::Request| {
                        let who = request
                            .session()
                            .ok()
                            .and_then(|session| session.get::<String>("secret"))
                            .unwrap_or_else(|| "guest".to_owned());
                        let where_at = tenancy::key().unwrap_or_else(|| "central".to_owned());
                        format!("{where_at}:{who}")
                    });
                });
            }),
    );

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        let acme_session = app.get("/remember").for_tenant(&acme).await;
        acme_session.assert_ok();
        let acme_token = app
            .get("/api/token")
            .for_tenant(&acme)
            .with_cookies_from(&acme_session)
            .await
            .text();
        assert!(!acme_token.is_empty());

        // The tenant's own stateful API request keeps its session (GET and POST).
        let own = app
            .get("/api/who")
            .for_tenant(&acme)
            .with_cookies_from(&acme_session)
            .await;
        own.assert_ok();
        assert_eq!(own.text(), "acme:acme");

        let own_post = app
            .post("/api/who")
            .for_tenant(&acme)
            .with_cookies_from(&acme_session)
            .header("X-CSRF-TOKEN", &acme_token)
            .await;
        own_post.assert_ok();
        assert_eq!(own_post.text(), "acme:acme");

        // Another tenant's API rejects the session: GET goes as guest, POST gets 403.
        let other_get = app
            .get("/api/who")
            .for_tenant(&globex)
            .with_cookies_from(&acme_session)
            .await;
        other_get.assert_ok();
        assert_eq!(other_get.text(), "globex:guest");

        app.post("/api/who")
            .for_tenant(&globex)
            .with_cookies_from(&acme_session)
            .header("X-CSRF-TOKEN", &acme_token)
            .await
            .assert_status(403);

        // Central API rejects a tenant's session too.
        let central_get = app.get("/api/who").with_cookies_from(&acme_session).await;
        central_get.assert_ok();
        assert_eq!(central_get.text(), "central:guest");

        app.post("/api/who")
            .with_cookies_from(&acme_session)
            .header("X-CSRF-TOKEN", &acme_token)
            .await
            .assert_status(403);

        // A central session is rejected on a tenant's API, and a header on central can't bind a
        // centrally-started session to a tenant.
        let central_session = app.get("/central/remember").await;
        central_session.assert_ok();
        let on_tenant = app
            .get("/api/who")
            .for_tenant(&acme)
            .with_cookies_from(&central_session)
            .await;
        on_tenant.assert_ok();
        assert_eq!(on_tenant.text(), "acme:guest");

        app.get("/api/who")
            .with_cookies_from(&central_session)
            .header("X-Tenant", "acme")
            .await
            .assert_status(403);

        // A bearer-token request stays stateless, so header identification still works.
        let bearer = app
            .get("/api/who")
            .with_cookies_from(&central_session)
            .header("Authorization", "Bearer fake-token")
            .header("X-Tenant", "acme")
            .await;
        bearer.assert_ok();
        assert_eq!(bearer.text(), "acme:guest");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_rejected_postgres_routing_suffix_never_falls_back_to_the_plain_login()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema") {
        return Ok(());
    }
    let app = common::configure_with([
        ("TENANCY_SCHEMA_ROLES", "true"),
        ("TENANCY_SCHEMA_USERS", "true"),
        ("TENANCY_STRICT", "true"),
        ("TENANCY_POSTGRES_USERNAME_SUFFIX", ".abc123xyz"),
    ]);
    app.scope(async || {
        app.command("migrate --database central --force")
            .await
            .assert_successful();
        let acme = tenancy::central(async {
            create!(Tenant {
                slug: "acme",
                name: "Acme"
            })
            .await
        })
        .await?;
        // Ordinary PostgreSQL has no router to translate the startup username.
        let result = acme.create_database().await;
        assert!(
            result.is_err(),
            "the plain login was used despite the configured suffix"
        );
        assert!(acme.try_run(names()).await.is_err());
        acme.drop_database().await?;
        Ok(())
    })
    .await
}

#[path = "isolation/routing.rs"]
mod routing;

#[laravel::test]
async fn postgres_routes_tenant_logins_but_keeps_roles_pools_and_cleanup_separate()
-> laravel::Result<()> {
    let Ok(server) = std::env::var("TENANCY_TEST_SERVER") else {
        return Ok(());
    };
    let server = url::Url::parse(&server)?;
    if !matches!(server.scheme(), "postgres" | "postgresql")
        || server.host_str() != Some("127.0.0.1")
    {
        return Ok(());
    }
    let schema = std::env::var("TENANCY_TEST_ISOLATION").as_deref() == Ok("schema");
    for suffix in [".abc123xyz", ".branch_B-2"] {
        let port = routing::listen(
            ([127, 0, 0, 1], server.port().unwrap_or(5432)).into(),
            suffix,
        )
        .await?;
        let app = common::create_from(
            common::configure()
                .with_envs([
                    ("TENANCY_STRICT", "true"),
                    ("TENANCY_MAX_CONNECTIONS", "1"),
                    ("TENANCY_POSTGRES_USERNAME_SUFFIX", suffix),
                    (
                        "TENANCY_SCHEMA_ROLES",
                        if schema { "true" } else { "false" },
                    ),
                    (
                        "TENANCY_SCHEMA_USERS",
                        if schema { "true" } else { "false" },
                    ),
                    (
                        "TENANCY_DATABASE_USERS",
                        if schema { "false" } else { "true" },
                    ),
                ])
                .with_config(move |config, _| {
                    let central = config
                        .database
                        .connections
                        .get_mut("central")
                        .expect("central");
                    let Source::Url(source) = &mut central.source else {
                        panic!("expected a URL")
                    };
                    let mut url = url::Url::parse(source).expect("test URL");
                    url.set_port(Some(port)).expect("local port");
                    url.set_username(&format!("{}{suffix}", url.username()))
                        .expect("test user");
                    url.set_query(Some("sslmode=disable&application_name=tenant%20test"));
                    *source = url.into();
                }),
        );
        app.scope(async || {
            app.command("migrate --database central --force")
                .await
                .assert_successful();
            let acme = tenancy::central(tenant("acme")).await?;
            let globex = tenancy::central(tenant("globex")).await?;
            let identity = async || {
                value("select session_user || ',' || current_user || ',' || pg_backend_pid() || ',' || current_setting('application_name')".into()).await
            };
            let location = if schema {
                "select current_schema()"
            } else {
                "select current_database()"
            };
            let mut roles = Vec::new();
            for (t, name) in [(&acme, "Rocket"), (&globex, "Reactor")] {
                let role = t.run(value(location.into())).await?;
                assert!(role.ends_with(&t.slug));
                let first = t.run(identity()).await?;
                assert!(first.starts_with(&format!("{role},{role},")));
                assert!(first.ends_with(",tenant test"));
                t.run(async { create!(Project { name: name }).await }).await?;
                roles.push((role, first));
            }
            assert_eq!(acme.run(names()).await?, ["Rocket"]);
            assert_eq!(globex.run(names()).await?, ["Reactor"]);
            for (t, (role, first)) in [acme, globex].into_iter().zip(roles) {
                // Each pool has one connection. Returning to it must reuse the same backend.
                assert_eq!(t.run(identity()).await?, first);
                t.drop_database().await?;
                let count = format!("select count(*)::text from pg_roles where rolname = '{role}'");
                assert_eq!(tenancy::central(value(count)).await?, "0");
            }
            Ok::<_, laravel::Error>(())
        }).await?;
    }
    Ok(())
}

#[laravel::test]
async fn invalid_postgres_routes_stop_boot_without_printing_the_value() -> laravel::Result<()> {
    for suffix in [
        "branch",
        ".",
        "..branch",
        ".a.b",
        ".a/b",
        ".a?b",
        ".a:b",
        ".a@b",
        ".a#b",
        ".%40",
        ".a|replica",
        ".a b",
        ".a\n",
        ".é",
    ] {
        let app = common::configure_with([("TENANCY_POSTGRES_USERNAME_SUFFIX", suffix)]);
        let error = app.boot().await.expect_err("invalid suffix");
        let message = format!("{error:#}");
        assert!(message.contains("TENANCY_POSTGRES_USERNAME_SUFFIX"));
        if suffix.len() > 2 {
            assert!(!message.contains(suffix));
        }
    }
    let app = common::configure_with([("TENANCY_POSTGRES_USERNAME_SUFFIX", "")]);
    app.scope(async || {
        assert!(
            laravel::config()
                .section::<tenancy::PostgresConfig>()
                .username_suffix
                .is_none()
        );
    })
    .await;
    let app = common::create_from(common::configure().with_config(|config, _| {
        config
            .section_mut::<tenancy::PostgresConfig>()
            .username_suffix = Some(String::new());
    }));
    assert!(app.boot().await.is_err());
    Ok(())
}

#[laravel::test]
async fn a_mismatched_postgres_route_or_implicit_database_is_refused_before_connecting() {
    for url in [
        "postgres://app.wrong:private@localhost/central",
        "postgres://app.branch:private@localhost",
    ] {
        let app = common::configure()
            .with_envs([
                ("DATABASE_URL", url),
                ("TENANCY_ISOLATION", "schema"),
                ("TENANCY_SCHEMA_ROLES", "true"),
                ("TENANCY_SCHEMA_USERS", "true"),
                ("TENANCY_POSTGRES_USERNAME_SUFFIX", ".branch"),
            ])
            .create();
        let error = app.boot().await.expect_err("ambiguous route");
        let message = format!("{error:#}");
        assert!(message.contains("TENANCY_POSTGRES_USERNAME_SUFFIX"));
        assert!(!message.contains("private"));
    }
}

#[laravel::test]
async fn a_command_never_follows_a_key_reassigned_after_selection() -> laravel::Result<()> {
    use laravel::event::Event;
    use tenancy::events::TenantCommandStarting;

    async fn replace(event: Event<TenantCommandStarting>) -> laravel::Result<()> {
        assert!(tenancy::key().is_none());
        let original = Tenant::query().first_or_fail().await?;
        assert_eq!(event.tenant_id, original.id.to_string());
        original.drop_database().await?;
        Tenant::query().delete().await?;
        tenant("batch").await?;
        Ok(())
    }

    let app = common::create_from(common::configure().with_events(|events, _| {
        events.listen(replace);
    }));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let first = tenant("batch").await?;
        create!(Project { name: "central" }).await?;
        app.command("tenants:run projects:report --tenant batch -- --add stale")
            .await
            .assert_exit_code(1);
        let next = Tenant::query().first_or_fail().await?;
        assert_ne!(next.id, first.id);
        assert_eq!(next.slug, "batch");
        assert!(next.run(names()).await?.is_empty());
        assert_eq!(names().await?, ["central"]);
        Ok(())
    })
    .await
}

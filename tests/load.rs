//! Tenants under load: many at once, on few connections, on many threads, and in bursts of
//! requests, jobs and checks. Each test fails if any tenant's work reaches another's data, or the
//! central database's.
//!
//! The central database has a `projects` table too, so a query that strays there finds rows
//! instead of failing.

mod common;

use std::collections::BTreeMap;
use std::future::IntoFuture;

use common::{Project, RecordTenant, Tenant, User, names, tenant};
use futures_util::FutureExt;
use futures_util::future::join_all;
use laravel::db;
use laravel::model::{create, update};
use tenancy::testing::prelude::*;

/// The rounds of work each tenant does in a test.
const ROUNDS: usize = 10;

/// Creates tenants `load0`, `load1` and so on, `count` of them.
async fn tenants(count: usize) -> laravel::Result<Vec<Tenant>> {
    let mut tenants = Vec::new();
    for number in 0..count {
        tenants.push(tenant(&format!("load{number}")).await?);
    }

    Ok(tenants)
}

/// Writes `ROUNDS` projects as the tenant, checking after each that the tenant sees its own and
/// no others, from its own task and from one it spawns.
async fn busy(tenant: Tenant) -> laravel::Result<()> {
    let slug = tenant.slug.clone();
    tenant
        .run(async move {
            let own = format!("{slug}-");
            for round in 0..ROUNDS {
                create!(Project {
                    name: format!("{slug}-{round}")
                })
                .await?;
                tokio::task::yield_now().await;
                assert_eq!(tenancy::key().as_deref(), Some(slug.as_str()));

                let seen = names().await?;
                assert_eq!(seen.len(), round + 1, "{slug} saw {seen:?}");
                assert!(seen.iter().all(|name| name.starts_with(&own)), "{seen:?}");

                let spawned = laravel::task::spawn(async { (tenancy::key(), names().await) })
                    .await
                    .expect("no panic");
                assert_eq!(spawned.0.as_deref(), Some(slug.as_str()));
                let seen = spawned.1?;
                assert!(seen.iter().all(|name| name.starts_with(&own)), "{seen:?}");
            }

            Ok(())
        })
        .await
}

/// Checks every tenant ended with its own `ROUNDS` projects, and the central database with none.
async fn each_kept_its_own(tenants: &[Tenant]) -> laravel::Result<()> {
    for tenant in tenants {
        let slug = tenant.slug.clone();
        let mut seen = tenant.run(names()).await?;
        seen.sort();
        let mut expected: Vec<String> =
            (0..ROUNDS).map(|round| format!("{slug}-{round}")).collect();
        expected.sort();
        assert_eq!(seen, expected);
    }
    assert!(names().await?.is_empty(), "central: {:?}", names().await?);

    Ok(())
}

/// The tenants' connections registered now, by tenant.
fn open() -> Vec<String> {
    db::manager()
        .connection_names()
        .into_iter()
        .filter_map(|name| name.split_once('#').map(|(tenant, _)| tenant.to_owned()))
        .collect()
}

#[laravel::test]
async fn a_crowd_of_tenants_on_a_few_connections_never_see_each_other() -> laravel::Result<()> {
    // Far more tenants than may keep a pool open, each pool smaller than the work on it, so pools
    // are closed, reopened and waited on all the while.
    let app = common::configure_with([
        ("TENANCY_MAX_OPEN_TENANTS", "3"),
        ("TENANCY_MAX_CONNECTIONS", "2"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let tenants = tenants(16).await?;

        laravel::task::map(tenants.clone(), 16, busy).await?;

        each_kept_its_own(&tenants).await?;
        // Once the work is done, the limit holds again.
        tenant("latecomer").await?.run(names()).await?;
        assert!(open().len() <= 3, "{:?}", open());

        Ok(())
    })
    .await
}

#[test]
fn tenants_on_many_threads_never_see_each_other() {
    // `#[laravel::test]` runs on one thread, where work only takes turns. Here each tenant's work
    // is a task of its own, on a runtime with several threads, so it runs truly at once.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("a runtime");

    runtime
        .block_on(async {
            let app = common::configure_with([("TENANCY_MAX_OPEN_TENANTS", "4")]);
            app.scope(async || {
                app.command("migrate --force").await.assert_successful();
                let tenants = tenants(12).await?;

                let handles: Vec<_> = tenants
                    .iter()
                    .cloned()
                    .map(|tenant| laravel::task::spawn(busy(tenant)))
                    .collect();
                for handle in handles {
                    handle.await.expect("no panic")?;
                }

                each_kept_its_own(&tenants).await
            })
            .await
        })
        .expect("the tenants kept apart");
}

#[laravel::test]
async fn a_burst_of_work_on_one_tenant_checks_it_and_runs() -> laravel::Result<()> {
    // Checked every time work starts as a tenant, so every run in the burst checks the database.
    let app = common::configure_with([("TENANCY_CHECK_INTERVAL", "0")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;

        let runs = (0..40).map(|number| {
            let tenant = if number % 4 == 0 { &globex } else { &acme };
            tenant.try_run(names())
        });
        for (number, seen) in join_all(runs).await.into_iter().enumerate() {
            let expected = if number % 4 == 0 { "Reactor" } else { "Rocket" };
            assert_eq!(seen??, [expected]);
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_second_tenant_with_a_key_stops_every_run_of_it_at_once() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_CHECK_INTERVAL", "0")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        // A warm pool, which the burst below may otherwise trust.
        acme.run(names()).await?;

        // An application whose key column has no unique index, and a second row with `acme`'s
        // key.
        let drop = match std::env::var("TENANCY_TEST_SERVER") {
            Ok(server) if server.starts_with("mysql") => {
                "DROP INDEX tenants_slug_unique ON tenants"
            }
            Ok(_) => "ALTER TABLE tenants DROP CONSTRAINT tenants_slug_unique",
            Err(_) => "DROP INDEX tenants_slug_unique",
        };
        execute(drop).await?;
        let twin = create!(Tenant {
            slug: "acme",
            name: "Twin",
            database: Some("elsewhere".to_owned())
        })
        .await?;

        // Every run of the key is refused, whichever row it's for, while the other tenant runs.
        let (acme, twin_ref, globex) = (&acme, &twin, &globex);
        let runs = (0..30).map(|number| async move {
            match number % 3 {
                0 => ("acme", acme.try_run(names()).await.and_then(|seen| seen)),
                1 => (
                    "twin",
                    twin_ref.try_run(names()).await.and_then(|seen| seen),
                ),
                _ => (
                    "globex",
                    globex.try_run(names()).await.and_then(|seen| seen),
                ),
            }
        });
        for (who, seen) in join_all(runs).await {
            match who {
                "globex" => assert!(seen?.is_empty()),
                _ => assert!(seen.is_err(), "{who} ran: {seen:?}"),
            }
        }

        // Once the key is its own again, the burst runs.
        twin.delete().await?;
        let runs = (0..30).map(|_| acme.try_run(names()));
        for seen in join_all(runs).await {
            assert_eq!(seen??, ["Rocket"]);
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_burst_of_requests_to_many_tenants_stays_apart() -> laravel::Result<()> {
    // Every way a request names its tenant, with the lookup cache on.
    let app = common::configure_with([
        ("TENANCY_HEADER", "X-Tenant"),
        ("TENANCY_LOOKUP_CACHE", "60"),
        ("TENANCY_MAX_OPEN_TENANTS", "3"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let tenants = tenants(6).await?;
        for tenant in &tenants {
            let only = format!("{}-only", tenant.slug);
            tenant
                .run(async { create!(Project { name: only }).await })
                .await?;
        }
        create!(Project { name: "Central" }).await?;

        let mut requests = Vec::new();
        for round in 0..4 {
            for tenant in &tenants {
                requests.push(request(&app, tenant, round));
            }
            requests.push(Box::pin(async {
                let response = app.get("/central/projects").await;
                response.assert_ok();
                assert_eq!(response.text(), "Central");
            }));
            requests.push(Box::pin(async {
                app.get("/projects")
                    .header("host", "nobody.localhost")
                    .await
                    .assert_not_found();
            }));
        }
        join_all(requests).await;

        Ok(())
    })
    .await
}

type Request<'a> = std::pin::Pin<Box<dyn Future<Output = ()> + 'a>>;

/// One request to `tenant`, of a kind chosen by `round`, checked to answer with the tenant's own
/// data.
fn request<'a>(app: &'a Application, tenant: &'a Tenant, round: usize) -> Request<'a> {
    let slug = tenant.slug.as_str();
    let only = format!("{slug}-only");

    match round {
        0 => Box::pin(async move {
            let response = app.get("/projects").for_tenant(tenant).await;
            response.assert_ok();
            assert_eq!(response.text(), only);
        }),
        1 => Box::pin(async move {
            // A body that queries as it's read, after every middleware has returned.
            let response = app.get("/projects.txt").for_tenant(tenant).await;
            response.assert_ok();
            assert_eq!(response.text(), format!("{only}\nas {slug}"));
            let response = app.get("/lazy.txt").for_tenant(tenant).await;
            assert!(
                response.text().ends_with(&format!("projects=[{only}]")),
                "{}",
                response.text()
            );
        }),
        2 => Box::pin(async move {
            let response = app.get("/api/whoami").header("x-tenant", slug).await;
            response.assert_ok();
            assert_eq!(response.text(), slug);
        }),
        _ => Box::pin(async move {
            let response = app.get("/settings").for_tenant(tenant).await;
            response.assert_ok();
            assert_eq!(response.text(), slug);
            let response = app.get(format!("/{slug}/dashboard")).await;
            assert_eq!(response.text(), slug);
        }),
    }
}

#[laravel::test(app = common::create)]
async fn an_impersonation_token_redeemed_many_times_at_once_signs_in_once(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    acme.run(async {
        create!(User {
            name: "User",
            email: "alice@acme.test",
            password: "secret"
        })
        .await
    })
    .await?;
    let token = tenancy::impersonation::token(&acme, 1, "/dashboard").await?;

    let attempts = (0..12).map(|_| async {
        app.get(format!("/impersonate/{token}"))
            .for_tenant(&acme)
            .await
            .status()
    });
    let statuses = join_all(attempts).await;

    let signed_in = statuses
        .iter()
        .filter(|status| status.as_u16() == 200)
        .count();
    let refused = statuses
        .iter()
        .filter(|status| status.as_u16() == 403)
        .count();
    assert_eq!((signed_in, refused), (1, 11), "{statuses:?}");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn many_sign_ups_at_once_each_get_a_pending_tenant_of_their_own(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 3")
        .await
        .assert_successful();

    let claims = join_all((0..10).map(|_| Tenant::pull_pending())).await;

    let mut claimed = Vec::new();
    for claim in claims {
        if let Some(tenant) = claim? {
            claimed.push(tenant.slug);
        }
    }
    claimed.sort();
    claimed.dedup();
    assert_eq!(claimed.len(), 3, "{claimed:?}");
    assert!(Tenant::pull_pending().await?.is_none());

    Ok(())
}

#[laravel::test]
async fn workers_running_at_once_run_each_job_as_its_tenant() -> laravel::Result<()> {
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("TENANCY_MAX_OPEN_TENANTS", "2"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let tenants = tenants(5).await?;
        for round in 0..4 {
            for tenant in &tenants {
                tenant
                    .run(async { RecordTenant.dispatch().await.map(drop) })
                    .await?;
            }
            if round % 2 == 0 {
                RecordTenant.dispatch().await?;
            }
        }

        join_all((0..3).map(|_| app.command("queue:work --stop-when-empty").into_future())).await;

        // Each job ran once, as the tenant that dispatched it.
        for tenant in &tenants {
            let ran = tenant.run(names()).await?;
            assert_eq!(ran, vec![format!("ran as {}", tenant.slug); 4]);
        }
        assert_eq!(names().await?, vec!["ran as central".to_owned(); 2]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn tenants_deleted_and_recreated_under_load_never_reach_each_other() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_MAX_OPEN_TENANTS", "3")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let keys = ["acme", "globex", "initech"];
        let mut current = BTreeMap::new();
        for key in keys {
            let tenant = tenant(key).await?;
            let mark = format!("{key}#{}", tenant.id);
            tenant
                .run(async { create!(Project { name: mark }).await })
                .await?;
            current.insert(key, tenant);
        }

        for _ in 0..3 {
            // Each drop must let the old work finish before the key changes hands.
            // Keep reading under load until the pool is withdrawn.
            let replace = current.values().map(|old| async move {
                let mark = format!("{}#{}", old.slug, old.id);
                let (started, waiting) = tokio::sync::oneshot::channel();
                let busy = old.run(async {
                    assert_eq!(names().await?, [mark.as_str()]);
                    let _ = started.send(());
                    while let Ok(read) = names().await {
                        assert_eq!(read, [mark.as_str()]);
                        tokio::task::yield_now().await;
                    }
                    Ok::<_, laravel::Error>(())
                });
                let drop = async {
                    waiting.await?;
                    old.drop_database().await
                };
                tokio::try_join!(busy, drop)?;
                Ok::<_, laravel::Error>(())
            });
            for result in join_all(replace).await {
                result?;
            }
            for key in keys {
                let old = current.remove(key).expect("a tenant");
                Tenant::query()
                    .filter(Tenant::id.eq(old.id))
                    .delete()
                    .await?;
                let new = tenant(key).await?;
                let mark = format!("{key}#{}", new.id);
                new.run(async { create!(Project { name: mark }).await })
                    .await?;
                current.insert(key, new);
                tokio::task::yield_now().await;
            }
        }

        for (key, tenant) in &current {
            assert_eq!(tenant.run(names()).await?, [format!("{key}#{}", tenant.id)]);
        }
        assert!(names().await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenant_renamed_under_load_keeps_its_work_to_itself() -> laravel::Result<()> {
    // A tenant whose database changes while work is bound to it. Only run where a tenant's
    // database is a database of its own: with schemas, the new name needs a schema made by hand.
    if std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|mode| mode != "database") {
        return Ok(());
    }
    let app = common::create();

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let mut acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;

        // A burst of work as both while `acme` moves to a database of its own name.
        let before = acme.clone();
        let reads = (0..20).map(|number| {
            let tenant = if number % 2 == 0 { &before } else { &globex };
            tenant.try_run(names())
        });
        let moved = async {
            tokio::task::yield_now().await;
            update!(acme {
                database: Some("tenant_acme_moved".to_owned())
            })
            .await?;
            acme.create_database().await
        };
        let (reads, moved) = futures_util::join!(join_all(reads), moved);
        moved?;

        for (number, seen) in reads.into_iter().enumerate() {
            let seen = seen??;
            if number % 2 == 1 {
                assert_eq!(seen, ["Reactor"]);
            } else {
                assert!(!seen.contains(&"Reactor".to_owned()), "{seen:?}");
            }
        }
        // Its new database is empty, and its work goes there now.
        assert!(acme.run(names()).await?.is_empty());
        assert_eq!(globex.run(names()).await?, ["Reactor"]);

        Ok(())
    })
    .await
}

async fn execute(sql: &str) -> laravel::Result<()> {
    db::manager()
        .default_connection()?
        .query(db::AssertSqlSafe(sql.to_owned()))
        .statement()
        .await
        .map(drop)
}

#[laravel::test]
async fn a_burst_on_a_tenant_whose_check_is_due_checks_it_once() -> laravel::Result<()> {
    // A check is due a second after the last one.
    let app = common::configure_with([("TENANCY_CHECK_INTERVAL", "1")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        // Counts the checks that read the tenants with `acme`'s key, one per check. Only the
        // `where` clause is looked at: a check also reads the tenants using `acme`'s database, and
        // that query lists the key's column among the ones it selects.
        let checks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&checks);
        db::listen(move |query| {
            if query.sql.contains("tenants")
                && query
                    .sql
                    .split_once(" where ")
                    .is_some_and(|(_, filter)| filter.contains("slug"))
            {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        checks.store(0, std::sync::atomic::Ordering::SeqCst);

        let runs = (0..30).map(|_| acme.try_run(names()));
        for seen in join_all(runs).await {
            assert_eq!(seen??, ["Rocket"]);
        }

        // One run checks the tenant, and the rest wait for it and use its answer.
        let checked = checks.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(checked, 1, "the tenant was checked {checked} times");

        Ok(())
    })
    .await
}

/// The connections open to the test's databases right now, on PostgreSQL: the central database,
/// which the tenants share with `schema` and `rows` isolation, and each of `databases`.
async fn backends(databases: &[String]) -> laravel::Result<i64> {
    // PostgreSQL also lists autovacuum workers against these databases. Only client
    // connections count against the application's pool budget.
    let rows = db::manager()
        .default_connection()?
        .query(db::AssertSqlSafe(format!(
            "select count(*) from pg_stat_activity where backend_type = 'client backend' \
             and (datname = current_database() or datname in ({}))",
            databases
                .iter()
                .map(|database| format!("'{database}'"))
                .chain(std::iter::once("''".to_owned()))
                .collect::<Vec<_>>()
                .join(", ")
        )))
        .select()
        .await?;

    rows.first()
        .ok_or_else(|| laravel::Error::msg("no count"))?
        .try_get::<i64>(0)
}

#[laravel::test]
async fn with_a_wait_the_open_tenant_limit_holds_while_every_tenant_is_busy() -> laravel::Result<()>
{
    // Twenty tenants at work at once, and room for five pools of one connection each. Each run
    // holds its pool for a while, so without the wait every one of them would open a pool.
    let app = common::configure_with([
        ("TENANCY_MAX_OPEN_TENANTS", "5"),
        ("TENANCY_MAX_CONNECTIONS", "1"),
        ("TENANCY_OPEN_TENANT_WAIT", "60"),
    ]);
    let postgres =
        std::env::var("TENANCY_TEST_SERVER").is_ok_and(|url| url.starts_with("postgres"));

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let tenants = tenants(20).await?;
        let mut databases = Vec::new();
        if postgres {
            for tenant in &tenants {
                databases.push(
                    tenant
                        .run(async {
                            let rows = db::manager()
                                .default_connection()?
                                .query("select current_database()::text")
                                .select()
                                .await?;
                            rows.first()
                                .ok_or_else(|| laravel::Error::msg("no database"))?
                                .try_get::<String>(0)
                        })
                        .await?,
                );
            }
        }
        // Idle pools from the setup above are closed as the work below needs room.
        let central = laravel::config().database.connections["central"].max_connections;
        // Five pools of one connection each, and the central pool.
        let budget = i64::from(5 + central);

        let peak_pools = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak_backends = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
        let (done, finished) = tokio::sync::watch::channel(false);
        let sampler = {
            let (peak_backends, databases) =
                (std::sync::Arc::clone(&peak_backends), databases.clone());
            let mut finished = finished.clone();
            laravel::task::spawn(async move {
                while !*finished.borrow() {
                    if postgres {
                        let seen = backends(&databases).await?;
                        peak_backends.fetch_max(seen, std::sync::atomic::Ordering::SeqCst);
                    }
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_millis(5),
                        finished.changed(),
                    )
                    .await;
                }

                Ok::<_, laravel::Error>(())
            })
        };

        let work = {
            let peak_pools = std::sync::Arc::clone(&peak_pools);
            move |tenant: Tenant| {
                let peak_pools = std::sync::Arc::clone(&peak_pools);
                async move {
                    let slug = tenant.slug.clone();
                    tenant
                        .try_run(async move {
                            for round in 0..3 {
                                create!(Project {
                                    name: format!("{slug}-{round}")
                                })
                                .await?;
                                peak_pools
                                    .fetch_max(open().len(), std::sync::atomic::Ordering::SeqCst);
                                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                                let seen = names().await?;
                                assert!(
                                    seen.iter().all(|name| name.starts_with(&format!("{slug}-"))
                                        || name == "Welcome"),
                                    "{seen:?}"
                                );
                            }

                            Ok::<_, laravel::Error>(())
                        })
                        .await?
                }
            }
        };
        let ran = laravel::task::map(tenants.clone(), 20, work).await;
        let _ = done.send(true);
        sampler.await.expect("no panic")?;
        ran?;

        let pools = peak_pools.load(std::sync::atomic::Ordering::SeqCst);
        assert!(pools <= 5, "{pools} tenant pools were open at once");
        if postgres {
            let seen = peak_backends.load(std::sync::atomic::Ordering::SeqCst);
            assert!(
                seen <= budget,
                "{seen} connections were open at once, past {budget}"
            );
        }
        for tenant in &tenants {
            let slug = tenant.slug.clone();
            let mut seen = tenant.run(names()).await?;
            seen.retain(|name| name != "Welcome");
            seen.sort();
            assert_eq!(
                seen,
                (0..3)
                    .map(|round| format!("{slug}-{round}"))
                    .collect::<Vec<_>>()
            );
        }
        assert!(names().await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn work_that_waits_too_long_for_room_fails_and_the_busy_tenant_finishes()
-> laravel::Result<()> {
    let app = common::configure_with([
        ("TENANCY_MAX_OPEN_TENANTS", "1"),
        ("TENANCY_OPEN_TENANT_WAIT", "1"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        let (held, holding) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let busy = {
            let acme = acme.clone();
            laravel::task::spawn(async move {
                acme.run(async {
                    create!(Project { name: "Rocket" }).await?;
                    let _ = held.send(());
                    let _ = released.await;

                    names().await
                })
                .await
            })
        };
        holding.await.expect("acme is at work");

        // Every pool is in use, so globex waits for room, then gives up with a clear error.
        let started = std::time::Instant::now();
        let error = globex
            .try_run(names())
            .await
            .expect_err("globex couldn't get a pool");
        assert!(started.elapsed() >= std::time::Duration::from_millis(900));
        assert!(
            format!("{error:#}").contains("TENANCY_OPEN_TENANT_WAIT"),
            "{error:#}"
        );
        assert_eq!(
            error.status(),
            laravel::http::StatusCode::SERVICE_UNAVAILABLE
        );

        // The busy tenant's connection was never taken from it.
        let _ = release.send(());
        let mut seen = busy.await.expect("no panic")?;
        seen.retain(|name| name != "Welcome");
        assert_eq!(seen, ["Rocket"]);

        // Once there's room, globex runs.
        let mut seen = globex.run(names()).await?;
        seen.retain(|name| name != "Welcome");
        assert!(seen.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_request_that_gets_no_room_says_only_to_try_again() -> laravel::Result<()> {
    let app = common::configure_with([
        ("APP_DEBUG", "false"),
        ("TENANCY_MAX_OPEN_TENANTS", "1"),
        ("TENANCY_OPEN_TENANT_WAIT", "1"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        let (held, holding) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let busy = {
            let acme = acme.clone();
            laravel::task::spawn(async move {
                acme.run(async {
                    let _ = held.send(());
                    let _ = released.await;

                    names().await
                })
                .await
            })
        };
        holding.await.expect("acme is at work");

        // The client is told to come back, and nothing about the pools or which tenant was
        // waiting: that key could be another tenant's.
        let response = app.get("/projects").for_tenant(&globex).await;
        response
            .assert_status(503)
            .assert_header("retry-after", "1");
        for detail in ["globex", "acme", "TENANCY_", "pools"] {
            assert!(!response.text().contains(detail), "{}", response.text());
        }

        let _ = release.send(());
        busy.await.expect("no panic")?;

        Ok(())
    })
    .await
}

#[laravel::test]
async fn work_waiting_for_room_starts_once_a_pool_is_free() -> laravel::Result<()> {
    let app = common::configure_with([
        ("TENANCY_MAX_OPEN_TENANTS", "1"),
        ("TENANCY_OPEN_TENANT_WAIT", "30"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        let (held, holding) = tokio::sync::oneshot::channel();
        let busy = {
            let acme = acme.clone();
            laravel::task::spawn(async move {
                acme.run(async {
                    let _ = held.send(());
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    create!(Project { name: "Rocket" }).await
                })
                .await
            })
        };
        holding.await.expect("acme is at work");

        let started = std::time::Instant::now();
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;
        assert!(started.elapsed() >= std::time::Duration::from_millis(150));
        busy.await.expect("no panic")?;
        assert!(open().len() <= 1, "{:?}", open());

        let mut seen = globex.run(names()).await?;
        seen.retain(|name| name != "Welcome");
        assert_eq!(seen, ["Reactor"]);
        let mut seen = acme.run(names()).await?;
        seen.retain(|name| name != "Welcome");
        assert_eq!(seen, ["Rocket"]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenant_run_inside_another_tenants_work_never_waits_for_room() -> laravel::Result<()> {
    // The outer tenant's pool is the only one there's room for, and it's in use by the very work
    // that asks for the inner tenant. Waiting would wait for itself.
    let app = common::configure_with([
        ("TENANCY_MAX_OPEN_TENANTS", "1"),
        ("TENANCY_OPEN_TENANT_WAIT", "30"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;

        let started = std::time::Instant::now();
        let (outer, inner) = Box::pin(acme.run(async {
            let inner = Box::pin(globex.run(names())).await;
            let central = Box::pin(tenancy::central(Box::pin(globex.run(names())))).await;
            (
                names().await,
                inner.and_then(|inner| central.map(|central| (inner, central))),
            )
        }))
        .await;
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        let (inner, central) = inner?;
        assert!(inner.contains(&"Reactor".to_owned()), "{inner:?}");
        assert_eq!(inner, central);
        assert!(!outer?.contains(&"Reactor".to_owned()));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_task_spawned_from_central_work_inside_a_tenants_work_never_waits_for_room()
-> laravel::Result<()> {
    // A spawned task carries the application's context and nothing else, so it must learn from
    // that context that the work it belongs to already holds a pool.
    let app = common::configure_with([
        ("TENANCY_MAX_OPEN_TENANTS", "1"),
        ("TENANCY_OPEN_TENANT_WAIT", "30"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;

        let started = std::time::Instant::now();
        let inner = Box::pin(acme.run(Box::pin(tenancy::central(async {
            let globex = globex.clone();
            laravel::task::spawn(async move { Box::pin(globex.try_run(names())).await })
                .await
                .expect("no panic")
        }))))
        .await;
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        let inner = inner??;
        assert!(inner.contains(&"Reactor".to_owned()), "{inner:?}");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_detached_task_that_skips_the_wait_keeps_its_parents_pool_held() -> laravel::Result<()> {
    // A task spawned from central work inside acme's work may skip the wait for room because
    // acme's pool is held. It's still held after acme's work returns, for as long as the task
    // runs, so the task never skips the wait while that pool has gone to someone else.
    let app = common::configure_with([
        ("TENANCY_MAX_OPEN_TENANTS", "1"),
        ("TENANCY_OPEN_TENANT_WAIT", "1"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let initech = tenant("initech").await?;

        let (go, going) = tokio::sync::oneshot::channel::<()>();
        #[allow(
            clippy::async_yields_async,
            reason = "the task's handle is handed out on purpose, so the task outlives acme's work"
        )]
        let child = Box::pin(acme.run(Box::pin(tenancy::central(async {
            let globex = globex.clone();
            laravel::task::spawn(async move {
                let _ = going.await;
                Box::pin(globex.try_run(names())).await
            })
        }))))
        .await;

        // Acme's work has returned, but the task it started still holds acme's pool: there's no
        // room for initech.
        let error = initech
            .try_run(names())
            .await
            .expect_err("acme's pool is still held");
        assert_eq!(
            error.status(),
            laravel::http::StatusCode::SERVICE_UNAVAILABLE
        );

        let _ = go.send(());
        child.await.expect("no panic")??;
        // Once the task is done, acme's pool is free to make room.
        initech.try_run(names()).await??;

        Ok(())
    })
    .await
}

#[laravel::test]
async fn work_waiting_to_open_a_tenants_pool_uses_it_once_other_work_has_opened_it()
-> laravel::Result<()> {
    // Two pieces of work for the same cold tenant, and room for one pool. The second needs no
    // room of its own once the first has opened the pool, so it runs alongside the first rather
    // than waiting longer than it may for the first to finish.
    let app = common::configure_with([
        ("TENANCY_MAX_OPEN_TENANTS", "1"),
        ("TENANCY_OPEN_TENANT_WAIT", "1"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        // With room for one pool, globex's closes acme's: both pieces of work find acme cold.
        globex.run(names()).await?;

        let work = || {
            let acme = acme.clone();
            laravel::task::spawn(async move {
                acme.try_run(async {
                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                    names().await
                })
                .await
            })
        };
        let (first, second) = (work(), work());
        let started = std::time::Instant::now();
        for seen in [
            first.await.expect("no panic"),
            second.await.expect("no panic"),
        ] {
            let mut seen = seen??;
            seen.retain(|name| name != "Welcome");
            assert_eq!(seen, ["Rocket"]);
        }
        assert!(started.elapsed() < std::time::Duration::from_millis(2800));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn work_for_one_cold_tenant_holds_room_for_one_pool_at_most() -> laravel::Result<()> {
    // SQLite only: a tenant's check is stalled by holding its database file locked.
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        return Ok(());
    }
    let app = common::configure_with([
        ("TENANCY_MAX_OPEN_TENANTS", "2"),
        ("TENANCY_OPEN_TENANT_WAIT", "1"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let initech = tenant("initech").await?;
        let hooli = tenant("hooli").await?;
        let file: String = acme
            .run(async {
                let rows = db::manager()
                    .default_connection()?
                    .query("select file from pragma_database_list where name = 'main'")
                    .select()
                    .await?;
                rows.first().expect("a row").try_get(0)
            })
            .await?;
        // Two pools open and idle, neither acme's nor hooli's.
        globex.run(names()).await?;
        initech.run(names()).await?;

        // While acme's file is locked (its journal is a WAL, so the lock must be exclusive to keep
        // readers out), the check of acme's new pool stalls, holding acme's turn.
        let mut config =
            laravel::config::database::ConnectionConfig::new(format!("sqlite://{file}"));
        config.max_connections = 1;
        let locker = db::manager().connect(config)?;
        locker
            .query("PRAGMA locking_mode = EXCLUSIVE")
            .statement()
            .await?;
        locker.query("BEGIN EXCLUSIVE").statement().await?;
        locker
            .query("CREATE TABLE stall (id integer)")
            .statement()
            .await?;

        let stalled: Vec<_> = (0..3)
            .map(|_| {
                let acme = acme.clone();
                laravel::task::spawn(async move { acme.try_run(names()).await })
            })
            .collect();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // Three pieces of work for acme hold room for one pool between them, so the other room
        // is there for hooli, which doesn't wait the whole wait and fail.
        let started = std::time::Instant::now();
        let seen = hooli.try_run(names()).await;
        assert!(started.elapsed() < std::time::Duration::from_millis(900));
        locker.query("ROLLBACK").statement().await?;
        locker.close().await;
        // Acme's stalled work fails or finishes on its own; what it does isn't the point here.
        drop(stalled);
        seen??;

        Ok(())
    })
    .await
}

#[test]
fn with_a_wait_the_limit_holds_for_tenants_on_many_threads() {
    // Work truly at once, on several threads, races for room. However it lands, no more pools
    // than the limit are ever open, and every tenant keeps to its own data.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("a runtime");

    runtime
        .block_on(async {
            let app = common::configure_with([
                ("TENANCY_MAX_OPEN_TENANTS", "3"),
                ("TENANCY_OPEN_TENANT_WAIT", "60"),
            ]);
            app.scope(async || {
                app.command("migrate --force").await.assert_successful();
                let tenants = tenants(12).await?;
                let (done, finished) = tokio::sync::watch::channel(false);
                let sampler = laravel::task::spawn(async move {
                    let mut peak = 0;
                    while !*finished.borrow() {
                        peak = peak.max(open().len());
                        tokio::task::yield_now().await;
                    }

                    peak
                });

                let handles: Vec<_> = tenants
                    .iter()
                    .cloned()
                    .map(|tenant| laravel::task::spawn(busy(tenant)))
                    .collect();
                for handle in handles {
                    handle.await.expect("no panic")?;
                }
                let _ = done.send(true);
                let peak = sampler.await.expect("no panic");

                assert!(peak <= 3, "{peak} pools were open at once");
                assert!(open().len() <= 3, "{:?}", open());
                each_kept_its_own(&tenants).await
            })
            .await
        })
        .expect("the tenants kept apart, under the limit");
}

#[laravel::test]
async fn a_wait_for_room_without_a_limit_stops_the_application() -> laravel::Result<()> {
    let app = common::configure_with([
        ("TENANCY_MAX_OPEN_TENANTS", "0"),
        ("TENANCY_OPEN_TENANT_WAIT", "5"),
    ]);

    let booted = std::panic::AssertUnwindSafe(app.scope(async || {}))
        .catch_unwind()
        .await;
    assert!(booted.is_err());

    Ok(())
}

#[laravel::test]
async fn excess_pools_stay_registered_until_a_cold_tenant_needs_room() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_MAX_OPEN_TENANTS", "1")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        acme.run(async {
            globex
                .run(async {
                    assert_eq!(
                        tenancy::pool_counts().await,
                        tenancy::PoolCounts {
                            registered: 2,
                            leased: 2,
                            reserved: 0
                        }
                    );
                })
                .await;
        })
        .await;
        assert_eq!(
            tenancy::pool_counts().await,
            tenancy::PoolCounts {
                registered: 2,
                leased: 0,
                reserved: 0
            }
        );
        assert_eq!(acme.run(tenancy::pool_counts()).await.registered, 2);
        tenant("third").await?;
        assert_eq!(tenancy::pool_counts().await.registered, 1);
        Ok(())
    })
    .await
}

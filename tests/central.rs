//! An application with `TENANCY_STRICT`, where work has to say where it runs.
//!
//! Work that's neither a tenant's nor, on purpose, central then reaches no data at all, where it
//! would otherwise read the central application's.

mod common;

use common::{Forgetful, Project, RecordTenant, here, names, tenant};
use laravel::db;
use laravel::model::create;
use tenancy::testing::prelude::*;

fn application<const N: usize>(envs: [(&'static str, &'static str); N]) -> Application {
    common::create_from(
        common::configure()
            .with_envs(envs)
            .with_env("TENANCY_STRICT", "true"),
    )
}

/// The central migrations run on the central connection by name: a command, like everything
/// else, starts nowhere.
const MIGRATE: &str = "migrate --database central --force";

/// Where work is when it hasn't said where it runs.
fn nowhere() -> (Option<String>, String) {
    (
        None,
        "nowhere: run this as a tenant, or inside tenancy::central(..)".to_owned(),
    )
}

#[laravel::test]
async fn nothing_reaches_central_data_without_saying_so() -> laravel::Result<()> {
    let app = application([]);

    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        tenancy::central(async { create!(Project { name: "Central" }).await }).await?;
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        // With no tenant, and without `tenancy::central`, a query finds no table to read.
        assert_eq!(here(), nowhere());
        assert!(names().await.is_err());
        assert!(create!(Project { name: "Stray" }).await.is_err());

        // Central is somewhere you go on purpose.
        let (place, central) = tenancy::central(async { (here(), names().await) }).await;
        assert_eq!(place, (None, "central".to_owned()));
        assert_eq!(central?, ["Central"]);

        // A tenant is a tenant, and reaches central the same way.
        let inside = acme
            .run(async { (names().await, tenancy::central(names()).await) })
            .await;
        assert_eq!(inside.0?, ["Rocket"]);
        assert_eq!(inside.1?, ["Central"]);
        assert_eq!(here(), nowhere());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_transaction_built_outside_a_tenants_work_reaches_no_database() -> laravel::Result<()> {
    let app = application([]);

    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;

        // `db::transaction` takes its connection when it's called. Called outside the tenant's
        // work, it takes the one work starts with, which in strict mode doesn't exist, so
        // nothing written through it can land in the central database.
        let outside = acme
            .run(db::transaction(async |tx| {
                db::query!(tx, "insert into projects (name, created_at, updated_at) values ('Stray', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
                    .insert()
                    .await
            }))
            .await;
        assert!(outside.is_err());
        assert!(tenancy::central(names()).await?.is_empty());

        // Called inside, it's the tenant's.
        acme.run(async {
            db::transaction(async |tx| {
                db::query!(tx, "insert into projects (name, created_at, updated_at) values ('Rocket', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
                    .insert()
                    .await
            })
            .await
        })
        .await?;
        assert_eq!(acme.run(names()).await?, ["Rocket"]);
        assert!(tenancy::central(names()).await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn only_a_central_domain_runs_the_central_application() -> laravel::Result<()> {
    let app = application([]);

    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        tenancy::central(async { create!(Project { name: "Central" }).await }).await?;
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        // A central domain is put on the central connection, in every group and in none.
        app.get("/central/projects")
            .await
            .assert_ok()
            .assert_see("Central");
        let ungrouped = app.get("/ungrouped").await;
        assert_eq!(
            ungrouped.text(),
            "key=None connection=central projects=[Central]"
        );
        // A tenant's domain is the tenant.
        app.get("/projects")
            .for_tenant(&acme)
            .await
            .assert_ok()
            .assert_see("Rocket")
            .assert_dont_see("Central");

        // A host that's neither a central domain nor a tenant's reaches nothing.
        app.get("/central/projects")
            .header("host", "stranger.test")
            .await
            .assert_not_found();

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_job_that_says_nothing_reaches_nothing() -> laravel::Result<()> {
    let app = application([]);

    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;

        // A tenant's job that forgets `TenantAware` fails. It doesn't run on central data.
        let forgotten = acme
            .run(async { Forgetful.dispatch().await.map(drop) })
            .await;
        assert!(forgotten.is_err());
        assert!(tenancy::central(names()).await?.is_empty());

        // With `TenantAware`, a tenant's job is the tenant's, and one dispatched with no tenant
        // is central work.
        acme.run(async { RecordTenant.dispatch().await.map(drop) })
            .await?;
        RecordTenant.dispatch().await?;

        assert_eq!(acme.run(names()).await?, ["ran as acme"]);
        assert_eq!(tenancy::central(names()).await?, ["ran as central"]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_worker_fails_a_tenants_job_that_forgets_tenant_aware() -> laravel::Result<()> {
    let app = application([("QUEUE_CONNECTION", "database")]);

    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        tenancy::central(async { create!(Project { name: "Central" }).await }).await?;
        globex
            .run(async { create!(Project { name: "Globex" }).await })
            .await?;

        acme.run(async { Forgetful.dispatch().await.map(drop) })
            .await?;
        acme.run(async { RecordTenant.dispatch().await.map(drop) })
            .await?;
        // A job a tenant's work means to run centrally is dispatched centrally, and runs there.
        acme.run(tenancy::central(async {
            RecordTenant.dispatch().await.map(drop)
        }))
        .await?;
        let table =
            |name: &'static str| tenancy::central(async move { db::table(name).count().await });
        assert_eq!(table("jobs").await?, 3);

        app.command("queue:work --stop-when-empty").await;

        // Every job left the queue: the forgetful one failed where it would have written to
        // central, the other ran as its tenant, and the central one ran centrally.
        assert_eq!(table("jobs").await?, 0);
        assert_eq!(table("failed_jobs").await?, 1);
        let failed = |column: &'static str| {
            tenancy::central(async move { db::table("failed_jobs").pluck::<String>(column).await })
        };
        let [payload] = failed("payload").await?.try_into().expect("one failed job");
        let [error] = failed("error").await?.try_into().expect("one failed job");
        assert!(payload.contains("Forgetful"), "{payload}");
        assert!(
            error.contains("run this as a tenant, or inside tenancy::central"),
            "{error}"
        );
        assert_eq!(acme.run(names()).await?, ["ran as acme"]);
        assert_eq!(globex.run(names()).await?, ["Globex"]);
        assert_eq!(
            tenancy::central(names()).await?,
            ["Central", "ran as central"]
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn jobs_wait_in_the_central_database() -> laravel::Result<()> {
    let app = application([("QUEUE_CONNECTION", "database")]);

    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;

        acme.run(async { RecordTenant.dispatch().await.map(drop) })
            .await?;

        let waiting = tenancy::central(async { db::table("jobs").count().await }).await?;
        assert_eq!(waiting, 1);
        app.command("queue:work --stop-when-empty").await;
        assert_eq!(acme.run(names()).await?, ["ran as acme"]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_error_for_work_that_ran_nowhere_says_what_to_do() -> laravel::Result<()> {
    let app = application([]);

    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();

        let error = names().await.expect_err("a query that ran nowhere");
        let message = error.to_string();
        assert!(message.contains("tenancy::central"), "{message}");

        Ok(())
    })
    .await
}

/// With Laravel's `refresh_database`, which sets up the default connection's database for each
/// test. The default is still the central connection while it does.
#[laravel::test]
async fn strictness_holds_in_a_refreshed_test_database() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_err() {
        return Ok(());
    }
    let app = common::create_refreshed_from(common::configure().with_env("TENANCY_STRICT", "true"));

    app.scope(async || {
        tenancy::central(async { create!(Project { name: "Central" }).await }).await?;
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        assert!(names().await.is_err());
        assert_eq!(tenancy::central(names()).await?, ["Central"]);
        assert_eq!(acme.run(names()).await?, ["Rocket"]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_name_isnt_shared_by_work_that_says_nowhere() -> laravel::Result<()> {
    use futures_util::FutureExt as _;
    use std::panic::AssertUnwindSafe;

    let app = application([]);

    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;

        // Work that's neither a tenant's nor central would get the name every tenant shares.
        let names = [
            async { tenancy::cache::key("report") }.boxed(),
            async { tenancy::redis::key("report") }.boxed(),
            async { tenancy::storage::path("report") }.boxed(),
            async { tenancy::broadcast::channel("report") }.boxed(),
            async { tenancy::broadcast::prefix() }.boxed(),
            async { tenancy::workflow::token("report") }.boxed(),
        ];
        for name in names {
            assert!(AssertUnwindSafe(name).catch_unwind().await.is_err());
        }
        assert_eq!(
            tenancy::central(async { tenancy::cache::key("report") }).await,
            "report"
        );
        assert_eq!(
            acme.run(async { tenancy::cache::key("report") }).await,
            format!("tenant:acme:{}:report", acme.id)
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_finish_callback_from_a_central_request_runs_centrally() -> laravel::Result<()> {
    let app = application([]);

    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();

        // Laravel runs a request's finish callbacks after its middleware has returned, where, in
        // strict mode, nothing is central any more.
        app.post("/central/finish").await.assert_ok();

        assert_eq!(tenancy::central(names()).await?, ["finished centrally"]);

        Ok(())
    })
    .await
}

/// Fails a pending tenant's build once its database is migrated.
async fn fail_pending_build(
    event: laravel::event::Event<tenancy::events::DatabaseCreated>,
) -> laravel::Result<()> {
    if event.tenant_key().starts_with("pending-") {
        return Err(laravel::Error::msg("the listener failed"));
    }

    Ok(())
}

async fn pending_rows() -> laravel::Result<u64> {
    tenancy::central(async {
        common::Tenant::query()
            .filter(common::Tenant::name.eq("Pending"))
            .use_write_connection()
            .count()
            .await
    })
    .await
}

#[laravel::test]
async fn pending_tenants_are_cleared_and_failed_builds_removed_in_strict_mode()
-> laravel::Result<()> {
    use tenancy::HasPending as _;

    let app = common::create_from(
        common::configure()
            .with_env("TENANCY_STRICT", "true")
            .with_events(|events, _| {
                events.listen(fail_pending_build);
            }),
    );

    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();

        // A build that fails is removed, so it's never handed out.
        app.command("tenants:pending-create --count 1")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("so it was removed");
        assert_eq!(pending_rows().await?, 0);
        assert!(common::Tenant::pull_pending().await?.is_none());

        // And a pending tenant is cleared away.
        tenancy::central(common::Tenant::create_pending()).await?;
        app.command("tenants:pending-clear")
            .await
            .assert_successful()
            .assert_error_output_contains("deleted.");
        assert_eq!(pending_rows().await?, 0);

        Ok(())
    })
    .await
}

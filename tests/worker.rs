//! Redis workers under strict tenancy. Run with scripts/test-worker.
#![cfg(feature = "redis")]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{Forgetful, Project, names, tenant};
use laravel::cache;
use laravel::db;
use laravel::model::create;
use laravel::queue::{Queueable, job};
use tenancy::queue::TenantAware;
use tenancy::testing::prelude::*;

const WORK: &str = "queue:work --queue=rs-probe --stop-when-empty";
const MIGRATE: &str = "migrate --database central --force";

fn worker(queue: &str) -> Option<laravel::foundation::ApplicationBuilder> {
    let redis = std::env::var("TENANCY_TEST_REDIS").ok()?;
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("schema")
        || !std::env::var("TENANCY_TEST_SERVER")
            .ok()?
            .starts_with("postgres")
    {
        return None;
    }
    Some(
        common::configure()
            .with_envs([
                ("TENANCY_STRICT", "true"),
                ("TENANCY_SCHEMA_ROLES", "true"),
                ("TENANCY_SCHEMA_USERS", "true"),
                ("QUEUE_CONNECTION", "redis"),
                ("SESSION_DRIVER", "database"),
                ("CACHE_STORE", "database"),
            ])
            .with_env("REDIS_QUEUE", queue)
            .with_env("REDIS_URL", redis)
            .with_env(
                "CACHE_PREFIX",
                format!("worker_{}_{queue}_", std::process::id()),
            ),
    )
}

#[laravel::test]
async fn the_worker_can_poll_redis_even_when_its_signals_are_unreadable() -> laravel::Result<()> {
    let Some(builder) = worker("rs-probe") else {
        return Ok(());
    };
    let app = common::create_from(builder);
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        assert!(
            app.command("tenants:check --json")
                .await
                .output()
                .contains("cache-queue-signals")
        );
        let warnings = tempfile::NamedTempFile::new()?;
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(Arc::new(warnings.reopen()?))
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        app.command(WORK)
            .await
            .assert_successful()
            .assert_error_output_contains("redis:rs-probe");
        let output = std::fs::read_to_string(warnings.path())?;
        assert!(
            output.contains("restart signal and paused queues"),
            "{output}"
        );
        assert!(output.contains("tenancy::central"), "{output}");
        for command in [
            "queue:pause rs-probe",
            "queue:continue rs-probe",
            "queue:restart",
        ] {
            app.command(command).await.assert_failed();
        }
        assert!(cache::get::<String>("report").await.is_err());
        assert!(names().await.is_err());
        Ok(())
    })
    .await
}

#[derive(Queueable)]
struct Failing;

#[job(tries = 3, max_errors = 1)]
impl Failing {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        cache::increment_or_add("attempts", 1, Duration::from_secs(60)).await?;
        cache::put("report", "acme", Duration::from_secs(60)).await?;
        Err(laravel::abort_with(500, "failed on purpose"))
    }
}

#[derive(Queueable)]
struct Report;

#[job(unique)]
impl Report {
    fn unique_id(&self) -> String {
        tenancy::cache::key("report")
    }

    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let name = tenancy::key().expect("tenant");
        cache::put("report", &name, Duration::from_secs(60)).await?;
        create!(Project { name: name }).await?;
        Ok(())
    }
}

#[laravel::test]
async fn a_failed_job_leaves_no_tenant_for_the_next_job() -> laravel::Result<()> {
    let Some(builder) = worker("failures") else {
        return Ok(());
    };
    failed_job(builder, 3).await
}

async fn failed_job(
    builder: laravel::foundation::ApplicationBuilder,
    attempts: i64,
) -> laravel::Result<()> {
    let app = common::create_from(builder);
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        acme.run(async { Failing.dispatch().await }).await?;
        acme.run(async { Forgetful.dispatch().await }).await?;
        globex
            .run(async { common::RecordTenant.dispatch().await })
            .await?;
        app.command("queue:work --stop-when-empty")
            .await
            .assert_successful();
        let errors =
            tenancy::central(async { db::table("failed_jobs").pluck::<String>("error").await })
                .await?;
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(
            errors
                .iter()
                .any(|error| error.contains("tenancy::central")),
            "{errors:?}"
        );
        assert!(
            errors
                .iter()
                .any(|error| error.contains("failed on purpose")),
            "{errors:?}"
        );
        assert_eq!(
            acme.run(cache::get::<i64>("attempts")).await?,
            Some(attempts)
        );
        assert_eq!(
            acme.run(cache::get::<String>("report")).await?.as_deref(),
            Some("acme")
        );
        assert_eq!(globex.run(cache::get::<String>("report")).await?, None);
        assert_eq!(globex.run(names()).await?, ["ran as globex"]);
        assert!(acme.run(names()).await?.is_empty());
        assert!(tenancy::central(names()).await?.is_empty());
        assert!(names().await.is_err());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn concurrent_unique_chains_release_each_link_on_the_named_lock_connection()
-> laravel::Result<()> {
    let Some(builder) = worker("chains") else {
        return Ok(());
    };
    unique_chains(builder.with_env("DB_CACHE_LOCK_CONNECTION", "central")).await
}

async fn unique_chains(builder: laravel::foundation::ApplicationBuilder) -> laravel::Result<()> {
    let app = common::create_from(builder);
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let dispatch = || async {
            laravel::queue::chain((Report, Report))
                .await
                .map(|id| id.is_some())
        };
        for count in [2, 4] {
            let (a, b, c, d) = tokio::join!(
                acme.run(dispatch()),
                acme.run(dispatch()),
                globex.run(dispatch()),
                globex.run(dispatch())
            );
            assert_ne!(a?, b?);
            assert_ne!(c?, d?);
            app.command("queue:work --stop-when-empty --concurrency=2")
                .await
                .assert_successful();
            for tenant in [&acme, &globex] {
                assert_eq!(tenant.run(names()).await?, vec![tenant.slug.clone(); count]);
                assert_eq!(
                    tenant.run(cache::get::<String>("report")).await?,
                    Some(tenant.slug.clone())
                );
            }
            assert_eq!(
                tenancy::central(async { db::table("failed_jobs").count().await }).await?,
                0
            );
        }
        assert!(cache::get::<String>("report").await.is_err());
        assert!(tenancy::central(names()).await?.is_empty());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn overlapping_schedulers_share_locks_without_sharing_application_cache()
-> laravel::Result<()> {
    let Some(builder) = worker("schedule") else {
        return Ok(());
    };
    schedulers(builder, "redis").await
}

async fn schedulers(
    builder: laravel::foundation::ApplicationBuilder,
    store: &'static str,
) -> laravel::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    let runs = Arc::new(AtomicUsize::new(0));
    let elected = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let app = common::create_from(builder.with_schedule({
        let (runs, elected) = (runs.clone(), elected.clone());
        let (entered, release) = (entered.clone(), release.clone());
        move |schedule, _| {
            schedule.use_cache(store);
            schedule
                .call(move || {
                    let (entered, release) = (entered.clone(), release.clone());
                    let runs = runs.clone();
                    async move {
                        assert!(names().await.is_err());
                        assert!(cache::get::<String>("report").await.is_err());
                        if runs.fetch_add(1, Ordering::SeqCst) == 0 {
                            entered.notify_one();
                            release.notified().await;
                        }
                    }
                })
                .name("overlap")
                .every_minute()
                .without_overlapping();
            schedule
                .call(move || {
                    let elected = elected.clone();
                    async move {
                        elected.fetch_add(1, Ordering::SeqCst);
                    }
                })
                .name("election")
                .every_minute()
                .on_one_runner();
        }
    }));
    app.travel_to(
        "2026-12-10T12:00:00Z"
            .parse::<laravel::time::Timestamp>()
            .unwrap(),
    );
    app.command(MIGRATE).await.assert_successful();
    let owner = tokio::spawn({
        let app = app.clone();
        async move { app.command("schedule:run").await }
    });
    tokio::time::timeout(Duration::from_secs(10), entered.notified()).await?;
    app.command("schedule:run").await.assert_successful();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    release.notify_one();
    owner.await?.assert_successful();
    assert_eq!(elected.load(Ordering::SeqCst), 1);
    app.command("schedule:run").await.assert_successful();
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    assert_eq!(elected.load(Ordering::SeqCst), 1);
    app.travel(Duration::from_secs(60));
    app.command("schedule:run").await.assert_successful();
    assert_eq!(elected.load(Ordering::SeqCst), 2);
    Ok(())
}

#[laravel::test]
async fn a_worker_poll_never_moves_tenant_values_to_a_shared_fallback() -> laravel::Result<()> {
    let Some(builder) = worker("fallback") else {
        return Ok(());
    };
    let app = common::create_from(builder.with_env("CACHE_STORE", "failover"));
    if let Err(error) = app.boot().await {
        assert!(
            format!("{error:#}").contains("shared fallback"),
            "{error:#}"
        );
        return Ok(());
    }
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        app.command("queue:work --stop-when-empty")
            .await
            .assert_successful();
        acme.run(cache::put("report", "acme", Duration::from_secs(60)))
            .await?;
        assert_eq!(globex.run(cache::get::<String>("report")).await?, None);
        Ok(())
    })
    .await
}

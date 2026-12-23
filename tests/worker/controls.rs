//! Compiled by scripts/test-worker in a consuming application with the queue patch.
use super::*;
use laravel::time::ToSpan;

fn configured(queue: &str) -> laravel::foundation::ApplicationBuilder {
    worker(queue)
        .expect("PostgreSQL schemas and Redis")
        .with_services(|app| {
            app.queue().use_cache("redis");
        })
        .with_env("REDIS_CACHE_LOCK_CONNECTION", "cache")
}

#[laravel::test]
async fn errors_count_before_tries_run_out() -> laravel::Result<()> {
    failed_job(configured("counted"), 1).await
}

#[laravel::test]
async fn unique_chains_need_no_central_lock_connection() -> laravel::Result<()> {
    unique_chains(configured("locked")).await
}

#[laravel::test]
async fn schedulers_can_still_use_their_own_store() -> laravel::Result<()> {
    schedulers(
        configured("independent")
            .with_env("REDIS_CACHE_DB", "99")
            .with_config(|config, _| {
                config.cache.add_store(
                    "scheduler",
                    laravel::config::cache::RedisStore::new().connection("default"),
                );
            }),
        "scheduler",
    )
    .await
}

#[laravel::test]
async fn workers_read_signals_outside_jobs() -> laravel::Result<()> {
    let builder = configured("rs-probe");
    let app = common::create_from(builder);
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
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
        assert!(output.is_empty(), "{output}");
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        for key in [
            "laravel:queue-paused:redis:rs-probe",
            "laravel:queues-paused",
            "laravel:queue-restart",
            "user:7:sam@example.com",
        ] {
            for agency in [&acme, &globex] {
                agency
                    .run(cache::put(key, &agency.slug, 60.seconds()))
                    .await?;
            }
            for agency in [&acme, &globex] {
                assert_eq!(
                    agency.run(cache::get::<String>(key)).await?,
                    Some(agency.slug.clone())
                );
            }
            assert_eq!(cache::store("redis")?.get::<String>(key).await?, None);
        }
        acme.run(async { common::RecordTenant.dispatch().await })
            .await?;
        app.command("queue:pause rs-probe")
            .await
            .assert_successful();
        app.command(WORK)
            .await
            .assert_successful()
            .assert_error_output_contains("paused");
        assert!(acme.run(names()).await?.is_empty());
        assert_waiting("rs-probe").await?;
        app.command("queue:pause --all").await.assert_successful();
        app.command("queue:continue rs-probe")
            .await
            .assert_successful()
            .assert_error_output_contains("still paused");
        app.command(WORK).await.assert_successful();
        assert_waiting("rs-probe").await?;
        app.command("queue:continue --all")
            .await
            .assert_successful();
        app.command(WORK).await.assert_successful();
        assert_eq!(acme.run(names()).await?, ["ran as acme"]);
        acme.run(async { Stop.dispatch().await }).await?;
        acme.run(async { common::RecordTenant.dispatch().await })
            .await?;
        let running = tokio::spawn({
            let app = app.clone();
            async move { app.command("queue:work --sleep=1").await }
        });
        tokio::time::timeout(Duration::from_secs(10), STARTED.notified()).await?;
        app.command("queue:restart").await.assert_successful();
        FINISH.notify_one();
        let result = tokio::time::timeout(Duration::from_secs(10), running).await??;
        result
            .assert_successful()
            .assert_error_output_contains("Restart signal received");
        let mut recorded = acme.run(names()).await?;
        recorded.sort();
        assert_eq!(recorded, ["finished", "ran as acme"]);
        app.command(WORK).await.assert_successful();
        assert_eq!(acme.run(names()).await?.len(), 3);
        assert!(cache::get::<String>("report").await.is_err());
        assert!(names().await.is_err());
        Ok(())
    })
    .await
}

static STARTED: tokio::sync::Notify = tokio::sync::Notify::const_new();
static FINISH: tokio::sync::Notify = tokio::sync::Notify::const_new();

#[derive(Queueable)]
struct Stop;

#[job]
impl Stop {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }
    async fn handle(self) -> laravel::Result<()> {
        STARTED.notify_one();
        FINISH.notified().await;
        create!(Project { name: "finished" }).await?;
        Ok(())
    }
}

#[derive(Queueable)]
struct UniqueFailure;

#[job(unique, tries = 3, max_errors = 2)]
impl UniqueFailure {
    fn unique_id(&self) -> String {
        tenancy::cache::key("failure")
    }
    fn middleware(&self) -> TenantAware {
        TenantAware
    }
    async fn handle(self) -> laravel::Result<()> {
        cache::increment_or_add("attempts", 1, Duration::from_secs(120)).await?;
        Err(laravel::abort_with(500, "failed on purpose"))
    }
}

#[laravel::test]
async fn a_retry_holds_a_tenants_unique_lock_until_terminal_failure() -> laravel::Result<()> {
    let builder = configured("errors").with_env("CACHE_STORE", "tenant-database");
    let app = common::create_from(builder);
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        app.command("tenants:check --json")
            .await
            .assert_successful()
            .assert_output_missing("cache-queue-signals")
            .assert_output_missing("cache-tenant-queue-locks");
        let push = || async { UniqueFailure.dispatch().await.map(|id| id.is_some()) };
        assert!(acme.run(push()).await?);
        app.command("queue:work --max-jobs=1 --stop-when-empty")
            .await
            .assert_successful();
        assert!(!acme.run(push()).await?);
        app.command("queue:work --stop-when-empty")
            .await
            .assert_successful();
        assert_eq!(acme.run(cache::get::<i64>("attempts")).await?, Some(2));
        assert!(acme.run(push()).await?);
        app.command("queue:work --stop-when-empty")
            .await
            .assert_successful();
        assert_eq!(acme.run(cache::get::<i64>("attempts")).await?, Some(4));
        assert!(cache::get::<i64>("attempts").await.is_err());
        Ok(())
    })
    .await
}

async fn assert_waiting(queue: &str) -> laravel::Result<()> {
    let sizes = laravel::queue::manager()
        .sizes("redis", queue)
        .await?
        .expect("Redis reports queue sizes");
    assert_eq!((sizes.pending, sizes.reserved), (1, 0));
    Ok(())
}

#[laravel::test]
async fn a_control_outage_leaves_the_job_for_a_healthy_worker() -> laravel::Result<()> {
    // This Redis server accepts the transport on DB 0 but refuses SELECT 99.
    let app = common::create_from(configured("outage").with_env("REDIS_CACHE_DB", "99"));
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async { common::RecordTenant.dispatch().await })
            .await?;
        for command in [
            "queue:pause outage",
            "queue:continue outage",
            "queue:restart",
        ] {
            app.command(command).await.assert_failed();
        }
        app.command("queue:work --stop-when-empty")
            .await
            .assert_failed()
            .assert_error_output_contains("restart signal");
        assert_waiting("outage").await?;
        app.command("tenants:check --json")
            .await
            .assert_failed()
            .assert_output_contains("cache-queue-signals")
            .assert_output_contains("restart signal");
        assert!(acme.run(names()).await?.is_empty());
        assert!(acme.run(async { Report.dispatch().await }).await.is_err());
        assert!(names().await.is_err());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_unknown_or_unshared_store_stops_boot() -> laravel::Result<()> {
    for name in [
        "missing",
        "discard",
        "memory",
        "database",
        "tenant-database",
        "tenant-redis",
        "failover",
    ] {
        let result = worker("invalid")
            .unwrap()
            .with_services(move |app| {
                app.queue().use_cache(name);
            })
            .try_create();
        let error = result.expect_err("invalid queue cache");
        assert!(
            format!("{error:#}").contains(&format!("queue cache store `{name}`")),
            "{error:#}"
        );
    }
    for (key, value) in [
        ("REDIS_CACHE_CONNECTION", "missing"),
        ("REDIS_CACHE_LOCK_CONNECTION", "missing"),
        ("CACHE_PREFIX", " "),
    ] {
        let error = configured("invalid")
            .with_env(key, value)
            .try_create()
            .expect_err("invalid queue cache");
        assert!(
            format!("{error:#}").contains("queue cache store `redis`"),
            "{error:#}"
        );
    }
    let app = common::create_from(configured("mixed").with_env("CACHE_STORE", "failover"));
    let error = app.boot().await.expect_err("mixed cache failover");
    assert!(
        format!("{error:#}").contains("shared fallback"),
        "{error:#}"
    );
    Ok(())
}

#[derive(Queueable)]
struct Digest {
    record: i64,
    revision: i64,
}

#[job(debounce_for = 1.seconds(), max_wait = 10.seconds())]
impl Digest {
    fn debounce_id(&self) -> String {
        tenancy::cache::key(&self.record.to_string())
    }

    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let name = format!(
            "{}:{}:{}",
            tenancy::key().unwrap(),
            self.record,
            self.revision
        );
        create!(Project { name: name }).await?;
        Ok(())
    }
}

#[laravel::test]
async fn agencies_debounce_the_same_record_independently() -> laravel::Result<()> {
    let app = common::create_from(configured("digest"));
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        for revision in [1, 2] {
            for agency in [&acme, &globex] {
                agency
                    .run(async {
                        Digest {
                            record: 7,
                            revision,
                        }
                        .dispatch()
                        .await
                    })
                    .await?;
            }
        }
        tokio::time::sleep(Duration::from_millis(1500)).await;
        app.command("queue:work --stop-when-empty --concurrency=2")
            .await
            .assert_successful();
        assert_eq!(acme.run(names()).await?, ["acme:7:2"]);
        assert_eq!(globex.run(names()).await?, ["globex:7:2"]);
        assert!(tenancy::central(names()).await?.is_empty());
        Ok(())
    })
    .await
}

#[derive(Queueable)]
struct Expiring;

#[job(unique_for = 2.seconds())]
impl Expiring {
    fn unique_id(&self) -> String {
        tenancy::cache::key("7")
    }

    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        create!(Project { name: "done" }).await?;
        Ok(())
    }
}

#[laravel::test]
async fn a_late_completion_cannot_free_the_next_owners_lock() -> laravel::Result<()> {
    let app = common::create_from(configured("expiry"));
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        let send = || async { Expiring.dispatch().await.map(|id| id.is_some()) };
        assert!(acme.run(send()).await?);
        assert!(!acme.run(send()).await?);
        tokio::time::sleep(Duration::from_millis(2100)).await;
        assert!(acme.run(send()).await?);
        app.command("queue:work --stop-when-empty --max-jobs=1")
            .await
            .assert_successful();
        assert_eq!(acme.run(names()).await?, ["done"]);
        assert!(!acme.run(send()).await?);
        app.command("queue:work --stop-when-empty")
            .await
            .assert_successful();
        assert_eq!(acme.run(names()).await?, ["done", "done"]);
        Ok(())
    })
    .await
}

#[derive(Queueable)]
struct Cancelled;

#[job(timeout = 1.seconds(), tries = 3, max_errors = 1)]
impl Cancelled {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        cache::increment_or_add("entered", 1, 60.seconds()).await?;
        std::future::pending().await
    }
}

#[laravel::test]
async fn a_timeout_drops_the_scope_and_counts_once() -> laravel::Result<()> {
    let app = common::create_from(configured("timeout"));
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        acme.run(async { Cancelled.dispatch().await }).await?;
        acme.run(async { Forgetful.dispatch().await }).await?;
        globex
            .run(async { common::RecordTenant.dispatch().await })
            .await?;
        app.command("queue:work --stop-when-empty")
            .await
            .assert_successful();
        assert_eq!(acme.run(cache::get::<i64>("entered")).await?, Some(1));
        assert_eq!(globex.run(cache::get::<i64>("entered")).await?, None);
        assert_eq!(globex.run(names()).await?, ["ran as globex"]);
        assert!(acme.run(names()).await?.is_empty());
        assert!(tenancy::central(names()).await?.is_empty());
        assert_eq!(
            tenancy::central(async { db::table("failed_jobs").count().await }).await?,
            2
        );
        assert!(names().await.is_err());
        Ok(())
    })
    .await
}

// Both slots must be occupied before we break the control connection.
static OCCUPIED: std::sync::LazyLock<tokio::sync::Barrier> =
    std::sync::LazyLock::new(|| tokio::sync::Barrier::new(3));
static FIRST: tokio::sync::Notify = tokio::sync::Notify::const_new();
static SECOND: tokio::sync::Notify = tokio::sync::Notify::const_new();

#[derive(Queueable)]
struct Hold {
    first: bool,
}

#[job]
impl Hold {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        OCCUPIED.wait().await;
        if self.first {
            FIRST.notified().await;
        } else {
            SECOND.notified().await;
        }
        create!(Project { name: "finished" }).await?;
        Ok(())
    }
}

#[laravel::test]
async fn losing_signals_drains_running_jobs_and_stops_reservations() -> laravel::Result<()> {
    let app = common::create_from(configured("drain"));
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        for first in [true, false] {
            acme.run(async { Hold { first }.dispatch().await }).await?;
        }
        acme.run(async { common::RecordTenant.dispatch().await })
            .await?;
        let running = tokio::spawn({
            let app = app.clone();
            async move {
                app.command("queue:work --concurrency=2 --stop-when-empty")
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(10), OCCUPIED.wait()).await?;
        let connection = laravel::config().redis.connections["cache"].clone();
        laravel::redis::manager().add_connection("cache", connection.clone().database(99));
        FIRST.notify_one();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!running.is_finished());
        SECOND.notify_one();
        tokio::time::timeout(Duration::from_secs(10), running)
            .await??
            .assert_failed()
            .assert_error_output_contains("restart signal");
        assert_eq!(acme.run(names()).await?, ["finished", "finished"]);
        assert_waiting("drain").await?;
        laravel::redis::manager().add_connection("cache", connection);
        app.command("queue:work --stop-when-empty")
            .await
            .assert_successful();
        assert_eq!(acme.run(names()).await?.len(), 3);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_previous_workers_running_marker_counts_as_an_error() -> laravel::Result<()> {
    let app = common::create_from(configured("interrupted"));
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        let id = acme.run(async { Failing.dispatch().await }).await?.unwrap();
        // Leave exactly the marker a killed worker would have left.
        let key = format!("laravel:job-running:{id}");
        cache::store("redis")?.put(&key, true, 60.seconds()).await?;
        app.command("queue:work --stop-when-empty")
            .await
            .assert_successful();
        assert_eq!(acme.run(cache::get::<i64>("attempts")).await?, None);
        assert!(!cache::store("redis")?.has(&key).await?);
        let errors =
            tenancy::central(async { db::table("failed_jobs").pluck::<String>("error").await })
                .await?;
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("max_errors"), "{errors:?}");
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_burst_only_runs_the_last_revision() -> laravel::Result<()> {
    let app = common::create_from(configured("burst"));
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async {
            let jobs: Vec<_> = (0..32)
                .map(|revision| {
                    laravel::task::spawn(async move {
                        Digest {
                            record: 7,
                            revision,
                        }
                        .dispatch()
                        .await
                    })
                })
                .collect();
            for handle in jobs {
                handle.await??;
            }
            Digest {
                record: 7,
                revision: 32,
            }
            .dispatch()
            .await
        })
        .await?;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        app.command("queue:work --stop-when-empty --concurrency=2")
            .await
            .assert_successful();
        assert_eq!(acme.run(names()).await?, ["acme:7:32"]);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_failed_push_rolls_back_its_debounce_claim_in_a_named_store() -> laravel::Result<()> {
    use laravel::config::cache::RedisStore;
    use laravel::queue::Job;

    let builder = worker("rollback")
        .unwrap()
        .with_config(|config, _| {
            let controls = config.redis.connections["cache"].clone().database(2);
            config.redis.add_connection("controls", controls);
            config.cache.add_store(
                "workers",
                RedisStore::new()
                    .connection("controls")
                    .lock_connection("controls"),
            );
        })
        .with_services(|app| {
            app.queue().use_cache("workers");
        });
    let app = common::create_from(builder);
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        let connection = laravel::config().redis.connections["default"].clone();
        let push = |revision| async move {
            Digest {
                record: 7,
                revision,
            }
            .dispatch()
            .await
        };
        let id = acme.run(push(1)).await?.unwrap();
        let key = acme
            .run(async {
                format!(
                    "laravel:debounce:{}:{}",
                    Digest::NAME,
                    tenancy::cache::key("7")
                )
            })
            .await;
        let store = cache::store("workers")?;
        assert_eq!(store.get::<laravel::queue::JobId>(&key).await?, Some(id));
        assert!(!cache::store("redis")?.has(&key).await?);

        laravel::redis::manager().add_connection("default", connection.clone().database(99));
        assert!(acme.run(push(2)).await.is_err());
        assert!(!store.has(&key).await?);
        laravel::redis::manager().add_connection("default", connection);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        app.command(WORK).await.assert_successful();
        assert_eq!(acme.run(names()).await?, ["acme:7:1"]);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_broken_lock_connection_fails_the_check_even_when_signals_work() -> laravel::Result<()> {
    let builder = configured("lock-outage")
        .with_config(|config, _| {
            let broken = config.redis.connections["cache"].clone().database(99);
            config.redis.add_connection("broken", broken);
        })
        .with_env("REDIS_CACHE_LOCK_CONNECTION", "broken");
    let app = common::create_from(builder);
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        app.command("queue:pause lock-outage")
            .await
            .assert_successful();
        app.command("tenants:check --json")
            .await
            .assert_failed()
            .assert_output_contains("cache-queue-signals")
            .assert_output_contains("queue locks");
        assert!(acme.run(async { Report.dispatch().await }).await.is_err());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn moving_queue_locks_keeps_application_lock_warnings_accurate() -> laravel::Result<()> {
    let builder = configured("app-locks").with_env("DB_CACHE_LOCK_CONNECTION", "central");
    let app = common::create_from(builder);
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        app.command("tenants:check --json")
            .await
            .assert_successful()
            .assert_output_contains("cache-locks-pinned")
            .assert_output_missing("unique job")
            .assert_output_missing("cache-queue-signals");
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_debounce_read_error_leaves_the_reservation_unsettled() -> laravel::Result<()> {
    use laravel::queue::Job;
    let app = common::create_from(configured("bad-claim"));
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        let key = acme
            .run(async {
                Digest {
                    record: 7,
                    revision: 1,
                }
                .dispatch()
                .await?;
                Ok::<_, laravel::Error>(format!(
                    "laravel:debounce:{}:{}",
                    Digest::NAME,
                    tenancy::cache::key("7")
                ))
            })
            .await?;
        cache::store("redis")?
            .put(&key, false, 60.seconds())
            .await?;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_unsettled(&app, "bad-claim").await?;
        assert!(acme.run(names()).await?.is_empty());
        Ok(())
    })
    .await
}

#[derive(Queueable)]
struct LostCache;

#[job(tries = 3, max_errors = 1)]
impl LostCache {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        create!(Project { name: "attempt" }).await?;
        let connection = laravel::config().redis.connections["cache"].clone();
        laravel::redis::manager().add_connection("cache", connection.database(99));
        Err(laravel::abort_with(500, "failed on purpose"))
    }
}

#[laravel::test]
async fn a_failed_error_count_preserves_the_interrupted_attempt() -> laravel::Result<()> {
    let app = common::create_from(configured("lost-count"));
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        let id = acme
            .run(async { LostCache.dispatch().await })
            .await?
            .unwrap();
        assert_unsettled(&app, "lost-count").await?;
        let connection = laravel::config().redis.connections["cache"].clone();
        laravel::redis::manager().add_connection("cache", connection);
        assert!(
            cache::store("redis")?
                .has(&format!("laravel:job-running:{id}"))
                .await?
        );
        assert_eq!(acme.run(names()).await?, ["attempt"]);
        Ok(())
    })
    .await
}

async fn assert_unsettled(app: &laravel::Application, queue: &str) -> laravel::Result<()> {
    app.command(WORK)
        .await
        .assert_failed()
        .assert_error_output_contains("queue cache");
    let sizes = laravel::queue::manager()
        .sizes("redis", queue)
        .await?
        .unwrap();
    assert_eq!((sizes.pending, sizes.reserved), (0, 1));
    assert_eq!(
        tenancy::central(async { db::table("failed_jobs").count().await }).await?,
        0
    );
    assert!(names().await.is_err());
    Ok(())
}

#[laravel::test]
async fn an_expired_debounce_window_runs_now_and_starts_a_new_wait() -> laravel::Result<()> {
    use laravel::queue::Job;
    let app = common::create_from(configured("wait"));
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        let key = acme
            .run(async {
                format!(
                    "laravel:debounce-wait:{}:{}",
                    Digest::NAME,
                    tenancy::cache::key("7")
                )
            })
            .await;
        let store = cache::store("redis")?;
        store.put(&key, 1_i64, 60.seconds()).await?;
        acme.run(async {
            Digest {
                record: 7,
                revision: 1,
            }
            .dispatch()
            .await
        })
        .await?;
        assert!(!store.has(&key).await?);
        assert_waiting("wait").await?;
        acme.run(async {
            Digest {
                record: 7,
                revision: 2,
            }
            .dispatch()
            .await
        })
        .await?;
        assert!(store.has(&key).await?);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        app.command(WORK).await.assert_successful();
        assert_eq!(acme.run(names()).await?, ["acme:7:1", "acme:7:2"]);
        assert!(!store.has(&key).await?);
        Ok(())
    })
    .await
}

#[derive(Queueable)]
struct BreakLockConnection;

#[job(unique_for = 60.seconds())]
impl BreakLockConnection {
    fn unique_id(&self) -> String {
        tenancy::cache::key("chain")
    }

    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        create!(Project { name: "first" }).await?;
        let connection = laravel::config().redis.connections["cache"].clone();
        laravel::redis::manager().add_connection("cache", connection.database(99));
        Ok(())
    }
}

#[laravel::test]
async fn an_unreleased_chain_lock_stops_the_worker_before_the_next_link() -> laravel::Result<()> {
    let app = common::create_from(configured("lost-lock"));
    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async { laravel::queue::chain((BreakLockConnection, Report)).await })
            .await?;
        assert_unsettled(&app, "lost-lock").await?;
        assert_eq!(acme.run(names()).await?, ["first"]);
        Ok(())
    })
    .await
}

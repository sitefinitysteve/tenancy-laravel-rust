//! The tenant cache stores: every key and lock named after the tenant whose work uses it, so
//! tenants sharing a store, and central work, never read or replace each other's entries.
//!
//! Each test sets `CACHE_STORE` to one of the package's tenant stores and uses the ordinary
//! `laravel::cache` calls, with no prefix of its own. `TENANCY_TEST_CACHE` picks the store, so
//! the same tests run on each: `tenant-memory` by default, `tenant-database`, or `tenant-redis`
//! with the `redis` feature. Set `TENANCY_TEST_REDIS` to a dedicated test server's URL
//! or `TENANCY_TEST_REDIS_CLUSTER` to a test cluster's seed URL.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Tenant, User, tenant};
use futures_util::FutureExt;
use laravel::cache::{self, MemoryStore, Store};
use laravel::config::cache::StoreConfig;
use laravel::db;
use laravel::http::{Next, Request, Response, middleware};
use laravel::model::create;
use laravel::queue::{Queueable, job};
use laravel::routing::Router;
use tenancy::queue::TenantAware;
use tenancy::testing::prelude::*;

/// The tenant store these tests run on.
fn store() -> &'static str {
    static STORE: std::sync::LazyLock<&'static str> =
        std::sync::LazyLock::new(|| match std::env::var("TENANCY_TEST_CACHE").as_deref() {
            Ok("tenant-database") => "tenant-database",
            Ok("tenant-redis") => "tenant-redis",
            Ok("tenant-memory") | Err(_) => "tenant-memory",
            Ok(other) => panic!("`TENANCY_TEST_CACHE={other}` isn't one of the tenant stores"),
        });

    *STORE
}

/// A cache prefix no other test's application has, since persistent stores are shared by every
/// test running at once, and each test's first tenant has the same key and primary key.
fn unique_prefix(start: &str) -> &'static str {
    static TESTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let test = TESTS.fetch_add(1, Ordering::Relaxed);

    Box::leak(format!("{start}tenancy_test_{}_{test}_", std::process::id()).into_boxed_str())
}

/// The test application's builder, with a cache prefix of its own.
fn configure() -> laravel::foundation::ApplicationBuilder {
    let app = common::configure().with_env("CACHE_PREFIX", unique_prefix(""));
    #[cfg(feature = "redis")]
    if let Ok(seed) = std::env::var("TENANCY_TEST_REDIS_CLUSTER") {
        return app.with_config(move |config, _| {
            let cluster = laravel::config::redis::ConnectionConfig::cluster([seed.clone()]);
            config.redis.add_connection("cache", cluster.clone());
            config.redis.add_connection("default", cluster);
        });
    }
    match std::env::var("TENANCY_TEST_REDIS") {
        Ok(url) => app.with_env("REDIS_URL", url),
        Err(_) => app,
    }
}

/// An application whose default cache store is the tenant store under test.
fn scoped_app() -> Application {
    common::create_from(configure().with_env("CACHE_STORE", store()))
}

const HOUR: Duration = Duration::from_secs(3600);

#[laravel::test]
async fn one_repository_keeps_concurrent_tenants_and_central_apart() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        // Three pieces of work write the same keys at the same time through the one store.
        let write = |owner: &'static str| async move {
            cache::put("report", owner, HOUR).await?;
            cache::put_many([("theme", owner)], HOUR).await?;
            let added = cache::add("first", owner, HOUR).await?;
            let visits = cache::increment_or_add("visits", 1, HOUR).await?;
            Ok::<_, laravel::Error>((added, visits))
        };
        let (acme_wrote, globex_wrote, central_wrote) = futures_util::try_join!(
            acme.run(write("acme")),
            globex.run(write("globex")),
            tenancy::central(write("central")),
        )?;
        // Each was the first to add, and counted one visit of its own.
        assert_eq!(acme_wrote, (true, 1));
        assert_eq!(globex_wrote, (true, 1));
        assert_eq!(central_wrote, (true, 1));

        let read = || async {
            Ok::<_, laravel::Error>((
                cache::get::<String>("report").await?,
                cache::many::<String>(["theme", "missing", "theme"]).await?,
                cache::get::<String>("first").await?,
            ))
        };
        let owned = |owner: &str| {
            (
                Some(owner.to_owned()),
                vec![Some(owner.to_owned()), None, Some(owner.to_owned())],
                Some(owner.to_owned()),
            )
        };
        assert_eq!(acme.run(read()).await?, owned("acme"));
        assert_eq!(globex.run(read()).await?, owned("globex"));
        assert_eq!(tenancy::central(read()).await?, owned("central"));

        // Forgetting one tenant's entry leaves the others'.
        assert!(acme.run(cache::forget("report")).await?);
        assert_eq!(acme.run(cache::get::<String>("report")).await?, None);
        assert_eq!(
            globex.run(cache::get::<String>("report")).await?.as_deref(),
            Some("globex")
        );
        assert_eq!(
            tenancy::central(cache::get::<String>("report"))
                .await?
                .as_deref(),
            Some("central")
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_reused_key_inherits_neither_entries_nor_locks() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let first = tenant("acme").await?;
        let held = first
            .run(async {
                cache::put("report", "the first acme's", HOUR).await?;
                let lock = cache::lock("import", 1.hours())?;
                assert!(lock.acquire().await?);
                Ok::<_, laravel::Error>(lock.owner().to_owned())
            })
            .await?;

        // The tenant is deleted, and its key given to a new customer.
        first.drop_database().await?;
        Tenant::query().delete().await?;
        let second = tenant("acme").await?;
        assert_ne!(first.id, second.id);

        let (report, taken, owner_released) = second
            .run(async {
                let report = cache::get::<String>("report").await?;
                let taken = cache::lock("import", 1.hours())?.acquire().await?;
                // The first tenant's token, presented by the second, releases nothing of the
                // first's.
                let released = cache::restore_lock("import", &held)?.release().await?;
                Ok::<_, laravel::Error>((report, taken, released))
            })
            .await?;
        assert_eq!(report, None);
        assert!(taken, "the first acme's lock blocked the second");
        assert!(!owner_released);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_carried_job_cannot_read_central_before_it_binds() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        tenancy::central(cache::put("report", "central's", HOUR)).await?;

        // A job with no `TenantAware`, dispatched by acme, carries acme but doesn't run as it.
        acme.run(async { ReadReportUnbound.dispatch().await.map(drop) })
            .await?;
        let read = READ.lock().unwrap_or_else(|e| e.into_inner()).take();
        let error = read
            .expect("the job ran")
            .expect_err("an unbound job read the cache");
        assert!(error.contains("doesn't run as it yet"), "{error}");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_job_a_tenant_dispatched_cannot_flush_from_central() -> laravel::Result<()> {
    let app = queued_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        tenancy::central(cache::put("report", "central's", HOUR)).await?;
        globex.run(cache::put("report", "globex's", HOUR)).await?;

        // A job with no `TenantAware`, dispatched by acme, carries acme even inside
        // `tenancy::central`, so it can't clear every tenant's entries from there.
        acme.run(async { FlushUnbound.dispatch().await.map(drop) })
            .await?;
        work(&app).await;
        let flushed = FLUSHED.lock().unwrap_or_else(|e| e.into_inner()).take();
        let error = flushed
            .expect("the job ran")
            .expect_err("a job acme dispatched flushed the store");
        assert!(error.contains("can't flush"), "{error}");
        assert_eq!(
            tenancy::central(cache::get::<String>("report"))
                .await?
                .as_deref(),
            Some("central's")
        );
        assert_eq!(
            globex.run(cache::get::<String>("report")).await?.as_deref(),
            Some("globex's")
        );

        Ok(())
    })
    .await
}

static FLUSHED: Mutex<Option<Result<(), String>>> = Mutex::new(None);

#[derive(Queueable)]
pub struct FlushUnbound;

#[job]
impl FlushUnbound {
    async fn handle(self) -> laravel::Result<()> {
        let flushed = tenancy::central(cache::flush())
            .await
            .map_err(|error| error.to_string());
        *FLUSHED.lock().unwrap_or_else(|e| e.into_inner()) = Some(flushed);

        Ok(())
    }
}

static READ: Mutex<Option<Result<Option<String>, String>>> = Mutex::new(None);

#[derive(Queueable)]
pub struct ReadReportUnbound;

#[job]
impl ReadReportUnbound {
    async fn handle(self) -> laravel::Result<()> {
        let read = cache::get::<String>("report")
            .await
            .map_err(|error| error.to_string());
        *READ.lock().unwrap_or_else(|e| e.into_inner()) = Some(read);

        Ok(())
    }
}

#[laravel::test]
async fn a_scoped_store_refuses_work_nowhere_or_without_a_context() -> laravel::Result<()> {
    let app = common::create_from(
        configure().with_envs([("CACHE_STORE", store()), ("TENANCY_STRICT", "true")]),
    );
    app.scope(async || {
        app.command("migrate --database central --force")
            .await
            .assert_successful();
        tenancy::central(cache::put("report", "central's", HOUR)).await?;

        // Strict mode's unscoped work is neither a tenant's nor central.
        let nowhere = cache::get::<String>("report")
            .await
            .expect_err("strict unscoped work read the cache");
        assert!(nowhere.to_string().contains("TENANCY_STRICT"), "{nowhere}");

        // A raw task has no context at all. Laravel's repository refuses it before any store is
        // reached; a tenant store used directly fails too, rather than read central.
        let store = tenancy::cache::TenantStore::new(MemoryStore::default());
        tenancy::central(store.put("report", "central's".to_owned(), HOUR)).await?;
        let outside = tokio::spawn(async move { store.get("report").await })
            .await
            .expect("the task finished");
        assert!(
            outside.is_err(),
            "work outside the application read the cache"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn memo_keys_keep_both_sides_of_identification_apart() -> laravel::Result<()> {
    let app = common::create_from(
        configure()
            .with_env("CACHE_STORE", store())
            .with_middleware(|middleware, _| {
                middleware.prepend(memoize_around);
            })
            .with_routing(|routing, _| {
                routing.routes(|route: &mut Router| {
                    route.get("/memo/theme", memo_theme);
                });
            }),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        // Memoized values are written and read with `tenancy::cache::key` on both sides.
        acme.run(async {
            cache::put(&tenancy::cache::key("theme"), "acme's", HOUR).await?;
            cache::put(&tenancy::cache::key("motto"), "acme's", HOUR).await
        })
        .await?;
        tenancy::central(async {
            cache::put(&tenancy::cache::key("theme"), "central's", HOUR).await?;
            cache::put(&tenancy::cache::key("banner"), "central's", HOUR).await?;
            cache::put("headline", "central's", HOUR).await
        })
        .await?;

        // Before identification the request is central and memoizes central's values, and a miss
        // for the motto only acme has. Its handler, as acme, reads acme's under the same names,
        // a hit for the motto, and a miss where acme has none. A central block after it still sees
        // central's, not what acme memoized.
        let response = app
            .get("/memo/theme")
            .for_tenant(&acme)
            .header("x-memo", "1")
            .await;
        response.assert_ok();
        assert_eq!(
            response.text(),
            "theme=acme's banner=none motto=acme's | central theme=central's \
             banner=central's motto=none"
        );
        assert_eq!(
            response.header("x-memo-before"),
            Some("theme=central's banner=central's motto=none")
        );
        // After the response every key the middleware reads was memoized before identification,
        // so it gets central's values from the memo, none of what acme memoized.
        assert_eq!(
            response.header("x-memo-after"),
            Some("theme=central's banner=central's motto=none")
        );
        // A key it hadn't read reaches the store, which won't guess whose it is there; inside
        // `tenancy::central` it reads central's.
        assert_eq!(
            response.header("x-fresh-after"),
            Some("refused | central Some(\"central's\")")
        );

        Ok(())
    })
    .await
}

/// A global middleware ahead of identification that memoizes values for the request, as a
/// settings loader might.
#[middleware]
pub async fn memoize_around(request: Request, next: Next) -> Response {
    if request.header("x-memo").is_none() {
        return next.run(request).await;
    }
    let before = memoized().await.unwrap_or_else(|error| error.to_string());
    let response = next.run(request).await;
    let after = memoized().await.unwrap_or_else(|error| error.to_string());
    // A key read for the first time reaches the store rather than a memo.
    let fresh = match cache::get::<String>("headline").await {
        Ok(headline) => format!("{headline:?}"),
        Err(_) => "refused".to_owned(),
    };
    let central = tenancy::central(cache::get::<String>("headline"))
        .await
        .map_or_else(|_| "refused".to_owned(), |headline| format!("{headline:?}"));
    response
        .with_header("x-fresh-after", format!("{fresh} | central {central}"))
        .with_header("x-memo-before", before)
        .with_header("x-memo-after", after)
}

async fn memo_theme() -> laravel::Result<String> {
    let tenant = memoized().await?;
    let central = tenancy::central(memoized()).await?;

    Ok(format!("{tenant} | central {central}"))
}

async fn memoized() -> laravel::Result<String> {
    let memo = cache::memo()?;
    let theme = memo
        .get::<String>(&tenancy::cache::key("theme"))
        .await?
        .unwrap_or_else(|| "none".to_owned());
    let banner = memo
        .many::<String>([tenancy::cache::key("banner")])
        .await?
        .remove(0)
        .unwrap_or_else(|| "none".to_owned());
    let motto = memo
        .get::<String>(&tenancy::cache::key("motto"))
        .await?
        .unwrap_or_else(|| "none".to_owned());

    Ok(format!("theme={theme} banner={banner} motto={motto}"))
}

#[laravel::test]
async fn a_cancelled_callback_releases_only_its_own_lock() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let globex_lock = globex
            .run(async {
                let lock = cache::lock("import", 1.hours())?;
                assert!(lock.acquire().await?);
                Ok::<_, laravel::Error>(lock.owner().to_owned())
            })
            .await?;

        for blocking in [false, true] {
            // acme's callback is cancelled while it holds acme's lock.
            acme.run(async {
                let entered = AtomicBool::new(false);
                let callback = || async {
                    entered.store(true, Ordering::SeqCst);
                    std::future::pending::<laravel::Result<()>>().await
                };
                let lock = cache::lock("import", 1.hours())?;
                let mut held = if blocking {
                    lock.block(Duration::from_secs(1)).get(callback).boxed()
                } else {
                    lock.get(callback).map(|result| result.map(drop)).boxed()
                };
                // Polled by hand, with time between polls for a busy database server to answer.
                for _ in 0..500 {
                    if entered.load(Ordering::SeqCst) {
                        break;
                    }
                    assert!(futures_util::poll!(&mut held).is_pending());
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                assert!(entered.load(Ordering::SeqCst), "the callback never ran");
                Ok::<_, laravel::Error>(())
            })
            .await?;

            // Release on cancellation runs in the background, in acme's captured context.
            let mut released = false;
            for _ in 0..200 {
                let lock = acme.run(async { cache::lock("import", 1.hours()) }).await?;
                if acme.run(lock.acquire()).await? {
                    acme.run(lock.release()).await?;
                    released = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(released, "acme's cancelled lock was never released");
            assert!(
                globex
                    .run(async {
                        cache::restore_lock("import", &globex_lock)?
                            .is_owned()
                            .await
                    })
                    .await?,
                "acme's cancellation released globex's lock"
            );
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_restored_lock_cannot_refresh_or_release_another_tenants_lock() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let token = acme
            .run(async {
                let lock = cache::lock("import", 1.hours())?;
                assert!(lock.acquire().await?);
                Ok::<_, laravel::Error>(lock.owner().to_owned())
            })
            .await?;

        // globex is handed acme's token, as a job carrying it to the wrong tenant would be.
        let (refreshed, released, locked) = globex
            .run(async {
                let lock = cache::restore_lock("import", &token)?;
                Ok::<_, laravel::Error>((
                    lock.refresh_for(1.hours()).await?,
                    lock.release().await?,
                    lock.is_locked().await?,
                ))
            })
            .await?;
        assert!(!refreshed);
        assert!(!released);
        assert!(!locked, "globex saw acme's lock");
        // Forcing globex's lock open doesn't touch acme's.
        globex
            .run(async { cache::lock("import", 1.hours())?.force_release().await })
            .await?;
        assert!(
            acme.run(async { cache::restore_lock("import", &token)?.is_owned().await })
                .await?
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenant_cannot_flush_even_through_a_nested_central_block() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        globex.run(cache::put("report", "globex's", HOUR)).await?;
        tenancy::central(cache::put("report", "central's", HOUR)).await?;

        let flushed = acme.run(cache::flush()).await;
        assert!(flushed.is_err(), "a tenant flushed the store");
        let nested = acme.run(tenancy::central(cache::flush())).await;
        assert!(nested.is_err(), "a tenant flushed the store from central");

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

#[laravel::test]
async fn central_flush_clears_only_this_stores_values_and_keeps_locks() -> laravel::Result<()> {
    // A second store on the same driver, and so on the same backend for persistent stores.
    let app = common::create_from(configure().with_env("CACHE_STORE", store()).with_config(
        |config, _| {
            config
                .cache
                .add_store("neighbour", StoreConfig::custom(store()));
        },
    ));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let seed = |owner: &'static str| async move {
            cache::put("report", owner, HOUR).await?;
            let lock = cache::lock("import", 1.hours())?;
            assert!(lock.acquire().await?);
            Ok::<_, laravel::Error>(lock.owner().to_owned())
        };
        let acme_lock = acme.run(seed("acme")).await?;
        let globex_lock = globex.run(seed("globex")).await?;
        let central_lock = tenancy::central(seed("central")).await?;
        // Other stores keep their values: Laravel's own, which shares the backend's tables for
        // the database store, and another store on the same driver.
        let plain = if store() == "tenant-database" {
            "database"
        } else {
            "memory"
        };
        tenancy::central(async {
            cache::store(plain)?.put("report", "plain", HOUR).await?;
            cache::store("neighbour")?
                .put("report", "neighbour's", HOUR)
                .await
        })
        .await?;
        acme.run(async {
            cache::store("neighbour")?
                .put("report", "acme's neighbour", HOUR)
                .await
        })
        .await?;

        if store() == "tenant-redis" {
            // A Redis database can hold more than the store's entries, so it's never flushed.
            assert!(tenancy::central(cache::flush()).await.is_err());
            let report = || cache::get::<String>("report");
            assert_eq!(acme.run(report()).await?.as_deref(), Some("acme"));
            assert_eq!(
                tenancy::central(report()).await?.as_deref(),
                Some("central")
            );
            return Ok(());
        }
        tenancy::central(cache::flush()).await?;

        let report = || cache::get::<String>("report");
        assert_eq!(acme.run(report()).await?, None);
        assert_eq!(globex.run(report()).await?, None);
        assert_eq!(tenancy::central(report()).await?, None);
        assert_eq!(
            tenancy::central(async { cache::store(plain)?.get::<String>("report").await })
                .await?
                .as_deref(),
            Some("plain")
        );
        assert_eq!(
            tenancy::central(async { cache::store("neighbour")?.get::<String>("report").await })
                .await?
                .as_deref(),
            Some("neighbour's")
        );
        assert_eq!(
            acme.run(async { cache::store("neighbour")?.get::<String>("report").await })
                .await?
                .as_deref(),
            Some("acme's neighbour")
        );
        let owned =
            |token: String| async move { cache::restore_lock("import", &token)?.is_owned().await };
        assert!(acme.run(owned(acme_lock)).await?);
        assert!(globex.run(owned(globex_lock)).await?);
        assert!(tenancy::central(owned(central_lock)).await?);

        Ok(())
    })
    .await
}

/// Every key and lock name the store a test wraps was given, in order, kept by each test.
type Seen = Arc<Mutex<Vec<String>>>;

fn take(seen: &Seen) -> Vec<String> {
    std::mem::take(&mut *seen.lock().unwrap_or_else(|e| e.into_inner()))
}

/// A store of the application's own that records each name it's given.
#[derive(Default)]
struct Recording {
    store: MemoryStore,
    seen: Seen,
}

impl Recording {
    fn saw(&self, name: &str) {
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(name.to_owned());
    }
}

impl Store for Recording {
    async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
        self.saw(key);
        // Answer on the second poll, as a store across the network would, so a read can be
        // caught halfway.
        tokio::task::yield_now().await;
        self.store.get(key).await
    }

    async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> {
        self.saw(key);
        self.store.put(key, value, ttl).await
    }

    async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> {
        self.saw(key);
        self.store.add(key, value, ttl).await
    }

    async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
        self.saw(key);
        self.store.increment(key, by).await
    }

    async fn forget(&self, key: &str) -> laravel::Result<bool> {
        self.saw(key);
        self.store.forget(key).await
    }

    async fn flush(&self) -> laravel::Result<()> {
        self.saw("flush");
        self.store.flush().await
    }

    async fn increment_or_add(&self, key: &str, by: i64, ttl: Duration) -> laravel::Result<i64> {
        self.saw(key);
        self.store.increment_or_add(key, by, ttl).await
    }

    async fn compare_and_swap(
        &self,
        key: &str,
        current: Option<&str>,
        new: String,
        ttl: Duration,
    ) -> laravel::Result<bool> {
        self.saw(key);
        self.store.compare_and_swap(key, current, new, ttl).await
    }

    async fn touch(&self, key: &str, ttl: Duration) -> laravel::Result<bool> {
        self.saw(key);
        self.store.touch(key, ttl).await
    }

    async fn many(&self, keys: &[String]) -> laravel::Result<Vec<Option<String>>> {
        for key in keys {
            self.saw(key);
        }
        self.store.many(keys).await
    }

    async fn put_many(&self, values: Vec<(String, String)>, ttl: Duration) -> laravel::Result<()> {
        for (key, _) in &values {
            self.saw(key);
        }
        self.store.put_many(values, ttl).await
    }

    async fn prune(&self) -> laravel::Result<bool> {
        self.saw("prune");
        self.store.prune().await
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        self.saw(name);
        self.store.acquire_lock(name, owner, ttl).await
    }

    async fn release_lock(&self, name: &str, owner: &str) -> laravel::Result<bool> {
        self.saw(name);
        self.store.release_lock(name, owner).await
    }

    async fn force_release_lock(&self, name: &str) -> laravel::Result<()> {
        self.saw(name);
        self.store.force_release_lock(name).await
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        self.saw(name);
        self.store.refresh_lock(name, owner, ttl).await
    }

    async fn lock_owner(&self, name: &str) -> laravel::Result<Option<String>> {
        self.saw(name);
        self.store.lock_owner(name).await
    }
}

/// An application with a store of its own, `reports`, wrapped in `TenantStore`, that records
/// each name it's given in `seen`.
fn reports_app(seen: &Seen) -> Application {
    let seen = Arc::clone(seen);
    common::create_from(
        configure()
            .with_config(|config, _| {
                config
                    .cache
                    .add_store("reports", StoreConfig::custom("tenant-reports"));
            })
            .with_services(move |app| {
                let seen = Arc::clone(&seen);
                app.cache()
                    .extend("tenant-reports", move |_app, _definition| {
                        let seen = Arc::clone(&seen);
                        async move {
                            Ok(tenancy::cache::TenantStore::new(Recording {
                                store: MemoryStore::default(),
                                seen,
                            }))
                        }
                    });
            }),
    )
}

#[laravel::test]
async fn a_custom_store_receives_scoped_keys_for_every_operation() -> laravel::Result<()> {
    let seen = Seen::default();
    let app = reports_app(&seen);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let id = acme.id.to_string();
        let prefix = laravel::config().cache.prefix.clone();
        take(&seen);
        // The names the store was given since the last check: each of `keys`, as acme's, in the
        // value or lock namespace, with Laravel's prefix kept.
        let expect = |kind: &str, keys: &[&str]| {
            let wanted = keys
                .iter()
                .map(|key| format!("tenant:acme:{id}:{kind}:{prefix}{key}"))
                .collect::<Vec<_>>();
            assert_eq!(take(&seen), wanted);
        };

        acme.run(async {
            let reports = cache::store("reports")?;
            reports.put("report", "acme's", HOUR).await?;
            expect("value", &["report"]);
            assert_eq!(
                reports.get::<String>("report").await?.as_deref(),
                Some("acme's")
            );
            expect("value", &["report"]);
            assert!(!reports.add("report", "again", HOUR).await?);
            expect("value", &["report"]);
            assert_eq!(reports.increment_or_add("visits", 1, HOUR).await?, 1);
            expect("value", &["visits"]);
            assert_eq!(reports.increment("visits", 1).await?, Some(2));
            expect("value", &["visits"]);
            assert!(reports.touch("report", HOUR).await?);
            expect("value", &["report"]);
            assert_eq!(
                reports.many::<String>(["report", "missing"]).await?,
                [Some("acme's".to_owned()), None]
            );
            expect("value", &["report", "missing"]);
            reports.put_many([("theme", "dark")], HOUR).await?;
            expect("value", &["theme"]);
            assert!(reports.forget("theme").await?);
            expect("value", &["theme"]);

            let lock = reports.lock("import", 1.hours());
            assert!(lock.acquire().await?);
            expect("lock", &["import"]);
            assert!(lock.refresh().await?);
            expect("lock", &["import"]);
            assert!(lock.is_owned().await?);
            expect("lock", &["import"]);
            assert!(lock.release().await?);
            expect("lock", &["import"]);
            lock.force_release().await?;
            expect("lock", &["import"]);

            Ok::<_, laravel::Error>(())
        })
        .await?;

        // Compare-and-swap and pruning, on the store itself.
        let direct = tenancy::cache::TenantStore::new(Recording {
            store: MemoryStore::default(),
            seen: Arc::clone(&seen),
        });
        acme.run(async {
            direct.put("plan", "free".to_owned(), HOUR).await?;
            assert!(
                direct
                    .compare_and_swap("plan", Some("free"), "paid".to_owned(), HOUR)
                    .await?
            );
            assert!(direct.prune().await.is_err(), "a tenant pruned the store");
            Ok::<_, laravel::Error>(())
        })
        .await?;
        assert_eq!(
            take(&seen),
            [
                format!("tenant:acme:{id}:value:plan"),
                format!("tenant:acme:{id}:value:plan")
            ]
        );
        assert!(!tenancy::central(direct.prune()).await?);
        assert!(
            take(&seen).is_empty(),
            "a wrapped store's backend was pruned"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_custom_store_cannot_flush_its_backend() -> laravel::Result<()> {
    let seen = Seen::default();
    let app = reports_app(&seen);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let flushed = tenancy::central(async { cache::store("reports")?.flush().await }).await;
        assert!(flushed.is_err(), "a wrapped store flushed its backend");
        assert!(!take(&seen).iter().any(|name| name == "flush"));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_prefix_in_a_logical_key_stays_part_of_the_key() -> laravel::Result<()> {
    let app = common::create_from(configure().with_envs([
        ("CACHE_STORE", store()),
        ("CACHE_PREFIX", unique_prefix("app:%3A_")),
    ]));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let id = globex.id.to_string();

        // acme writes a key spelled like globex's name in the store, and like central's.
        let lookalikes = [
            format!("tenant:globex:{id}:value:report"),
            "central:value:report".to_owned(),
        ];
        for key in &lookalikes {
            acme.run(cache::put(key, "acme's", HOUR)).await?;
        }
        globex.run(cache::put("report", "globex's", HOUR)).await?;
        tenancy::central(cache::put("report", "central's", HOUR)).await?;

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
        for key in &lookalikes {
            assert_eq!(
                acme.run(cache::get::<String>(key)).await?.as_deref(),
                Some("acme's")
            );
            assert_eq!(globex.run(cache::get::<String>(key)).await?, None);
        }

        // A key that starts with the cache prefix is a different key from the one without it.
        let prefixed = format!("{}report", laravel::config().cache.prefix);
        acme.run(async {
            cache::put("report", "plain", HOUR).await?;
            cache::put(&prefixed, "prefixed", HOUR).await
        })
        .await?;
        assert_eq!(
            acme.run(cache::get::<String>("report")).await?.as_deref(),
            Some("plain")
        );
        assert_eq!(
            acme.run(cache::get::<String>(&prefixed)).await?.as_deref(),
            Some("prefixed")
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_cache_operation_moved_to_another_tenant_returns_an_error() -> laravel::Result<()> {
    let app = reports_app(&Seen::default());
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        globex
            .run(async {
                cache::store("reports")?
                    .put("report", "globex's", HOUR)
                    .await
            })
            .await?;

        // A store future started as acme, and finished by globex's work, never reads globex's
        // entry as acme's.
        let mut read = acme
            .run(async {
                let reports = cache::store("reports")?;
                let mut read = async move { reports.get::<String>("report").await }.boxed();
                assert!(futures_util::poll!(&mut read).is_pending());
                Ok::<_, laravel::Error>(read)
            })
            .await?;
        let finished = globex.run(async { (&mut read).await }).await;
        assert!(
            finished.is_err(),
            "acme's read finished as globex: {finished:?}"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_central_project_count_is_untouched_by_tenant_cache_work() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        create!(common::Project { name: "Central" }).await?;
        acme.run(async {
            cache::remember("count", HOUR, async || Ok(common::names().await?.len())).await
        })
        .await?;
        assert_eq!(
            acme.run(cache::get::<usize>("count")).await?,
            Some(0),
            "acme counted central's projects"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_application_store_under_a_tenant_store_name_refuses_to_boot() -> laravel::Result<()> {
    let app = common::create_from(configure().with_config(|config, _| {
        config.cache.add_store("tenant-memory", StoreConfig::Memory);
    }));

    let error = app
        .boot()
        .await
        .expect_err("the application refuses to boot");
    let error = format!("{error:#}");
    assert!(error.contains("`tenant-memory`"), "{error}");
    assert!(error.contains("rename your store"), "{error}");

    // The Redis store's name is taken even in a build without the feature, where a store of
    // that name every tenant shares would otherwise pass for a tenant store.
    let error = boot_error(configure().with_env("CACHE_STORE", "memory").with_config(
        |config, _| {
            config.cache.add_store("tenant-redis", StoreConfig::Memory);
        },
    ))
    .await;
    assert!(error.contains("rename your store"), "{error}");

    Ok(())
}

#[laravel::test]
async fn a_cache_call_on_another_connection_is_refused() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        acme.run(cache::put("report", "acme's", HOUR)).await?;
        globex.run(cache::put("report", "globex's", HOUR)).await?;
        tenancy::central(cache::put("report", "central's", HOUR)).await?;

        // Work sent to another connection, with `db::using_connection`, can't be told to be
        // anyone's: its cache calls are refused, whichever way it was sent.
        let elsewhere = |connection: String| async move {
            let read = db::using_connection(connection.clone(), async {
                cache::get::<String>("report").await
            })
            .await;
            let write = db::using_connection(connection, async {
                cache::put("report", "elsewhere", HOUR).await
            })
            .await;
            (read.is_err(), write.is_err())
        };
        assert_eq!(
            acme.run(elsewhere("central".to_owned())).await,
            (true, true)
        );
        assert_eq!(
            acme.run(elsewhere(common::connection("globex"))).await,
            (true, true)
        );
        assert_eq!(
            tenancy::central(elsewhere(common::connection("globex"))).await,
            (true, true)
        );

        let report = || cache::get::<String>("report");
        assert_eq!(acme.run(report()).await?.as_deref(), Some("acme's"));
        assert_eq!(globex.run(report()).await?.as_deref(), Some("globex's"));
        assert_eq!(
            tenancy::central(report()).await?.as_deref(),
            Some("central's")
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_lock_and_a_value_with_the_same_name_are_independent() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async {
            cache::put("import", "a value", HOUR).await?;
            let lock = cache::lock("import", 1.hours())?;
            assert!(lock.acquire().await?);
            // Forgetting the value leaves the lock, and releasing the lock leaves a new value.
            assert!(cache::forget("import").await?);
            assert!(lock.is_owned().await?);
            cache::put("import", "another value", HOUR).await?;
            lock.force_release().await?;
            assert_eq!(
                cache::get::<String>("import").await?.as_deref(),
                Some("another value")
            );
            assert!(
                cache::add("import", "added", HOUR)
                    .await
                    .map(|added| !added)?
            );
            Ok::<_, laravel::Error>(())
        })
        .await?;

        Ok(())
    })
    .await
}

#[laravel::test]
async fn batch_reads_keep_duplicates_misses_and_order() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        globex
            .run(cache::put_many(
                [("b", "globex's"), ("c", "globex's")],
                HOUR,
            ))
            .await?;
        let read = acme
            .run(async {
                cache::put_many([("a", "first"), ("b", "second"), ("a", "last")], HOUR).await?;
                cache::many::<String>(["b", "c", "a", "b", "c"]).await
            })
            .await?;
        let found = |value: &str| Some(value.to_owned());
        assert_eq!(
            read,
            [found("second"), None, found("last"), found("second"), None]
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn large_batch_reads_keep_each_owners_values_in_order() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        // Each owner misses a different key. Repeat one key across both batch boundaries.
        let mut keys = (0..129).map(|i| format!("key-{i}")).collect::<Vec<_>>();
        keys[64] = keys[0].clone();
        keys[128] = keys[0].clone();
        let write = |owner: &'static str, missing: &'static str| {
            let values = keys
                .iter()
                .filter(move |k| *k != missing)
                .map(move |key| (key, format!("{owner}-{key}")));
            cache::put_many(values, HOUR)
        };
        futures_util::try_join!(
            acme.run(write("acme", "key-63")),
            globex.run(write("globex", "key-65")),
            tenancy::central(write("central", "key-127")),
        )?;

        for count in [0, 1, 63, 64, 65, 128, 129] {
            let batch = &keys[..count];
            let (a, b, c) = futures_util::try_join!(
                acme.run(cache::many::<String>(batch)),
                globex.run(cache::many::<String>(batch)),
                tenancy::central(cache::many::<String>(batch)),
            )?;
            let expected = |owner: &str, missing: &str| {
                batch
                    .iter()
                    .map(|key| (key != missing).then(|| format!("{owner}-{key}")))
                    .collect::<Vec<_>>()
            };
            assert_eq!(a, expected("acme", "key-63"));
            assert_eq!(b, expected("globex", "key-65"));
            assert_eq!(c, expected("central", "key-127"));
        }
        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_expired_owner_cannot_release_a_reacquired_lock() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let first = acme
            .run(async {
                let lock = cache::lock("import", 2.seconds())?;
                assert!(lock.acquire().await?);
                Ok::<_, laravel::Error>(lock.owner().to_owned())
            })
            .await?;
        expire(&app, Duration::from_secs(3)).await;

        let (second, released, refreshed) = acme
            .run(async {
                let lock = cache::lock("import", 1.hours())?;
                assert!(lock.acquire().await?, "an expired lock blocked a new owner");
                let stale = cache::restore_lock("import", &first)?;
                Ok::<_, laravel::Error>((
                    lock.owner().to_owned(),
                    stale.release().await?,
                    stale.refresh_for(1.hours()).await?,
                ))
            })
            .await?;
        assert!(!released, "the expired owner released the new owner's lock");
        assert!(
            !refreshed,
            "the expired owner refreshed the new owner's lock"
        );
        assert!(
            acme.run(async { cache::restore_lock("import", &second)?.is_owned().await })
                .await?
        );

        Ok(())
    })
    .await
}

/// Lets `ttl` pass for the stores: the application's clock for the memory and database stores,
/// and real time for Redis, which keeps its own.
async fn expire(app: &Application, ttl: Duration) {
    if store() == "tenant-redis" {
        tokio::time::sleep(ttl).await;
    } else {
        app.travel(ttl);
    }
}

#[laravel::test]
async fn concurrent_counters_lose_no_updates() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let count = |tenant: &Tenant| {
            let tenant = tenant.clone();
            async move {
                futures_util::future::try_join_all(
                    (0..20).map(|_| tenant.run(cache::increment_or_add("visits", 1, HOUR))),
                )
                .await?;
                tenant.run(cache::get::<i64>("visits")).await
            }
        };
        let (acme_visits, globex_visits) = futures_util::try_join!(count(&acme), count(&globex))?;
        assert_eq!(acme_visits, Some(20));
        assert_eq!(globex_visits, Some(20));
        assert_eq!(tenancy::central(cache::get::<i64>("visits")).await?, None);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_counter_reports_overflow_and_wrong_types() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async {
            cache::put("visits", i64::MAX, HOUR).await?;
            assert!(cache::increment("visits", 1).await.is_err());
            assert_eq!(cache::get::<i64>("visits").await?, Some(i64::MAX));
            cache::put("name", "acme", HOUR).await?;
            assert!(cache::increment("name", 1).await.is_err());
            assert_eq!(cache::increment("missing", 1).await?, None);
            Ok::<_, laravel::Error>(())
        })
        .await?;

        Ok(())
    })
    .await
}

#[laravel::test]
async fn remember_and_flexible_refresh_only_their_own_tenants_value() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let remembered = |owner: &'static str| async move {
            let remembered: String =
                cache::remember("report", HOUR, async || Ok(owner.to_owned())).await?;
            let flexible: String =
                cache::flexible("summary", 1.hours(), 2.hours(), move || async move {
                    Ok(owner.to_owned())
                })
                .await?;
            Ok::<_, laravel::Error>((remembered, flexible))
        };
        assert_eq!(
            acme.run(remembered("acme")).await?,
            ("acme".into(), "acme".into())
        );
        assert_eq!(
            globex.run(remembered("globex")).await?,
            ("globex".into(), "globex".into())
        );
        // A second call finds each tenant's own value, never the other's.
        assert_eq!(
            acme.run(remembered("again")).await?,
            ("acme".into(), "acme".into())
        );
        assert_eq!(
            tenancy::central(remembered("central")).await?,
            ("central".into(), "central".into())
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_stale_flexible_value_is_refreshed_in_the_background_as_its_own_tenant()
-> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let flexible = |owner: &'static str| async move {
            cache::flexible("summary", 1.hours(), 2.hours(), move || async move {
                Ok(owner.to_owned())
            })
            .await
        };
        acme.run(flexible("acme")).await?;
        globex.run(flexible("globex")).await?;
        tenancy::central(flexible("central")).await?;

        // Past fresh but still within stale: acme gets its stale value, and Laravel refreshes it
        // in a background task carrying acme's context.
        app.travel(Duration::from_secs(90 * 60));
        let stale: String = acme.run(flexible("acme, refreshed")).await?;
        assert_eq!(stale, "acme");
        let mut refreshed = false;
        for _ in 0..200 {
            let current: Option<String> = acme.run(cache::get("summary")).await?;
            if current.as_deref() == Some("acme, refreshed") {
                refreshed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(refreshed, "acme's stale value was never refreshed");

        // The refresh wrote only acme's value.
        let globex_value: Option<String> = globex.run(cache::get("summary")).await?;
        assert_eq!(globex_value.as_deref(), Some("globex"));
        let central_value: Option<String> = tenancy::central(cache::get("summary")).await?;
        assert_eq!(central_value.as_deref(), Some("central"));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_failover_during_an_outage_keeps_tenants_apart() -> laravel::Result<()> {
    let app = common::create_from(configure().with_env("CACHE_STORE", store()).with_config(
        |config, _| {
            config.cache.add_store(
                "resilient",
                StoreConfig::failover(["tenant-database", "tenant-memory"]),
            );
        },
    ));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        // `tenant-database` goes down: its values table is gone, so every call to it fails and
        // the failover store moves on to `tenant-memory`.
        let central = laravel::config().database.default.clone();
        tenancy::central(async {
            db::manager()
                .connection(&central)?
                .schema()
                .rename("cache", "cache_offline")
                .await
        })
        .await?;

        let down = acme
            .run(async {
                cache::store("tenant-database")?
                    .get::<String>("report")
                    .await
            })
            .await;
        assert!(down.is_err(), "`tenant-database` is still answering");

        let resilient = || cache::store("resilient");
        acme.run(async { resilient()?.put("report", "acme's", HOUR).await })
            .await?;
        let acme_value: Option<String> =
            acme.run(async { resilient()?.get("report").await }).await?;
        assert_eq!(acme_value.as_deref(), Some("acme's"));
        let globex_value: Option<String> = globex
            .run(async { resilient()?.get("report").await })
            .await?;
        assert_eq!(globex_value, None, "globex read acme's value in the outage");
        let central_value: Option<String> =
            tenancy::central(async { resilient()?.get("report").await }).await?;
        assert_eq!(
            central_value, None,
            "central read acme's value in the outage"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn keys_that_differ_in_case_spaces_or_accents_stay_apart() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let keys = [
            "report", "Report", "REPORT", "report ", "repórt", "report%", "report_",
        ];
        acme.run(async {
            for key in keys {
                cache::put(key, key, HOUR).await?;
                let lock = cache::lock(key, 1.hours())?;
                assert!(lock.acquire().await?, "the lock `{key}` was already taken");
            }
            for key in keys {
                assert_eq!(cache::get::<String>(key).await?.as_deref(), Some(key));
            }
            Ok::<_, laravel::Error>(())
        })
        .await?;

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_shared_database_cache_uses_central_tables() -> laravel::Result<()> {
    if store() != "tenant-database" {
        return Ok(());
    }
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async {
            cache::put("report", "acme's", HOUR).await?;
            cache::lock("import", 1.hours())?.acquire().await
        })
        .await?;

        // The entries are in the central database's tables, under acme's names, and not in
        // acme's own database.
        let central = tenancy::central(async {
            let values: Vec<String> = db::table("cache").pluck("key").await?;
            let locks: Vec<String> = db::table("cache_locks").pluck("key").await?;
            Ok::<_, laravel::Error>((values, locks))
        })
        .await?;
        let acme_names = format!("tenant:acme:{}:", acme.id);
        assert!(
            central.0.iter().any(|key| key.contains(&acme_names)),
            "{central:?}"
        );
        assert!(
            central.1.iter().any(|key| key.contains(&acme_names)),
            "{central:?}"
        );
        if std::env::var("TENANCY_TEST_ISOLATION").as_deref() != Ok("rows") {
            let own: Vec<String> = acme
                .run(async { db::table("cache").pluck("key").await })
                .await?;
            assert!(own.is_empty(), "{own:?}");
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_oversized_database_batch_writes_nothing() -> laravel::Result<()> {
    if store() != "tenant-database" {
        return Ok(());
    }
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let long = "k".repeat(300);
        let (written, read) = acme
            .run(async {
                let written = cache::put_many([("short", "a"), (long.as_str(), "b")], HOUR).await;
                Ok::<_, laravel::Error>((written, cache::get::<String>("short").await?))
            })
            .await?;
        assert!(written.is_err(), "an oversized key was written");
        assert_eq!(read, None, "part of a refused batch was written");
        assert!(
            acme.run(cache::lock(&long, 1.hours())?.acquire())
                .await
                .is_err()
        );

        Ok(())
    })
    .await
}

/// The error the application gives when it boots, which it must.
async fn boot_error(builder: laravel::foundation::ApplicationBuilder) -> String {
    let app = common::create_from(builder);
    let error = app
        .boot()
        .await
        .expect_err("the application refuses to boot");

    format!("{error:#}")
}

#[laravel::test]
async fn mixed_failover_cannot_bypass_a_refused_operation() -> laravel::Result<()> {
    // A tenant store's refusal, such as a tenant's flush, would move on to a store every tenant
    // shares, so a failover store can't mix them, even nested inside another.
    let error = boot_error(configure().with_config(|config, _| {
        config
            .cache
            .add_store("inner", StoreConfig::failover(["tenant-memory", "memory"]));
        config
            .cache
            .add_store("outer", StoreConfig::failover(["tenant-database", "inner"]));
    }))
    .await;
    assert!(error.contains("mixes tenant stores"), "{error}");

    // Only tenant stores is fine.
    let app = common::create_from(configure().with_config(|config, _| {
        config.cache.add_store(
            "scoped",
            StoreConfig::failover(["tenant-database", "tenant-memory"]),
        );
    }));
    app.boot().await?;

    Ok(())
}

#[laravel::test]
async fn a_persistent_tenant_store_needs_a_cache_prefix() -> laravel::Result<()> {
    let error = boot_error(
        configure()
            .with_env("CACHE_STORE", "tenant-database")
            .with_config(|config, _| config.cache.prefix = String::new()),
    )
    .await;
    assert!(error.contains("CACHE_PREFIX"), "{error}");

    // A store the application uses by name alone, through a failover store, is checked too.
    let error = boot_error(configure().with_env("CACHE_STORE", "memory").with_config(
        |config, _| {
            config.cache.prefix = String::new();
            config.cache.add_store(
                "reports",
                StoreConfig::failover(["tenant-database", "tenant-memory"]),
            );
        },
    ))
    .await;
    assert!(error.contains("CACHE_PREFIX"), "{error}");

    // The package's own stores need nothing when the application doesn't use them.
    let app = common::create_from(
        configure()
            .with_env("CACHE_STORE", "memory")
            .with_config(|config, _| config.cache.prefix = String::new()),
    );
    app.boot().await?;

    Ok(())
}

#[laravel::test]
async fn sqs_overflow_in_a_tenant_store_refuses_to_boot() -> laravel::Result<()> {
    use laravel::config::cache::DatabaseStore;
    use laravel::config::queue::{CloudQueue, SqsOverflow, SqsQueue};

    // A worker reads an overflowed payload before it knows the job's tenant, so a tenant store
    // would hand it nothing and the job would be lost. The default store counts when the
    // overflow names none.
    let error = boot_error(
        configure()
            .with_env("CACHE_STORE", "tenant-database")
            .with_config(|config, _| {
                config
                    .queue
                    .add_connection("sqs", SqsQueue::new().overflow(SqsOverflow::new()));
            }),
    )
    .await;
    assert!(
        error.contains("`sqs`") && error.contains("`tenant-database`"),
        "{error}"
    );

    // A tenant store named outright, and one reached through a failover store, are refused too.
    let error = boot_error(configure().with_env("CACHE_STORE", "memory").with_config(
        |config, _| {
            config.cache.add_store(
                "payloads",
                StoreConfig::failover(["tenant-memory", "tenant-database"]),
            );
            config.queue.add_connection(
                "sqs",
                SqsQueue::new().overflow(SqsOverflow::new().store("payloads").always()),
            );
        },
    ))
    .await;
    assert!(error.contains("`payloads`"), "{error}");

    // Laravel Cloud's managed queues overflow the same way, whether the overflow comes from
    // your configuration or from Laravel Cloud's, where the error says to change it.
    let error = boot_error(
        configure()
            .with_env("CACHE_STORE", "tenant-memory")
            .with_config(|config, _| {
                config.queue.add_connection(
                    "cloud",
                    CloudQueue {
                        connection: SqsQueue::new().overflow(SqsOverflow::new()),
                        agent: None,
                        events: String::new(),
                    },
                );
            }),
    )
    .await;
    assert!(error.contains("`cloud`"), "{error}");
    let error = boot_error(configure().with_envs([
        ("CACHE_STORE", "tenant-memory"),
        (
            "LARAVEL_CLOUD_MANAGED_QUEUES_CONFIG",
            r#"{"connection":{"overflow":{"enabled":true}}}"#,
        ),
        // Laravel reads this only when Laravel Cloud's configuration sets up no overflow.
        ("CLOUD_QUEUE_OVERFLOW_STORE", "memory"),
    ]))
    .await;
    assert!(
        error.contains("`cloud`") && error.contains("in Laravel Cloud"),
        "{error}"
    );

    // Laravel's database store on the work's own connection keeps a tenant's payloads in the
    // tenant's database, where the worker doesn't look.
    let error = boot_error(configure().with_env("CACHE_STORE", "memory").with_config(
        |config, _| {
            config.cache.add_store("payloads", DatabaseStore::new());
            config.queue.add_connection(
                "sqs",
                SqsQueue::new().overflow(SqsOverflow::new().store("payloads")),
            );
        },
    ))
    .await;
    assert!(error.contains("the work's own connection"), "{error}");

    // A database store on a copy of the central connection without replicas, as the cache
    // guide sets one up, keeps payloads for every worker, even with a tenant default.
    let app = common::create_from(
        configure()
            .with_env("CACHE_STORE", "tenant-database")
            .with_config(|config, _| {
                let central = config.database.default.clone();
                let mut writer = config.database.connections[&central].clone();
                writer.read = None;
                config.database.add_connection("central_writer", writer);
                config.cache.add_store(
                    "payloads",
                    DatabaseStore::new()
                        .connection("central_writer")
                        .table("queue_payloads")
                        .lock_table("queue_payload_locks"),
                );
                config.queue.add_connection(
                    "sqs",
                    SqsQueue::new().overflow(SqsOverflow::new().store("payloads")),
                );
            }),
    );
    app.boot().await?;

    Ok(())
}

#[laravel::test]
async fn redis_requires_its_feature_and_known_connections() -> laravel::Result<()> {
    if cfg!(feature = "redis") {
        let error = boot_error(
            configure()
                .with_env("CACHE_STORE", "tenant-redis")
                .with_config(|config, _| {
                    config.cache.add_store(
                        "redis",
                        laravel::config::cache::RedisStore::new().connection("missing"),
                    );
                }),
        )
        .await;
        assert!(error.contains("`missing`"), "{error}");
    } else {
        let error = boot_error(configure().with_env("CACHE_STORE", "tenant-redis")).await;
        assert!(error.contains("`redis` feature"), "{error}");

        // A store of the application's own on the driver gets the same explanation, rather than
        // an unknown driver.
        let error = boot_error(configure().with_config(|config, _| {
            config
                .cache
                .add_store("reports", StoreConfig::custom("tenant-redis"));
        }))
        .await;
        assert!(error.contains("`redis` feature"), "{error}");
    }

    Ok(())
}

#[cfg(feature = "redis")]
#[laravel::test]
async fn an_error_in_a_later_redis_batch_fails_the_whole_read() -> laravel::Result<()> {
    if store() != "tenant-redis" {
        return Ok(());
    }
    let app = scoped_app();
    app.scope(async || {
        let config = laravel::config();
        let Some(StoreConfig::Redis(store)) = config.cache.stores.get("redis") else {
            panic!("the test application has a `redis` cache store");
        };
        let mut redis = laravel::redis::connection(&store.connection)?;
        let bad = format!("{}:tenant-redis:central:value:bad", config.cache.prefix);
        // GET on a list must stay an error, even when the first batch succeeded.
        laravel::redis::client::cmd("LPUSH")
            .arg(&bad)
            .arg("item")
            .query_async::<i64>(&mut redis)
            .await?;
        let result = tenancy::central(async {
            cache::put("good", true, HOUR).await?;
            let mut keys = ["good"; 66];
            keys[64] = "bad";
            cache::many::<bool>(keys).await
        })
        .await;
        laravel::redis::client::cmd("DEL")
            .arg(&bad)
            .query_async::<i64>(&mut redis)
            .await?;
        assert!(result.is_err());
        assert_eq!(
            tenancy::central(cache::get::<bool>("good")).await?,
            Some(true)
        );
        Ok(())
    })
    .await
}

#[cfg(feature = "redis")]
#[laravel::test]
async fn redis_keeps_a_long_lifetime_and_gives_a_permanent_one_no_expiry() -> laravel::Result<()> {
    if store() != "tenant-redis" {
        return Ok(());
    }
    let app = scoped_app();
    app.scope(async || {
        let prefix = laravel::config().cache.prefix.clone();
        let name = |key: &str| format!("{prefix}:tenant-redis:central:value:{key}");
        let century = Duration::from_secs(200 * 365 * 24 * 60 * 60);
        tenancy::central(async {
            cache::put("century", "kept", century).await?;
            cache::put("forever", "kept", Duration::MAX).await?;
            cache::put("touched", "kept", HOUR).await?;
            assert!(cache::touch("touched", Duration::MAX).await?);
            assert!(!cache::touch("missing", Duration::MAX).await?);
            Ok::<_, laravel::Error>(())
        })
        .await?;

        let config = laravel::config();
        let Some(StoreConfig::Redis(store)) = config.cache.stores.get("redis") else {
            panic!("the test application has a `redis` cache store");
        };
        let mut redis = laravel::redis::connection(&store.connection)?;
        let mut ttls = Vec::new();
        for key in ["century", "forever", "touched", "missing"] {
            ttls.push(
                laravel::redis::client::cmd("PTTL")
                    .arg(name(key))
                    .query_async::<i64>(&mut redis)
                    .await?,
            );
        }
        assert!(ttls[0] > 199 * 365 * 24 * 60 * 60 * 1000, "{ttls:?}");
        assert_eq!(ttls[1..], [-1, -1, -2]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_refresh_or_touch_within_the_same_second_still_succeeds() -> laravel::Result<()> {
    if store() != "tenant-database" {
        return Ok(());
    }
    // With whole seconds, giving a lock or value the same lifetime again within a second writes
    // the expiration it already has, which MySQL counts as no row changed.
    let app = common::create_from(
        configure()
            .with_env("CACHE_STORE", store())
            .with_env("DB_TIME_PRECISION", "0"),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async {
            cache::put("report", "acme's", HOUR).await?;
            assert!(cache::touch("report", HOUR).await?);
            let lock = cache::lock("import", 1.hours())?;
            assert!(lock.acquire().await?);
            assert!(lock.refresh_for(1.hours()).await?);
            Ok::<_, laravel::Error>(())
        })
        .await?;

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_lock_whose_write_waited_past_its_lifetime_is_not_acquired() -> laravel::Result<()> {
    if store() != "tenant-database" {
        return Ok(());
    }
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let central = laravel::config().database.default.clone();
        if db::manager().connection(&central)?.driver() == db::Driver::Sqlite {
            // SQLite has one writer, so there's no row to hold up a single lock's write.
            return Ok(());
        }
        let acme = tenant("acme").await?;

        // The lock's stored name, from taking it once.
        acme.run(async { cache::lock("import", 1.hours())?.acquire().await })
            .await?;
        let name: String = tenancy::central(async {
            db::table("cache_locks")
                .value("key")
                .await?
                .ok_or_else(|| laravel::Error::msg("the lock's row"))
        })
        .await?;
        tenancy::central(db::table("cache_locks").delete()).await?;

        // Other work's uncommitted row with the same name holds up acme's write for longer than
        // its one-second lock lasts, then rolls back.
        let started = tokio::sync::Notify::new();
        let hold = tenancy::central(async {
            let _ = db::manager()
                .connection(&central)?
                .transaction(async |_| {
                    db::table("cache_locks")
                        .insert(db::values! {
                            key: name.as_str(),
                            owner: "other",
                            expiration: laravel::now().timestamp(),
                        })
                        .await?;
                    started.notify_one();
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    Err::<(), _>(laravel::Error::msg("roll back"))
                })
                .await;
            Ok::<_, laravel::Error>(())
        });
        let acquire = acme.run(async {
            started.notified().await;
            cache::lock("import", 1.seconds())?.acquire().await
        });
        let ((), acquired) = futures_util::try_join!(hold, acquire)?;
        assert!(
            !acquired,
            "a lock that had already run out was reported as acquired"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_refresh_that_waited_past_its_lease_does_not_revive_it() -> laravel::Result<()> {
    if store() != "tenant-database" {
        return Ok(());
    }
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let central = laravel::config().database.default.clone();
        if db::manager().connection(&central)?.driver() == db::Driver::Sqlite {
            // SQLite has one writer, so there's no row to hold up a single lock's write.
            return Ok(());
        }
        let acme = tenant("acme").await?;
        let lock = acme
            .run(async {
                let lock = cache::lock("import", 1.seconds())?;
                assert!(lock.acquire().await?);
                Ok::<_, laravel::Error>(lock)
            })
            .await?;

        // Other work holds the lock's row for longer than its one-second lease has left, so
        // acme's refresh, asking for a much longer lease, only reaches the row once it expired.
        let started = tokio::sync::Notify::new();
        let hold = tenancy::central(async {
            let _ = db::manager()
                .connection(&central)?
                .transaction(async |_| {
                    db::table("cache_locks")
                        .lock_for_update()
                        .pluck::<String>("key")
                        .await?;
                    started.notify_one();
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    Err::<(), _>(laravel::Error::msg("roll back"))
                })
                .await;
            Ok::<_, laravel::Error>(())
        });
        let refresh = acme.run(async {
            started.notified().await;
            lock.refresh_for(1.hours()).await
        });
        let ((), refreshed) = futures_util::try_join!(hold, refresh)?;
        assert!(!refreshed, "a lease that had already run out was refreshed");
        assert!(
            acme.run(cache::lock("import", 1.hours())?.acquire())
                .await?,
            "the expired lease was kept"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_refresh_holds_its_row_lock_until_it_writes_and_outlives_a_rollback()
-> laravel::Result<()> {
    if store() != "tenant-database" {
        return Ok(());
    }
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let central = laravel::config().database.default.clone();
        if db::manager().connection(&central)?.driver() == db::Driver::Sqlite {
            // SQLite keeps locks in the work's own transaction, since it has one writer.
            return Ok(());
        }
        let acme = tenant("acme").await?;
        let lock = acme
            .run(async {
                let lock = cache::lock("import", 1.minutes())?;
                assert!(lock.acquire().await?);
                Ok::<_, laravel::Error>(lock)
            })
            .await?;

        // Which lock-table queries joined a transaction without going through its handle.
        let seen = Arc::new(Mutex::new(Vec::<(String, bool)>::new()));
        let log = Arc::clone(&seen);
        db::listen(move |query| {
            if query.sql.contains("cache_locks") {
                log.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((query.sql.clone(), query.joined_transaction));
            }
        });

        // Refreshed inside a central transaction that then rolls back. The refresh's read and
        // write share its own transaction, so the row stays locked from one to the other, and
        // the rollback around it can't undo it.
        let refreshed = Arc::new(AtomicBool::new(false));
        let _ = tenancy::central(async {
            db::manager()
                .connection(&central)?
                .transaction(async |_| {
                    db::table("projects").count().await?;
                    let done = acme.run(lock.refresh_for(1.hours())).await?;
                    refreshed.store(done, Ordering::SeqCst);
                    Err::<(), _>(laravel::Error::msg("roll back"))
                })
                .await
        })
        .await;
        assert!(refreshed.load(Ordering::SeqCst));
        let queries = std::mem::take(
            &mut *seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let read = queries
            .iter()
            .find(|(sql, _)| sql.to_lowercase().contains("for update"))
            .expect("the refresh's locked read");
        let write = queries
            .iter()
            .find(|(sql, _)| sql.to_lowercase().starts_with("update"))
            .expect("the refresh's write");
        assert!(read.1 && write.1, "{queries:?}");

        app.travel(Duration::from_secs(5 * 60));
        assert!(
            !acme
                .run(async { cache::lock("import", 1.minutes())?.acquire().await })
                .await?,
            "the refresh was undone"
        );

        Ok(())
    })
    .await
}

/// Gives `tenant` a user with id 1 and the same email as every other tenant's.
async fn matching_user(tenant: &Tenant, name: &'static str) -> laravel::Result<()> {
    tenant
        .run(async move {
            create!(User {
                name: name,
                email: "sam@example.com",
                password: "secret"
            })
            .await
            .map(drop)
        })
        .await
}

#[laravel::test]
async fn password_resets_belong_to_one_tenant_even_with_matching_users() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        matching_user(&acme, "acme's Sam").await?;
        matching_user(&globex, "globex's Sam").await?;
        let email = "sam@example.com";

        // Laravel names a reset token after the user's id alone. Each tenant's Sam still gets a
        // link of their own, rather than globex's request being taken for a resend of acme's.
        let link = |tenant: &Tenant| {
            app.get(format!("/password/forgot/{email}"))
                .for_tenant(tenant)
        };
        let acme_token = link(&acme).await.assert_ok().text();
        let globex_token = link(&globex).await.assert_ok().text();
        assert!(!acme_token.is_empty() && !globex_token.is_empty());

        let valid = |tenant: &Tenant, token: &str| {
            app.get(format!("/password/valid/{email}/{token}"))
                .for_tenant(tenant)
        };
        valid(&acme, &acme_token).await.assert_see("acme's Sam");
        valid(&globex, &globex_token)
            .await
            .assert_see("globex's Sam");
        // One tenant's link opens nothing at the other.
        valid(&globex, &acme_token).await.assert_see("invalid");
        valid(&acme, &globex_token).await.assert_see("invalid");

        // acme's token can't reset globex's Sam, and trying leaves globex's own link working.
        let reset = |tenant: &Tenant, token: &str| {
            app.get(format!("/password/reset/{email}/{token}"))
                .header("accept", "application/json")
                .for_tenant(tenant)
        };
        reset(&globex, &acme_token).await.assert_status(422);
        valid(&globex, &globex_token)
            .await
            .assert_see("globex's Sam");

        // Resetting acme's Sam uses up only acme's link.
        reset(&acme, &acme_token).await.assert_see("acme's Sam");
        valid(&acme, &acme_token).await.assert_see("invalid");
        valid(&globex, &globex_token)
            .await
            .assert_see("globex's Sam");
        reset(&globex, &globex_token)
            .await
            .assert_see("globex's Sam");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_login_only_clears_its_own_tenants_attempts() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        matching_user(&acme, "acme's Sam").await?;
        matching_user(&globex, "globex's Sam").await?;
        // Laravel counts a login's attempts under the email and client alone, three a minute.
        let login = |tenant: &Tenant, password: &str| {
            app.get(format!("/login/attempt/sam@example.com/{password}"))
                .header("accept", "application/json")
                .for_tenant(tenant)
        };

        // Two wrong passwords at each tenant: neither is held back by the other's.
        for tenant in [&acme, &globex] {
            for _ in 0..2 {
                login(tenant, "wrong")
                    .await
                    .assert_status(422)
                    .assert_dont_see("seconds");
            }
        }

        // acme's Sam signs in, which clears acme's count and not globex's: globex's third wrong
        // password uses up its attempts, and its fourth is held back, right password or not.
        login(&acme, "secret").await.assert_see("acme's Sam");
        login(&globex, "wrong").await.assert_status(422);
        login(&globex, "secret")
            .await
            .assert_status(429)
            .assert_see("seconds");
        // acme's count started again from nothing.
        for _ in 0..2 {
            login(&acme, "wrong").await.assert_dont_see("seconds");
        }
        login(&acme, "secret").await.assert_see("acme's Sam");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn laravels_own_throttle_counts_each_tenant_apart_after_identification() -> laravel::Result<()>
{
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        // Laravel's throttle runs after identification, so the tenant store names its count
        // after the tenant, though the throttle's own key names only the client.
        for _ in 0..2 {
            app.get("/throttled-together")
                .for_tenant(&acme)
                .await
                .assert_ok();
        }
        app.get("/throttled-together")
            .for_tenant(&acme)
            .await
            .assert_status(429);
        app.get("/throttled-together")
            .for_tenant(&globex)
            .await
            .assert_ok();

        Ok(())
    })
    .await
}

#[laravel::test]
async fn concurrent_rate_limits_allow_exactly_the_limit_for_each_tenant() -> laravel::Result<()> {
    use laravel::rate_limit::{self, Limit};

    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let attempt = || async {
            Ok::<_, laravel::Error>(
                rate_limit::attempt("exports", Limit::per_minute(5))
                    .await?
                    .is_ok(),
            )
        };
        let allowed = |results: Vec<bool>| results.into_iter().filter(|ok| *ok).count();

        // Twelve attempts at once in each of acme, globex and central: five each get through.
        let (acme_results, globex_results, central_results) = futures_util::try_join!(
            futures_util::future::try_join_all((0..12).map(|_| acme.run(attempt()))),
            futures_util::future::try_join_all((0..12).map(|_| globex.run(attempt()))),
            futures_util::future::try_join_all((0..12).map(|_| tenancy::central(attempt()))),
        )?;
        assert_eq!(allowed(acme_results), 5);
        assert_eq!(allowed(globex_results), 5);
        assert_eq!(allowed(central_results), 5);

        Ok(())
    })
    .await
}

/// An application whose default store is the tenant store under test, with jobs on the central
/// database's queue for a worker to run.
fn queued_app() -> Application {
    common::create_from(
        configure().with_envs([("CACHE_STORE", store()), ("QUEUE_CONNECTION", "database")]),
    )
}

/// Works the queue until it's empty, as a worker process would.
async fn work(app: &Application) {
    app.command("queue:work --stop-when-empty")
        .await
        .assert_successful();
}

/// What `tenant` has recorded, or central when there's no tenant.
async fn recorded(tenant: Option<&Tenant>) -> laravel::Result<Vec<String>> {
    match tenant {
        Some(tenant) => tenant.run(common::names()).await,
        None => tenancy::central(common::names()).await,
    }
}

/// A job unique for good: its lock has no expiry. Records the tenant it ran as, then fails if
/// asked to, with no retries.
#[derive(Queueable)]
pub struct ExportForGood {
    fail: bool,
}

#[job(unique, tries = 1)]
impl ExportForGood {
    fn unique_id(&self) -> String {
        "report".to_owned()
    }

    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let name = tenancy::key().unwrap_or_else(|| "central".to_owned());
        create!(common::Project {
            name: format!("exported as {name}")
        })
        .await?;
        if self.fail {
            return Err(laravel::Error::msg("the export failed"));
        }

        Ok(())
    }
}

/// Dispatches `job` as `tenant`, or centrally.
async fn dispatch_as<J: laravel::queue::Job + Send + 'static>(
    tenant: Option<&Tenant>,
    job: J,
) -> laravel::Result<()> {
    let dispatch = async move { laravel::queue::dispatch(job).await.map(drop) };
    match tenant {
        Some(tenant) => tenant.run(dispatch).await,
        None => tenancy::central(dispatch).await,
    }
}

#[laravel::test]
async fn a_plain_unique_job_stays_locked_after_success_or_terminal_failure() -> laravel::Result<()>
{
    let app = queued_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        // acme's export succeeds and globex's fails for good. Each took its own lock.
        dispatch_as(Some(&acme), ExportForGood { fail: false }).await?;
        dispatch_as(Some(&globex), ExportForGood { fail: true }).await?;
        work(&app).await;
        assert_eq!(recorded(Some(&acme)).await?, ["exported as acme"]);
        assert_eq!(recorded(Some(&globex)).await?, ["exported as globex"]);

        // The worker lets go of a lock outside the job, where it can't name the tenant's lock,
        // so both stay locked and later dispatches are dropped, however much time passes.
        if store() != "tenant-redis" {
            app.travel(Duration::from_secs(10 * 365 * 24 * 60 * 60));
        }
        dispatch_as(Some(&acme), ExportForGood { fail: false }).await?;
        dispatch_as(Some(&globex), ExportForGood { fail: false }).await?;
        work(&app).await;
        assert_eq!(recorded(Some(&acme)).await?, ["exported as acme"]);
        assert_eq!(recorded(Some(&globex)).await?, ["exported as globex"]);

        Ok(())
    })
    .await
}

/// A job unique for two seconds after it's dispatched.
#[derive(Queueable)]
pub struct ExportBriefly;

#[job(unique_for = 2.seconds())]
impl ExportBriefly {
    fn unique_id(&self) -> String {
        "report".to_owned()
    }

    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let name = tenancy::key().unwrap_or_else(|| "central".to_owned());
        create!(common::Project {
            name: format!("exported as {name}")
        })
        .await?;

        Ok(())
    }
}

#[laravel::test]
async fn a_finite_unique_lock_allows_dispatch_only_after_expiry() -> laravel::Result<()> {
    let app = queued_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;

        dispatch_as(Some(&acme), ExportBriefly).await?;
        work(&app).await;
        // Finishing doesn't end the lock early.
        dispatch_as(Some(&acme), ExportBriefly).await?;
        work(&app).await;
        assert_eq!(recorded(Some(&acme)).await?, ["exported as acme"]);

        expire(&app, Duration::from_secs(3)).await;
        dispatch_as(Some(&acme), ExportBriefly).await?;
        work(&app).await;
        assert_eq!(
            recorded(Some(&acme)).await?,
            ["exported as acme", "exported as acme"]
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_worker_cannot_release_another_tenants_lock() -> laravel::Result<()> {
    let app = queued_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        // The same unique job from acme, globex and central: three locks of the same name, so
        // all three run.
        for tenant in [Some(&acme), Some(&globex), None] {
            dispatch_as(tenant, ExportForGood { fail: false }).await?;
        }
        work(&app).await;
        assert_eq!(recorded(Some(&acme)).await?, ["exported as acme"]);
        assert_eq!(recorded(Some(&globex)).await?, ["exported as globex"]);
        assert_eq!(recorded(None).await?, ["exported as central"]);

        // The worker lets go of each lock from its own, central, context: central's is freed,
        // and neither tenant's.
        for tenant in [Some(&acme), Some(&globex), None] {
            dispatch_as(tenant, ExportForGood { fail: false }).await?;
        }
        work(&app).await;
        assert_eq!(recorded(Some(&acme)).await?, ["exported as acme"]);
        assert_eq!(recorded(Some(&globex)).await?, ["exported as globex"]);
        assert_eq!(
            recorded(None).await?,
            ["exported as central", "exported as central"]
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_strict_worker_keeps_working_but_frees_no_unique_lock_and_sees_no_signal()
-> laravel::Result<()> {
    let app = common::create_from(configure().with_envs([
        ("CACHE_STORE", store()),
        ("QUEUE_CONNECTION", "database"),
        ("TENANCY_STRICT", "true"),
    ]));
    app.scope(async || {
        app.command("migrate --database central --force")
            .await
            .assert_successful();

        // `queue:restart` runs in strict mode's unscoped work, where a tenant store refuses it.
        app.command("queue:restart")
            .await
            .assert_failed()
            .assert_error_output_contains("neither a tenant's nor central");

        // The worker's restart and pause checks are refused the same way. It logs that and keeps
        // working, and a central unique job runs. Its lock is let go of outside the job, where a
        // tenant store refuses too, so it stays: the same job dispatched again doesn't run.
        dispatch_as(None, ExportForGood { fail: false }).await?;
        work(&app).await;
        assert_eq!(recorded(None).await?, ["exported as central"]);
        dispatch_as(None, ExportForGood { fail: false }).await?;
        work(&app).await;
        assert_eq!(recorded(None).await?, ["exported as central"]);

        Ok(())
    })
    .await
}

/// A unique job, tried twice, that records each time its handler runs.
#[derive(Queueable)]
pub struct Charge;

#[job(unique, tries = 2)]
impl Charge {
    fn unique_id(&self) -> String {
        "invoice".to_owned()
    }

    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        create!(common::Project { name: "charged" }).await?;
        Ok(())
    }
}

/// An ordinary job that records that it ran.
#[derive(Queueable)]
pub struct Receipt;

#[job]
impl Receipt {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        create!(common::Project { name: "receipt" }).await?;
        Ok(())
    }
}

#[laravel::test]
async fn a_strict_chain_stops_after_a_unique_link_and_runs_it_again() -> laravel::Result<()> {
    let app = common::create_from(configure().with_envs([
        ("CACHE_STORE", store()),
        ("QUEUE_CONNECTION", "database"),
        ("TENANCY_STRICT", "true"),
    ]));
    app.scope(async || {
        app.command("migrate --database central --force")
            .await
            .assert_successful();

        // Laravel lets go of the unique link's lock before it queues the next link, outside
        // the job, where a tenant store refuses in strict mode. The worker retries the link
        // that succeeded, so its handler runs again, and the chain never moves on.
        tenancy::central(async { laravel::queue::chain((Charge, Receipt)).await.map(drop) })
            .await?;
        work(&app).await;
        let mut ran = recorded(None).await?;
        ran.sort();
        assert_eq!(ran, ["charged", "charged"]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_unscoped_unique_release_cannot_unlock_a_tenant_by_name() -> laravel::Result<()> {
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let name = "laravel:unique:13:ExportForGood:report";
        let owner = acme
            .run(async {
                let lock = cache::lock(name, 1.hours())?;
                assert!(lock.acquire().await?);
                Ok::<_, laravel::Error>(lock.owner().to_owned())
            })
            .await?;

        // Central work with acme's token, by the lock's name or by the name acme's lock is
        // stored under, frees nothing.
        let physical = format!("tenant:acme:{}:lock:{name}", acme.id);
        for name in [name, physical.as_str()] {
            let released =
                tenancy::central(async { cache::restore_lock(name, &owner)?.release().await })
                    .await?;
            assert!(!released, "central released acme's lock as `{name}`");
        }
        let still = acme
            .run(async { cache::lock(name, 1.hours())?.acquire().await })
            .await?;
        assert!(!still, "acme's lock was freed");

        Ok(())
    })
    .await
}

/// A debounced job: of the dispatches within a second, only the latest is meant to run.
#[derive(Queueable)]
pub struct Digest;

#[job(debounce_for = 1.seconds())]
impl Digest {
    fn debounce_id(&self) -> String {
        "daily".to_owned()
    }

    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let name = tenancy::key().unwrap_or_else(|| "central".to_owned());
        create!(common::Project {
            name: format!("digest as {name}")
        })
        .await?;

        Ok(())
    }
}

#[laravel::test]
async fn a_debounce_read_before_middleware_never_reads_central_for_a_tenant() -> laravel::Result<()>
{
    let app = queued_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;

        // acme's digest is dispatched, then central's: central's is the latest under the same
        // name in central's entries.
        dispatch_as(Some(&acme), Digest).await?;
        dispatch_as(None, Digest).await?;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        work(&app).await;

        // The worker checks for a later dispatch before `TenantAware` runs, where acme's job can't
        // read the cache, so it runs rather than being taken over by central's.
        assert_eq!(recorded(Some(&acme)).await?, ["digest as acme"]);
        assert_eq!(recorded(None).await?, ["digest as central"]);

        // The same check can't hold acme's own earlier digest back either, which is why
        // `tenants:check` warns about debounced jobs on a tenant store.
        dispatch_as(Some(&acme), Digest).await?;
        dispatch_as(Some(&acme), Digest).await?;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        work(&app).await;
        assert_eq!(
            recorded(Some(&acme)).await?,
            ["digest as acme", "digest as acme", "digest as acme"]
        );

        Ok(())
    })
    .await
}

static SYNCED: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Runs `schedule:run` once in strict mode, with the scheduler's overlap locks in `lock_store`,
/// and says whether its one task, marked `without_overlapping`, ran.
async fn scheduled_in_strict_mode(lock_store: &'static str) -> laravel::Result<bool> {
    let app = common::create_from(
        configure()
            .with_envs([("CACHE_STORE", store()), ("TENANCY_STRICT", "true")])
            .with_config(|config, _| {
                // The scheduler's own store of the native `database` driver, on the central
                // connection by name, with tables of its own.
                let central = config.database.default.clone();
                config.cache.add_store(
                    "scheduler",
                    laravel::config::cache::DatabaseStore::new()
                        .connection(central)
                        .table("scheduler_cache")
                        .lock_table("scheduler_cache_locks"),
                );
            })
            .with_schedule(move |schedule, _| {
                schedule.use_cache(lock_store);
                schedule
                    .call(move || async move {
                        SYNCED
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(lock_store);
                        Ok(())
                    })
                    .name("sync")
                    .every_minute()
                    .without_overlapping();
            }),
    );
    app.scope(async || {
        app.command("migrate --database central --force")
            .await
            .assert_successful();
        app.command("schedule:run").await;

        Ok(SYNCED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&lock_store))
    })
    .await
}

#[test]
fn a_scheduler_with_a_central_lock_store_runs_in_strict_mode() -> laravel::Result<()> {
    // Laravel's `schedule:run` nests futures of about 170 KB each in a debug build, which comes
    // within a few KB of a test thread's 2 MB stack, and over it on some runs. The command runs on
    // the main thread's larger stack in an application, so this test gives it one too. Every
    // other test keeps the default, so the package's own futures still fail if they grow too deep.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime")
                .block_on(async {
                    // The scheduler takes its overlap locks outside any tenant, which strict mode
                    // treats as neither a tenant's work nor central. A tenant store refuses it, so
                    // the task doesn't run.
                    assert!(!scheduled_in_strict_mode(store()).await?);

                    // A store that needs no tenant lets it run: a native `database` store on the
                    // central connection, Redis, or memory, for a scheduler on one server.
                    assert!(scheduled_in_strict_mode("memory").await?);
                    assert!(scheduled_in_strict_mode("scheduler").await?);
                    #[cfg(feature = "redis")]
                    assert!(scheduled_in_strict_mode("redis").await?);

                    Ok(())
                })
        })
        .expect("a thread")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

#[laravel::test]
async fn central_flush_keeps_other_prefixes_and_every_live_lock() -> laravel::Result<()> {
    if store() != "tenant-database" {
        return Ok(());
    }
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let prefix = laravel::config().cache.prefix.clone();
        acme.run(async {
            cache::put("report", "acme's", HOUR).await?;
            cache::lock("import", 1.hours())?.acquire().await
        })
        .await?;
        tenancy::central(cache::put("report", "central's", HOUR)).await?;

        // Entries the flush must leave: another installation's, another store's whose name
        // starts with this one's, and one that differs from this store's names only where an
        // unescaped `_` wildcard would match it.
        let lookalike = prefix.replacen('_', "x", 1);
        let others = [
            "elsewhere_:tenant-database:central:value:report".to_owned(),
            format!("{prefix}:tenant-database-2:central:value:report"),
            format!("{lookalike}:tenant-database:central:value:report"),
        ];
        let expiration = laravel::now()
            .timestamp()
            .checked_add(HOUR)
            .expect("an hour from now");
        tenancy::central(async {
            for key in &others {
                db::table("cache")
                    .insert(db::values! { key: key.as_str(), value: "\"kept\"", expiration: expiration })
                    .await?;
            }
            cache::flush().await
        })
        .await?;

        let mut kept: Vec<String> = tenancy::central(db::table("cache").pluck("key")).await?;
        kept.sort();
        let mut expected = others.to_vec();
        expected.sort();
        assert_eq!(kept, expected);
        assert_eq!(acme.run(cache::get::<String>("report")).await?, None);
        assert_eq!(
            tenancy::central(cache::get::<String>("report")).await?,
            None
        );
        // acme's lock is still held.
        assert!(
            !acme
                .run(async { cache::lock("import", 1.hours())?.acquire().await })
                .await?
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn central_prune_removes_only_this_stores_expired_entries() -> laravel::Result<()> {
    if store() != "tenant-database" {
        return Ok(());
    }
    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let prefix = laravel::config().cache.prefix.clone();

        // acme's short value and lock run out; its long ones don't.
        acme.run(async {
            cache::put("brief", "acme's", 1.seconds()).await?;
            cache::put("report", "acme's", HOUR).await?;
            assert!(cache::lock("brief", 1.seconds())?.acquire().await?);
            cache::lock("import", 1.hours())?.acquire().await
        })
        .await?;
        // Expired entries the prune must leave: another installation's, another store's whose
        // name starts with this one's, and one an unescaped `_` wildcard would match.
        let lookalike = prefix.replacen('_', "x", 1);
        let others = [
            "elsewhere_:tenant-database:central:value:old".to_owned(),
            format!("{prefix}:tenant-database-2:central:value:old"),
            format!("{lookalike}:tenant-database:central:value:old"),
        ];
        let past = laravel::now().timestamp();
        tenancy::central(async {
            for key in &others {
                db::table("cache")
                    .insert(db::values! { key: key.as_str(), value: "\"old\"", expiration: past })
                    .await?;
                db::table("cache_locks")
                    .insert(db::values! { key: key.as_str(), owner: "other", expiration: past })
                    .await?;
            }
            Ok::<_, laravel::Error>(())
        })
        .await?;
        app.travel(Duration::from_secs(5));

        // A tenant can't prune the store every tenant shares.
        assert!(
            acme.run(async { cache::store("tenant-database")?.prune().await })
                .await
                .is_err()
        );
        tenancy::central(async { cache::store("tenant-database")?.prune().await }).await?;

        let values: Vec<String> = tenancy::central(db::table("cache").pluck("key")).await?;
        let locks: Vec<String> = tenancy::central(db::table("cache_locks").pluck("key")).await?;
        for key in &others {
            assert!(values.contains(key), "{key} was pruned from the values");
            assert!(locks.contains(key), "{key} was pruned from the locks");
        }
        // Only acme's live value and lock are left of this store's.
        assert_eq!(values.len(), others.len() + 1, "{values:?}");
        assert_eq!(locks.len(), others.len() + 1, "{locks:?}");
        assert_eq!(
            acme.run(cache::get::<String>("report")).await?.as_deref(),
            Some("acme's")
        );
        assert!(
            !acme
                .run(async { cache::lock("import", 1.hours())?.acquire().await })
                .await?
        );

        Ok(())
    })
    .await
}

/// What the cross-process test shares with the process it starts: a central database, a prefix
/// for its tenants' databases, and a cache prefix.
struct SharedInstall {
    url: String,
    prefix: String,
    cache_prefix: String,
}

const SHARED_INSTALL: &str = "TENANCY_TEST_SHARED_CACHE";

impl SharedInstall {
    fn new() -> Self {
        let process = std::process::id();
        let url = match std::env::var("TENANCY_TEST_SERVER") {
            Ok(server) => {
                common::sweep::central_databases(&server, "tenancy_central");
                format!(
                    "{}/tenancy_central_{process}_cache",
                    server.trim_end_matches('/')
                )
            }
            Err(_) => {
                let directory = tempfile::tempdir().expect("a temporary directory").keep();
                format!("sqlite://{}/central.sqlite?mode=rwc", directory.display())
            }
        };

        Self {
            url,
            prefix: format!("tenant_test_{process}_cache_"),
            cache_prefix: unique_prefix("").to_owned(),
        }
    }

    fn decode(text: &str) -> Self {
        let mut parts = text.split('\n').map(str::to_owned);
        let mut next = || parts.next().expect("a shared setting");

        Self {
            url: next(),
            prefix: next(),
            cache_prefix: next(),
        }
    }

    /// The application as both processes run it: not a testing application, which would give
    /// each process's tenants databases of their own.
    fn app(&self) -> Application {
        configure()
            .with_envs([("APP_ENV", "local"), ("CACHE_STORE", store())])
            .with_env("DATABASE_URL", self.url.as_str())
            .with_env("TENANCY_DATABASE_PREFIX", self.prefix.as_str())
            .with_env("CACHE_PREFIX", self.cache_prefix.as_str())
            .with_env(
                "TENANCY_ISOLATION",
                std::env::var("TENANCY_TEST_ISOLATION").unwrap_or_else(|_| "database".to_owned()),
            )
            .create()
    }

    /// Runs [`a_cache_process`] in a process of its own, and says whether its checks passed.
    async fn process(&self) -> bool {
        let mut command =
            std::process::Command::new(std::env::current_exe().expect("the test binary"));
        command
            .args([
                "two_apps_share_only_the_same_tenants_values_and_locks",
                "--exact",
                "--nocapture",
            ])
            .env(
                SHARED_INSTALL,
                [&self.url, &self.prefix, &self.cache_prefix]
                    .map(String::as_str)
                    .join("\n"),
            )
            .stdout(std::process::Stdio::null());

        tokio::task::spawn_blocking(move || command.status().expect("the process ran"))
            .await
            .expect("the process was waited for")
            .success()
    }
}

#[laravel::test]
async fn two_apps_share_only_the_same_tenants_values_and_locks() -> laravel::Result<()> {
    // The child runs only the worker half against the parent's disposable installation.
    if std::env::var_os(SHARED_INSTALL).is_some() {
        return a_cache_process().await;
    }
    // A process's own memory isn't shared, so only the persistent stores are.
    if store() == "tenant-memory" {
        return Ok(());
    }
    let shared = SharedInstall::new();
    let app = shared.app();
    let (acme, globex) = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = tenant("acme").await?;
            let globex = tenant("globex").await?;
            acme.run(async {
                cache::put("report", "acme's", HOUR).await?;
                cache::lock("import", 1.hours())?.acquire().await
            })
            .await?;

            Ok::<_, laravel::Error>((acme, globex))
        })
        .await?;

    // The other process sees acme's value and lock as acme, and neither as globex or central.
    assert!(shared.process().await, "the other process's checks failed");

    // What it wrote as globex is globex's alone here too.
    app.scope(async || {
        assert_eq!(
            globex.run(cache::get::<String>("report")).await?.as_deref(),
            Some("globex's, from the other process")
        );
        assert_eq!(
            acme.run(cache::get::<String>("report")).await?.as_deref(),
            Some("acme's")
        );
        assert_eq!(
            tenancy::central(cache::get::<String>("report")).await?,
            None
        );

        Ok(())
    })
    .await
}

async fn a_cache_process() -> laravel::Result<()> {
    let shared = std::env::var(SHARED_INSTALL)?;
    let app = SharedInstall::decode(&shared).app();
    app.scope(async || {
        let find = |slug: &'static str| async move {
            Tenant::query()
                .filter(Tenant::slug.eq(slug))
                .first_or_fail()
                .await
        };
        let acme = find("acme").await?;
        let globex = find("globex").await?;

        assert_eq!(
            acme.run(cache::get::<String>("report")).await?.as_deref(),
            Some("acme's")
        );
        assert!(
            !acme
                .run(async { cache::lock("import", 1.hours())?.acquire().await })
                .await?,
            "acme's lock wasn't seen as held"
        );
        assert_eq!(globex.run(cache::get::<String>("report")).await?, None);
        assert!(
            globex
                .run(async { cache::lock("import", 1.hours())?.acquire().await })
                .await?,
            "globex was held off by acme's lock"
        );
        assert_eq!(
            tenancy::central(cache::get::<String>("report")).await?,
            None
        );
        globex
            .run(cache::put(
                "report",
                "globex's, from the other process",
                HOUR,
            ))
            .await?;

        Ok(())
    })
    .await
}

/// One link of a chain started from a tenant's ready event: keeps its step in the cache under a
/// name every link shares, reads back what the link before it kept there, and records both.
#[derive(Queueable)]
pub struct Remember {
    step: String,
}

#[job(tries = 1)]
impl Remember {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let before = cache::get::<String>("last-step")
            .await?
            .unwrap_or_else(|| "nothing".to_owned());
        cache::put("last-step", self.step.as_str(), HOUR).await?;
        create!(common::Project {
            name: format!("{} after {before}", self.step)
        })
        .await?;

        Ok(())
    }
}

/// Starts a chain of two [`Remember`] links as the tenant that became ready.
async fn remember_when_ready(
    event: laravel::event::Event<tenancy::events::TenantReady>,
) -> laravel::Result<()> {
    event
        .run(async {
            laravel::queue::chain((
                Remember {
                    step: "one".to_owned(),
                },
                Remember {
                    step: "two".to_owned(),
                },
            ))
            .await
            .map(drop)
        })
        .await
}

#[laravel::test]
async fn a_scoped_cache_and_a_ready_chain_work_together_in_strict_mode() -> laravel::Result<()> {
    let app = common::create_from(
        configure()
            .with_envs([
                ("CACHE_STORE", store()),
                ("QUEUE_CONNECTION", "database"),
                ("TENANCY_STRICT", "true"),
            ])
            .with_events(|events, _| {
                events.listen(remember_when_ready);
            }),
    );
    app.scope(async || {
        app.command("migrate --database central --force")
            .await
            .assert_successful();
        let globex = tenant("globex").await?;
        globex
            .run(cache::put("last-step", "globex's", HOUR))
            .await?;
        tenancy::central(cache::put("last-step", "central's", HOUR)).await?;

        app.command("tenants:pending-create --count 1")
            .await
            .assert_successful();
        let given = tenancy::central(Tenant::pull_pending())
            .await?
            .expect("the pending tenant");
        work(&app).await;

        // Each link ran as the tenant, in order, and saw only what the tenant's own links kept.
        assert_eq!(
            recorded(Some(&given)).await?,
            ["one after nothing", "two after one"]
        );
        assert_eq!(
            given
                .run(cache::get::<String>("last-step"))
                .await?
                .as_deref(),
            Some("two")
        );
        // Another tenant's and central's values under the same name are untouched.
        assert_eq!(
            globex
                .run(cache::get::<String>("last-step"))
                .await?
                .as_deref(),
            Some("globex's")
        );
        assert_eq!(
            tenancy::central(cache::get::<String>("last-step"))
                .await?
                .as_deref(),
            Some("central's")
        );
        assert!(recorded(None).await?.is_empty());
        assert!(recorded(Some(&globex)).await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn strict_workers_cannot_trigger_shared_failover_through_a_nested_store()
-> laravel::Result<()> {
    use laravel::config::cache::DatabaseStore;

    let mut fallbacks = vec!["memory", "pinned", "custom"];
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() == Ok("schema") {
        fallbacks.push("qualified");
    }
    for shared in fallbacks {
        let error = boot_error(
            configure()
                .with_envs([("TENANCY_STRICT", "true"), ("CACHE_STORE", "outer")])
                .with_config(move |config, _| {
                    config
                        .cache
                        .add_store("qualified", DatabaseStore::new().table("public.cache"));
                    config
                        .cache
                        .add_store("pinned", DatabaseStore::new().connection("central"));
                    config
                        .cache
                        .add_store("custom", StoreConfig::custom("custom"));
                    config
                        .cache
                        .add_store("inner", StoreConfig::failover(["database"]));
                    config
                        .cache
                        .add_store("outer", StoreConfig::failover(["inner", shared]));
                })
                .with_services(|app| {
                    app.cache()
                        .extend("custom", |_, _| async { Ok(MemoryStore::default()) });
                }),
        )
        .await;
        assert!(
            error.contains("shared fallback") && error.contains("outer"),
            "{error}"
        );
    }

    // The built-in mixed failover still exists by name, but no worker polls it.
    let app = common::create_from(
        configure()
            .with_envs([("TENANCY_STRICT", "true"), ("CACHE_STORE", "both")])
            .with_config(|config, _| {
                config
                    .cache
                    .add_store("second", DatabaseStore::new().table("other_cache"));
                config
                    .cache
                    .add_store("both", StoreConfig::failover(["database", "second"]));
            }),
    );
    app.boot().await?;
    Ok(())
}

#[laravel::test]
async fn queue_and_cache_ownership_match_the_lean_model() -> laravel::Result<()> {
    use laravel::context::{add_hidden, forget_hidden};
    use tenancy::queue::{as_tenant, require_tenant};

    let app = scoped_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        tenancy::central(cache::put("owner", "central", HOUR)).await?;
        acme.run(cache::put("owner", "acme", HOUR)).await?;
        globex.run(cache::put("owner", "globex", HOUR)).await?;

        // The Lean table names two distinct keys and IDs symbolically. Use the
        // actual primary keys assigned by this backend, including on a shared CI server.
        let field = |name: &str, kind: &str, first: &str, second: &str| match kind {
            "0" => forget_hidden(name),
            "1" => add_hidden(name, 7),
            "2" => add_hidden(name, first),
            "3" => add_hidden(name, second),
            _ => panic!("unknown field"),
        };
        let check = |actual: laravel::Result<Option<String>>, expected: &str| {
            if expected == "deny" {
                assert!(actual.is_err(), "unexpected owner {actual:?}");
            } else {
                assert_eq!(actual.unwrap().as_deref(), Some(expected));
            }
        };
        for line in include_str!("../proofs/scope.txt").lines() {
            let [key, id, job, required, unbound, bound] = line
                .split_whitespace()
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            let carry = || {
                field("tenancy.tenant", key, "acme", "globex");
                field(
                    "tenancy.tenant_id",
                    id,
                    &acme.id.to_string(),
                    &globex.id.to_string(),
                );
            };
            acme.run(async {
                carry();
                check(cache::get::<String>("owner").await, bound);
            })
            .await;

            carry();
            check(cache::get::<String>("owner").await, unbound);
            let identify = |expected: &str| {
                assert_ne!(expected, "deny", "a refused job entered its handler");
                assert_eq!(tenancy::key().as_deref().unwrap_or("central"), expected);
            };
            check(
                as_tenant(async {
                    identify(job);
                    cache::get::<String>("owner").await
                })
                .await,
                job,
            );
            check(
                require_tenant(async {
                    identify(required);
                    cache::get::<String>("owner").await
                })
                .await,
                required,
            );
            forget_hidden("tenancy.tenant");
            forget_hidden("tenancy.tenant_id");
        }
        Ok(())
    })
    .await
}

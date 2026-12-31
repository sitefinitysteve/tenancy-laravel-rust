//! Rollouts of `tenants:migrate` kept on disk with `--rollout`.
//!
//! The applications here aren't testing ones, which would each give their tenants databases of
//! their own: a rollout is carried on by another application, or another process, on the same ones.

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use common::Tenant;
use laravel::model::create;
use laravel::prelude::*;
use tenancy::testing::prelude::*;
use tokio::sync::oneshot;

laravel::db::migrations!(fn receipts = "tests/database/rollouts");
laravel::db::migrations!(fn later = "tests/database/provisioning_later");

/// What the receipts migration does before it makes its table, for a tenant with a key here.
enum Before {
    Fail(&'static str),
    Hold(oneshot::Sender<()>, oneshot::Receiver<()>),
}

static BEFORE: Mutex<Option<HashMap<String, Before>>> = Mutex::new(None);
/// The tenants the receipts migration was run for. Every test names its tenants its own way.
static TRIED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The tenant whose migration stops a child process dead.
const CRASH: &str = "TENANCY_TEST_ROLLOUT_CRASH";
/// The database, prefix, isolation and lock directory a child process shares with its test.
const SHARED: &str = "TENANCY_TEST_ROLLOUT_SHARED";

pub async fn before_receipts() -> laravel::Result<()> {
    let key = tenancy::key().expect("a tenant");
    if std::env::var(CRASH).is_ok_and(|crash| crash == key) {
        std::process::abort();
    }
    TRIED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(key.clone());
    let before = BEFORE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
        .and_then(|before| before.remove(&key));
    match before {
        Some(Before::Fail(message)) => Err(laravel::Error::msg(message)),
        Some(Before::Hold(entered, release)) => {
            let _ = entered.send(());
            let _ = release.await;
            Ok(())
        }
        None => Ok(()),
    }
}

fn before(key: &str, what: Before) {
    BEFORE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .insert(key.to_owned(), what);
}

/// Holds the tenant's migration. The first end says it started, and the second lets it go on.
fn hold(key: &str) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (entered, started) = oneshot::channel();
    let (release, released) = oneshot::channel();
    before(key, Before::Hold(entered, released));

    (started, release)
}

/// Waits for a held migration to start, but not for ever: a run that's refused never starts it.
async fn begun(started: oneshot::Receiver<()>) {
    tokio::time::timeout(std::time::Duration::from_secs(20), started)
        .await
        .expect("the migration started in time")
        .expect("the migration started");
}

/// How many times the migration was tried for the tenant.
fn tried(key: &str) -> usize {
    TRIED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|tried| *tried == key)
        .count()
}

struct Shared {
    url: String,
    prefix: String,
    isolation: String,
    locks: PathBuf,
}

impl Shared {
    fn new() -> Self {
        static TESTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let test = TESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let process = std::process::id();
        let directory = tempfile::tempdir().expect("a temporary directory").keep();
        let url = match std::env::var("TENANCY_TEST_SERVER") {
            Ok(server) => {
                common::sweep::central_databases(&server, "tenancy_central");
                format!(
                    "{}/tenancy_central_{process}_o{test}",
                    server.trim_end_matches('/')
                )
            }
            Err(_) => format!("sqlite://{}/central.sqlite?mode=rwc", directory.display()),
        };
        let locks = directory.join("locks");
        std::fs::create_dir(&locks).expect("the lock directory");

        Self {
            url,
            prefix: format!("tenant_test_{process}_o{test}_"),
            isolation: std::env::var("TENANCY_TEST_ISOLATION")
                .unwrap_or_else(|_| "database".to_owned()),
            locks,
        }
    }

    fn app(&self) -> Application {
        self.app_with(receipts())
    }

    fn app_with(&self, migrations: laravel::db::Migrations) -> Application {
        let mut all = common::test_tenant_migrations();
        all.add(migrations);
        self.build(
            common::provider()
                .migrations(all)
                .coordinate_migrations(&self.locks),
        )
    }

    fn build(&self, provider: tenancy::TenancyServiceProvider<Tenant>) -> Application {
        common::configure_providing(provider)
            .with_env("APP_ENV", "local")
            .with_env("QUEUE_CONNECTION", "database")
            .with_env("WORKFLOW_STORE", "database")
            .with_env("DATABASE_URL", self.url.as_str())
            .with_env("TENANCY_DATABASE_PREFIX", self.prefix.as_str())
            .with_env("TENANCY_ISOLATION", self.isolation.as_str())
            .create()
    }

    fn file(&self, name: &str) -> PathBuf {
        self.locks.join("rollouts").join(format!("{name}.json"))
    }
}

/// Creates tenants with no databases yet, which migrating them makes.
async fn tenants<const N: usize>(app: &Application, slugs: [&str; N]) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    for slug in slugs {
        create!(Tenant {
            slug: slug,
            name: slug
        })
        .await?;
    }

    Ok(())
}

async fn find(slug: &str) -> laravel::Result<Tenant> {
    Tenant::query()
        .filter(Tenant::slug.eq(slug))
        .first_or_fail()
        .await
}

/// Whether the tenant's receipts table is there, asked as the tenant.
async fn has_receipts(slug: &str) -> laravel::Result<bool> {
    find(slug)
        .await?
        .run(async {
            Ok(laravel::db::manager()
                .default_connection()?
                .query("SELECT COUNT(*) FROM receipts")
                .select()
                .await
                .is_ok())
        })
        .await
}

#[laravel::test]
async fn a_killed_rollout_goes_on_only_once_its_interrupted_tenant_is_retried()
-> laravel::Result<()> {
    if let Ok(shared) = std::env::var(SHARED) {
        let mut parts = shared.split('\n').map(str::to_owned);
        let mut next = || parts.next().expect("a shared setting");
        let app = Shared {
            url: next(),
            prefix: next(),
            isolation: next(),
            locks: next().into(),
        }
        .app();
        return app
            .scope(async || {
                app.command("tenants:migrate --chunk 1 --rollout crash")
                    .await;
                Ok(())
            })
            .await;
    }

    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        tenants(&app, ["crash-a", "crash-b", "crash-c"]).await?;
        let mut child = std::process::Command::new(std::env::current_exe()?);
        child
            .args([
                "a_killed_rollout_goes_on_only_once_its_interrupted_tenant_is_retried",
                "--exact",
            ])
            .env(
                SHARED,
                format!(
                    "{}\n{}\n{}\n{}",
                    shared.url,
                    shared.prefix,
                    shared.isolation,
                    shared.locks.display()
                ),
            )
            .env(CRASH, "crash-b")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let status = tokio::task::spawn_blocking(move || child.status())
            .await
            .expect("the child was waited for")?;
        assert!(!status.success());

        app.command("tenants:migrate --rollout crash --status")
            .await
            .assert_successful()
            .assert_output_contains("Rollout crash: stopped")
            .assert_output_contains("Stage 1: 1 of 1 migrated")
            .assert_output_contains("crash-b: interrupted");
        app.command("tenants:migrate --rollout crash --resume")
            .await
            .assert_exit_code(1);
        assert_eq!(tried("crash-c"), 0);

        app.command("tenants:migrate --rollout crash --retry-failed")
            .await
            .assert_successful()
            .assert_error_output_contains("1 tenant(s) haven't been migrated");
        assert_eq!((tried("crash-b"), tried("crash-c")), (1, 0));
        app.command("tenants:migrate --rollout crash --resume")
            .await
            .assert_successful()
            .assert_error_output_contains("The rollout is complete");
        // The one migrated before the crash was left alone by both.
        assert_eq!((tried("crash-a"), tried("crash-c")), (0, 1));
        for slug in ["crash-a", "crash-b", "crash-c"] {
            assert!(has_receipts(slug).await?, "{slug}");
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_pause_lets_the_tenant_under_way_finish_and_starts_no_other() -> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        tenants(&app, ["pause-a", "pause-b", "pause-c"]).await?;
        let (started, release) = hold("pause-a");
        let run = app.command("tenants:migrate --concurrency 1 --rollout pause");
        let operator = async {
            begun(started).await;
            app.command("tenants:migrate --rollout pause --status")
                .await
                .assert_successful()
                .assert_output_contains("Rollout pause: running")
                .assert_output_contains("pause-a: being migrated");
            // Nobody else may run it, whichever way they ask.
            for control in ["--resume", "--retry-failed"] {
                app.command(&format!("tenants:migrate --rollout pause {control}"))
                    .await
                    .assert_exit_code(1);
            }
            app.command("tenants:migrate --rollout pause --pause")
                .await
                .assert_successful()
                .assert_error_output_contains("is pausing");
            app.command("tenants:migrate --rollout pause --status")
                .await
                .assert_output_contains("Rollout pause: pausing");
            release.send(()).expect("the migration is held");
        };
        let (output, ()) = tokio::join!(run, operator);
        output
            .assert_exit_code(1)
            .assert_error_output_contains("pause-a: ran 6 migration(s).")
            .assert_error_output_contains("The rollout is paused, with 2 tenant(s)");
        assert_eq!((tried("pause-b"), tried("pause-c")), (0, 0));

        Ok::<_, laravel::Error>(())
    })
    .await?;

    // A later deploy step, in an application of its own. A tenant created since isn't part of it.
    let app = shared.app();
    app.scope(async || {
        create!(Tenant {
            slug: "pause-new",
            name: "New"
        })
        .await?;
        app.command("tenants:migrate --rollout pause --status")
            .await
            .assert_output_contains("Rollout pause: paused");
        app.command("tenants:migrate --rollout pause --resume")
            .await
            .assert_successful();
        assert_eq!((tried("pause-a"), tried("pause-b")), (1, 1));
        assert_eq!((tried("pause-c"), tried("pause-new")), (1, 0));
        app.command("tenants:migrate --rollout pause --status")
            .await
            .assert_output_contains("Rollout pause: complete");
        app.command("tenants:migrate --rollout pause --resume")
            .await
            .assert_successful();
        assert_eq!(tried("pause-b"), 1);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_paused_retry_names_the_command_that_can_finish_it() -> laravel::Result<()> {
    use tenancy::events::MigrationRolloutStopped;

    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        tenants(&app, ["again-a", "again-b"]).await?;
        let fake = laravel::event::fake().only::<MigrationRolloutStopped>();
        for slug in ["again-a", "again-b"] {
            before(slug, Before::Fail("not yet"));
        }
        app.command("tenants:migrate --rollout again --concurrency 1")
            .await
            .assert_exit_code(1);
        let retry = "tenants:migrate --rollout again --retry-failed --concurrency 1";
        // Pause once mid-stage and once during the very last migration.
        for slug in ["again-a", "again-b"] {
            let (started, release) = hold(slug);
            let operator = async {
                begun(started).await;
                app.command("tenants:migrate --rollout again --pause")
                    .await
                    .assert_successful();
                release.send(()).expect("still migrating");
            };
            let (output, ()) = tokio::join!(app.command(retry), operator);
            let reports = fake.dispatched::<MigrationRolloutStopped>();
            let report = reports.last().expect("rollout stopped");
            if slug == "again-a" {
                output
                    .assert_exit_code(1)
                    .assert_error_output_contains("--retry-failed");
                assert!(!output.error_output().contains("--resume"));
                assert!(report.paused);
                assert_eq!((report.migrated, report.failed), (1, 1));
            } else {
                output
                    .assert_successful()
                    .assert_error_output_contains("The rollout is complete");
                assert!(!report.paused);
                assert_eq!((report.migrated, report.failed), (2, 0));
            }
        }
        assert_eq!((tried("again-a"), tried("again-b")), (2, 2));
        Ok(())
    })
    .await
}

#[laravel::test]
async fn retrying_reaches_only_the_failed_tenant_and_nothing_shows_its_error() -> laravel::Result<()>
{
    const SECRET: &str = "postgres://owner:hunter2@db.internal/acme";
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        tenants(&app, ["retry-first", "retry-b", "retry-c"]).await?;
        use tenancy::events::MigrationRolloutStopped;
        let fake = laravel::event::fake().only::<MigrationRolloutStopped>();
        let (logs, _guard) = common::capture_logs()?;
        before("retry-first", Before::Fail(SECRET));
        let run = app
            .command("tenants:migrate --first retry-first --chunk 1 --rollout retry")
            .await;
        run.assert_exit_code(1)
            .assert_error_output_contains("retry-first: its migration failed")
            .assert_error_output_contains("3 tenant(s) without a recorded success");
        let status = app
            .command("tenants:migrate --rollout retry --status")
            .await;
        status
            .assert_output_contains("Rollout retry: stopped")
            .assert_output_contains("Stage 1 (first): 0 of 1 migrated");
        let file = std::fs::read_to_string(shared.file("retry"))?;
        for shown in [
            run.output(),
            run.error_output(),
            status.output(),
            status.error_output(),
            &file,
        ] {
            for part in ["hunter2", "db.internal", "://"] {
                assert!(!shown.contains(part), "{shown}");
            }
        }

        app.command("tenants:migrate --rollout retry --resume")
            .await
            .assert_exit_code(1);
        assert_eq!((tried("retry-first"), tried("retry-b")), (1, 0));
        // It may fail again, and stays failed.
        before("retry-first", Before::Fail("again"));
        app.command("tenants:migrate --rollout retry --retry-failed")
            .await
            .assert_exit_code(1);
        app.command("tenants:migrate --rollout retry --retry-failed")
            .await
            .assert_successful();
        assert_eq!((tried("retry-first"), tried("retry-b")), (3, 0));
        app.command("tenants:migrate --rollout retry --retry-failed")
            .await
            .assert_successful()
            .assert_error_output_contains("no failed tenants");
        assert_eq!(tried("retry-first"), 3);
        app.command("tenants:migrate --rollout retry --resume")
            .await
            .assert_successful();
        assert!(has_receipts("retry-c").await?);
        let logs = std::fs::read_to_string(logs.path())?;
        let summaries: Vec<_> = logs
            .lines()
            .filter(|line| line.contains("tenancy::migration"))
            .collect();
        assert_eq!(summaries.len(), 4, "{logs}");
        assert!(summaries[0].contains("failed=1") && summaries[0].contains("waiting=2"));
        assert!(summaries[3].contains("migrated=3") && summaries[3].contains("failed=0"));
        assert!(
            summaries
                .iter()
                .all(|line| !line.contains("hunter2") && !line.contains("db.internal"))
        );
        let reports = fake.dispatched::<MigrationRolloutStopped>();
        assert_eq!(reports.len(), 4);
        assert!(
            reports
                .iter()
                .all(|event| event.rollout == "retry" && !event.paused)
        );
        assert_eq!((reports[0].failed, reports[0].waiting), (1, 2));
        assert_eq!((reports[2].failed, reports[2].migrated), (0, 1));
        assert_eq!((reports[3].waiting, reports[3].migrated), (0, 3));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_later_tenant_with_a_failed_tenants_key_is_never_migrated_in_its_place()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        tenants(&app, ["reused", "reused-other"]).await?;
        before("reused", Before::Fail("no"));
        app.command("tenants:migrate --first reused --rollout reused")
            .await
            .assert_exit_code(1);
        let old = find("reused").await?;
        let id = old.id;
        old.drop_database().await?;
        old.delete().await?;
        let new = create!(Tenant {
            slug: "reused",
            name: "Another customer"
        })
        .await?;
        assert_ne!(new.id, id);

        app.command("tenants:migrate --rollout reused --retry-failed")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("reused: it was deleted, or its key or database changed");
        assert_eq!(tried("reused"), 1);
        // Nothing was made for the new tenant either.
        assert!(
            new.try_run(async { Ok::<_, laravel::Error>(()) })
                .await
                .is_err()
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenant_whose_database_or_key_changed_is_refused_when_a_rollout_resumes()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        tenants(&app, ["moved-a", "moved-b", "moved-c"]).await?;
        let (started, release) = hold("moved-a");
        let run = app.command("tenants:migrate --concurrency 1 --rollout moved");
        let operator = async {
            begun(started).await;
            app.command("tenants:migrate --rollout moved --pause")
                .await
                .assert_successful();
            release.send(()).expect("held");
        };
        tokio::join!(run, operator).0.assert_exit_code(1);

        let elsewhere = format!("{}elsewhere", shared.prefix);
        Tenant::query()
            .filter(Tenant::slug.eq("moved-b"))
            .update()
            .database(Some(elsewhere))
            .await?;
        Tenant::query()
            .filter(Tenant::slug.eq("moved-c"))
            .update()
            .slug("moved-renamed")
            .await?;
        app.command("tenants:migrate --rollout moved --resume")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("moved-b: it was deleted")
            .assert_error_output_contains("moved-c: it was deleted");
        assert_eq!(tried("moved-b"), 0);
        assert_eq!(tried("moved-c") + tried("moved-renamed"), 0);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_build_with_other_migrations_cant_carry_a_rollout_on() -> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        tenants(&app, ["build-a", "build-b"]).await?;
        before("build-a", Before::Fail("no"));
        app.command("tenants:migrate --first build-a --rollout build")
            .await
            .assert_exit_code(1);

        Ok::<_, laravel::Error>(())
    })
    .await?;

    let mut both = receipts();
    both.add(later());
    // One more migration, and one fewer.
    for migrations in [both, laravel::db::Migrations::default()] {
        let app = shared.app_with(migrations);
        app.scope(async || {
            for control in ["--resume", "--retry-failed"] {
                app.command(&format!("tenants:migrate --rollout build {control}"))
                    .await
                    .assert_exit_code(1);
            }
            app.command("tenants:migrate --rollout build --status")
                .await
                .assert_successful()
                .assert_error_output_contains("other tenant migrations");
        })
        .await;
    }
    assert_eq!((tried("build-a"), tried("build-b")), (1, 0));

    // The build it was planned with still can.
    let app = shared.app();
    app.scope(async || {
        app.command("tenants:migrate --rollout build --retry-failed")
            .await
            .assert_successful();
    })
    .await;

    Ok(())
}

#[laravel::test]
async fn a_rollout_of_another_central_database_is_refused() -> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        tenants(&app, ["central-a", "central-b"]).await?;
        before("central-a", Before::Fail("no"));
        app.command("tenants:migrate --first central-a --rollout central")
            .await
            .assert_exit_code(1);

        Ok::<_, laravel::Error>(())
    })
    .await?;

    let mut staging = Shared::new();
    staging.locks.clone_from(&shared.locks);
    staging.prefix.clone_from(&shared.prefix);
    let app = staging.app();
    app.scope(async || {
        tenants(&app, ["central-a", "central-b"]).await?;
        let journal = std::fs::read(shared.file("central"))?;
        for control in ["--status", "--pause", "--resume", "--retry-failed"] {
            let report = app
                .command(&format!("tenants:migrate --rollout central {control}"))
                .await;
            report.assert_exit_code(1);
            assert!(!report.output().contains("central-a"));
            assert!(!report.error_output().contains("central-a"));
        }
        assert_eq!(std::fs::read(shared.file("central"))?, journal);
        assert_eq!((tried("central-a"), tried("central-b")), (1, 0));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_rollout_whose_file_is_lost_or_damaged_starts_no_more_tenants() -> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        tenants(&app, ["lost-a", "lost-b"]).await?;
        let (started, release) = hold("lost-a");
        let run = app.command("tenants:migrate --chunk 1 --rollout lost");
        let file = shared.file("lost");
        let operator = async {
            begun(started).await;
            std::fs::write(&file, "{\"format\": 1}").expect("the file is damaged");
            release.send(()).expect("held");
        };
        tokio::join!(run, operator).0.assert_exit_code(1);
        assert_eq!(tried("lost-b"), 0);

        for control in ["--status", "--pause", "--resume", "--retry-failed"] {
            app.command(&format!("tenants:migrate --rollout lost {control}"))
                .await
                .assert_exit_code(1);
        }
        // Nor is it written over.
        app.command("tenants:migrate --rollout lost")
            .await
            .assert_exit_code(1);
        assert_eq!(std::fs::read_to_string(&file)?, "{\"format\": 1}");
        assert_eq!(tried("lost-b"), 0);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenant_busy_with_another_migration_fails_and_can_be_retried() -> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        tenants(&app, ["busy-a", "busy-b"]).await?;
        let (started, release) = hold("busy-a");
        let other = app.command("tenants:migrate --tenant busy-a");
        let operator = async {
            begun(started).await;
            app.command("tenants:migrate --chunk 1 --rollout busy")
                .await
                .assert_exit_code(1)
                .assert_error_output_contains("busy-a: its database is busy");
            assert_eq!(tried("busy-b"), 0);
            release.send(()).expect("held");
        };
        tokio::join!(other, operator).0.assert_successful();
        app.command("tenants:migrate --rollout busy --retry-failed")
            .await
            .assert_successful();
        assert_eq!(tried("busy-a"), 1);

        Ok(())
    })
    .await
}

struct Empty;

impl tenancy::provisioning::Provision for Empty {
    const NAME: &'static str = "empty";

    async fn setup(_: &tenancy::provisioning::Setup<'_>) -> laravel::Result<()> {
        Ok(())
    }
}

#[laravel::test]
async fn a_tenant_skipped_until_its_provisioned_is_looked_at_again_on_resume() -> laravel::Result<()>
{
    let shared = Shared::new();
    let mut all = common::test_tenant_migrations();
    all.add(receipts());
    let app = shared.build(
        common::provisioning_provider()
            .migrations(all)
            .provision_with::<Empty>()
            .coordinate_migrations(&shared.locks),
    );
    app.scope(async || {
        // Neither has been provisioned.
        tenants(&app, ["unready-a", "unready-b"]).await?;
        app.command("tenants:migrate --first unready-a --rollout first")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("unready-a: its provisioning hasn't made it ready");
        app.command("tenants:migrate --rollout skips")
            .await
            .assert_successful();
        app.command("tenants:migrate --rollout skips --status")
            .await
            .assert_output_contains("Rollout skips: waiting for skipped tenants")
            .assert_output_contains("0 of 2 migrated")
            .assert_output_contains("unready-b: skipped");
        assert_eq!((tried("unready-a"), tried("unready-b")), (0, 0));

        let _ = find("unready-a").await?.provision().await?;
        app.command("queue:work --stop-when-empty").await;
        app.command("tenants:migrate --rollout skips --resume")
            .await
            .assert_successful();
        app.command("tenants:migrate --rollout skips --status")
            .await
            .assert_output_contains("Rollout skips: waiting for skipped tenants")
            .assert_output_contains("1 of 2 migrated")
            .assert_output_contains("unready-b: skipped");
        assert_eq!(tried("unready-b"), 0);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_rollout_refuses_what_it_cant_keep() -> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        tenants(&app, ["option-a"]).await?;
        for (options, code) in [
            ("--rollout ../escape", 2),
            ("--rollout Release", 2),
            ("--resume", 2),
            ("--rollout r --resume --pause", 2),
            ("--rollout r --resume --tenant option-a", 2),
            ("--rollout r --retry-failed --first option-a", 2),
            ("--rollout r --seed", 2),
            ("--rollout r --plan", 2),
            ("--rollout r --status", 1),
            ("--rollout r --pause", 1),
            ("--rollout r --resume", 1),
            ("--rollout r --retry-failed", 1),
        ] {
            app.command(&format!("tenants:migrate {options}"))
                .await
                .assert_exit_code(code);
        }
        assert!(!shared.locks.join("rollouts").exists());

        app.command("tenants:migrate --rollout r")
            .await
            .assert_successful();
        // A name is used once.
        app.command("tenants:migrate --rollout r")
            .await
            .assert_exit_code(1);
        assert_eq!(tried("option-a"), 1);

        Ok::<_, laravel::Error>(())
    })
    .await?;

    let app = shared.build(common::provider());
    app.scope(async || {
        app.command("tenants:migrate --rollout s")
            .await
            .assert_exit_code(1);
    })
    .await;

    Ok(())
}

#[laravel::test]
async fn a_running_rollout_never_follows_a_replaced_journal_entry() -> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        tenants(&app, ["chosen-first", "chosen-next", "unselected"]).await?;
        let (started, release) = hold("chosen-first");
        let run = app.command("tenants:migrate --tenant chosen-first --tenant chosen-next --chunk 1 --rollout original");
        let file = shared.file("original");
        // A different, valid plan for the same app must never substitute a different tenant.
        before("unselected", Before::Fail("stop before work"));
        app.command("tenants:migrate --tenant unselected --rollout other").await.assert_exit_code(1);
        let other: serde_json::Value = serde_json::from_slice(&std::fs::read(shared.file("other"))?)?;
        let operator = async {
            begun(started).await;
            let mut journal: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            journal["stages"][1][0] = other["stages"][0][0].clone();
            journal["stages"][1][0]["progress"] = serde_json::json!("waiting");
            std::fs::write(&file, serde_json::to_vec(&journal).unwrap()).unwrap();
            release.send(()).expect("held");
        };
        tokio::join!(run, operator).0.assert_exit_code(1);
        assert_eq!(tried("unselected"),1);
        assert_eq!(tried("chosen-next"),0);
        assert!(!has_receipts("unselected").await?);
        Ok(())
    }).await
}

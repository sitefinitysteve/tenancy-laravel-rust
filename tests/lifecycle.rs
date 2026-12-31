//! `TenantReady`: recorded with the change that makes a tenant ready, delivered at least once from
//! that record, and checked again whenever it runs as the tenant.

mod common;

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use common::{Project, Tenant, names, tenant};
use laravel::db::{self, col, values};
use laravel::event::Event;
use laravel::foundation::ApplicationBuilder;
use laravel::model::create;
use laravel::queue::{Queueable, job};
use laravel::time::ToSpan;
use tenancy::events::{StaleTenantEvent, TenantReady};
use tenancy::provisioning::{Setup, Status};
use tenancy::queue::TenantAware;
use tenancy::testing::prelude::*;
use tenancy::{HasPending as _, MaintenanceMode as _};

const EVENTS: &str = "tenant_lifecycle_events";

/// What the `TenantReady` listener saw, by tenant key, as
/// `source:id:what-run-returned`. Tests in this file run at once, so each uses keys of its own.
static SEEN: Mutex<Option<HashMap<String, Vec<String>>>> = Mutex::new(None);

/// The tenant keys whose listener fails, by how many more times it fails.
static FAILING: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);

/// The tenant keys whose listener hands its record to another delivery while it runs, as one
/// whose lease ran out while it was still running would.
static OUTLIVING: Mutex<Option<Vec<String>>> = Mutex::new(None);

/// The tenant keys whose listener panics.
static PANICKING: Mutex<Option<Vec<String>>> = Mutex::new(None);

fn seen(key: &str) -> Vec<String> {
    SEEN.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .get(key)
        .cloned()
        .unwrap_or_default()
}

fn fail(key: &str, times: u32) {
    FAILING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .insert(key.to_owned(), times);
}

/// Whether the listener for `key` fails this time, counting the failure.
fn fails_now(key: &str) -> bool {
    let mut failing = FAILING.lock().unwrap_or_else(PoisonError::into_inner);
    match failing.get_or_insert_default().get_mut(key) {
        Some(left) if *left > 0 => {
            *left -= 1;
            true
        }
        _ => false,
    }
}

async fn ready(event: Event<TenantReady>) -> laravel::Result<()> {
    let key = event.tenant_key().to_owned();
    let source = if event.was_pending() {
        "pool"
    } else {
        "recipe"
    };
    let panicking = PANICKING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .contains(&key);
    assert!(!panicking, "the welcome mail panicked");
    let outliving = OUTLIVING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .contains(&key);
    if outliving {
        // Another delivery takes the record over, as one would once this one's lease ran out.
        tenancy::central(async {
            db::table(EVENTS)
                .filter(col("operation_id").eq(event.id()))
                .update(values! { attempt_token: "successor" })
                .await
        })
        .await?;
    }
    if fails_now(&key) {
        SEEN.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_default()
            .entry(key)
            .or_default()
            .push(format!("{source}:{}:failed", event.id()));
        return Err(laravel::Error::msg("the welcome mail couldn't be sent"));
    }
    let ran = event
        .run(async {
            create!(Project { name: "welcomed" }).await?;
            Ok(tenancy::key())
        })
        .await;
    let what = match &ran {
        Ok(key) => format!("ran as {key:?}"),
        Err(error) => match error.downcast_ref::<StaleTenantEvent>() {
            Some(_) => "stale".to_owned(),
            None => format!("refused: {error}"),
        },
    };
    SEEN.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .entry(key)
        .or_default()
        .push(format!("{source}:{}:{what}", event.id()));
    // A stale event is done with. Anything else is tried again.
    match ran {
        Err(error) if error.downcast_ref::<StaleTenantEvent>().is_none() => Err(error),
        _ => Ok(()),
    }
}

fn listening(builder: ApplicationBuilder) -> ApplicationBuilder {
    builder.with_events(|events, _| {
        events.listen(ready);
    })
}

/// The test application, with pending tenants, closing tenants and the `sync` queue.
fn create() -> Application {
    common::create_from(listening(common::configure()))
}

/// As [`create`], with jobs kept in the database for a worker.
fn queued() -> Application {
    common::create_from(listening(
        common::configure().with_envs([("QUEUE_CONNECTION", "database")]),
    ))
}

/// A recipe with one step, which writes a project into the tenant.
struct Welcome;

impl tenancy::provisioning::Provision for Welcome {
    const NAME: &'static str = "welcome";

    async fn setup(setup: &Setup<'_>) -> laravel::Result<()> {
        setup
            .step("defaults", || async {
                create!(Project { name: "defaults" }).await.map(drop)
            })
            .await
    }
}

/// The test application with provisioning, and a worker's queue and workflow store.
fn provisioning() -> Application {
    common::create_from(listening(
        common::configure_providing(common::provisioning_provider().provision_with::<Welcome>())
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
            ]),
    ))
}

/// Creates a tenant and starts its provisioning.
async fn sign_up(slug: &str) -> laravel::Result<Tenant> {
    let slug = slug.to_owned();
    db::transaction(async |_| {
        let tenant = create!(Tenant {
            slug: slug.as_str(),
            name: slug.as_str()
        })
        .await?;
        let _ = tenant.provision().await?;

        Ok(tenant)
    })
    .await
}

async fn work(app: &Application) {
    app.command("queue:work --stop-when-empty").await;
}

/// The events recorded about the tenant whose key is `key`, as
/// `(kind, operation, source, delivered)`.
async fn records(key: &str) -> laravel::Result<Vec<(String, String, String, bool)>> {
    let rows = tenancy::central(async {
        db::table(EVENTS)
            .filter(col("tenant_key").eq(key))
            .order_by(col("created_at").asc())
            .into_query()
            .select()
            .await
    })
    .await?;
    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("kind")?,
                row.try_get("operation_id")?,
                row.try_get("source")?,
                row.try_get::<Option<i64>>("delivered_at")?.is_some(),
            ))
        })
        .collect()
}

/// A column of the event recorded about the tenant whose key is `key`.
async fn recorded<T>(key: &str, column: &str) -> laravel::Result<T>
where
    T: laravel::db::Decode,
{
    let rows = tenancy::central(async {
        db::table(EVENTS)
            .filter(col("tenant_key").eq(key))
            .into_query()
            .select()
            .await
    })
    .await?;

    rows.first().expect("an event recorded").try_get(column)
}

async fn count_all() -> laravel::Result<u64> {
    tenancy::central(async { db::table(EVENTS).count().await }).await
}

/// The one pending tenant `tenants:pending-create` made.
async fn pending(app: &Application) -> laravel::Result<Tenant> {
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();

    Ok(tenancy::central(async {
        Tenant::query()
            .filter(Tenant::name.eq("Pending"))
            .first()
            .await
    })
    .await?
    .expect("a pending tenant"))
}

async fn now() -> i64 {
    laravel::now().timestamp().as_second()
}

#[laravel::test(app = create)]
async fn a_handed_out_tenant_gets_one_ready_event_that_runs_as_it(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let pending = pending(&app).await?;

    let given = Tenant::pull_pending().await?.expect("the pending tenant");
    assert_eq!(given.id, pending.id);

    // On the `sync` queue nothing is queued for it: the sweep delivers it.
    let recorded = records(&pending.slug).await?;
    assert_eq!(recorded.len(), 1);
    let (kind, operation, source, delivered) = &recorded[0];
    assert_eq!(
        (kind.as_str(), source.as_str(), *delivered),
        ("ready", "pool", false)
    );
    assert!(seen(&pending.slug).is_empty());

    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();

    assert_eq!(
        seen(&pending.slug),
        [format!("pool:{operation}:ran as Some({:?})", pending.slug)]
    );
    assert!(records(&pending.slug).await?[0].3);
    assert!(given.run(names()).await?.contains(&"welcomed".to_owned()));
    // Nothing was written centrally.
    assert!(names().await?.is_empty());

    Ok(())
}

#[laravel::test(app = queued)]
async fn a_hand_out_queues_its_delivery_only_once_the_claim_commits(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let pending = pending(&app).await?;
    let jobs = || async { tenancy::central(async { db::table("jobs").count().await }).await };
    let before = jobs().await?;

    db::transaction(async |_| {
        Tenant::pull_pending().await?.expect("the pending tenant");
        // Not before the claim commits: a rollback would leave a delivery for nothing.
        assert_eq!(jobs().await?, before);

        Ok(())
    })
    .await?;

    assert_eq!(jobs().await?, before + 1);
    work(&app).await;
    let operation = &records(&pending.slug).await?[0].1;
    assert_eq!(
        seen(&pending.slug),
        [format!("pool:{operation}:ran as Some({:?})", pending.slug)]
    );

    Ok(())
}

#[laravel::test(app = queued)]
async fn a_rolled_back_pool_claim_publishes_nothing(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let pending = pending(&app).await?;
    let jobs = || async { tenancy::central(async { db::table("jobs").count().await }).await };
    let before = jobs().await?;

    let failed: laravel::Result<()> = db::transaction(async |_| {
        Tenant::pull_pending().await?.expect("the pending tenant");
        Err(laravel::Error::msg("the sign-up failed"))
    })
    .await;
    assert!(failed.is_err());
    // A savepoint that rolls back inside a transaction that commits.
    db::transaction(async |_| {
        let failed: laravel::Result<()> = db::transaction(async |_| {
            Tenant::pull_pending().await?.expect("the pending tenant");
            Err(laravel::Error::msg("the sign-up failed"))
        })
        .await;
        assert!(failed.is_err());

        Ok(())
    })
    .await?;

    assert!(records(&pending.slug).await?.is_empty());
    assert_eq!(jobs().await?, before);
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    work(&app).await;
    assert!(seen(&pending.slug).is_empty());
    // It's still in the pool.
    let still = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::id.eq(pending.id))
            .first()
            .await
    })
    .await?
    .expect("the pending tenant");
    assert!(still.is_pending());

    Ok(())
}

#[laravel::test(app = create)]
async fn only_the_winning_sign_up_publishes(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let pending = pending(&app).await?;

    let (first, second) = tokio::join!(Tenant::pull_pending(), Tenant::pull_pending());
    let given = [first?, second?].into_iter().flatten().count();

    assert_eq!(given, 1);
    assert_eq!(records(&pending.slug).await?.len(), 1);

    Ok(())
}

#[laravel::test(app = create)]
async fn clearing_the_pool_never_welcomes_anyone(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 2")
        .await
        .assert_successful();

    app.command("tenants:pending-clear")
        .await
        .assert_successful();

    assert_eq!(count_all().await?, 0);

    Ok(())
}

#[laravel::test(app = provisioning)]
async fn a_finished_recipe_delivers_one_ready_event_from_its_worker(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("life-acme").await?;
    assert!(records("life-acme").await?.is_empty());

    // The worker that makes the tenant ready also delivers its event: no sweep is needed.
    work(&app).await;

    assert_eq!(
        acme.provisioning().await?.map(|p| p.status()),
        Some(Status::Ready)
    );
    let provisioning = acme.provisioning().await?.expect("its provisioning");
    assert_eq!(
        records("life-acme").await?,
        [(
            "ready".to_owned(),
            provisioning.id().to_owned(),
            "recipe".to_owned(),
            true
        )]
    );
    assert_eq!(
        seen("life-acme"),
        [format!(
            "recipe:{}:ran as Some(\"life-acme\")",
            provisioning.id()
        )]
    );
    // Later sweeps and workers don't deliver it again.
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    app.command("provisioning:dispatch")
        .await
        .assert_successful();
    work(&app).await;
    assert_eq!(seen("life-acme").len(), 1);

    Ok(())
}

#[laravel::test(app = provisioning)]
async fn a_ready_event_that_cant_be_recorded_keeps_the_tenant_closed(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("life-taken").await?;
    let provisioning = acme.provisioning().await?.expect("its provisioning");
    // A record already there under the provisioning's ID: the new one can't be written, and
    // the old one mustn't be replaced.
    let now = now().await;
    tenancy::central(async {
        db::table(EVENTS)
            .insert(values! {
                kind: "ready",
                operation_id: provisioning.id(),
                tenant_id: "elsewhere",
                tenant_key: "life-elsewhere",
                location: "elsewhere",
                source: "recipe",
                created_at: now,
                next_attempt_at: now.saturating_add(3600),
                attempts: 0_i64,
            })
            .await
    })
    .await?;

    work(&app).await;

    assert_ne!(
        acme.provisioning().await?.map(|p| p.status()),
        Some(Status::Ready)
    );
    assert!(acme.try_run(names()).await.is_err());
    assert!(records("life-taken").await?.is_empty());
    assert_eq!(records("life-elsewhere").await?.len(), 1);

    Ok(())
}

#[laravel::test(app = provisioning)]
async fn adopting_a_tenant_announces_nothing(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let old = sign_up("life-old").await?;
    work(&app).await;
    // As a tenant made before provisioning was turned on: built, with no provisioning, and no
    // event recorded.
    tenancy::central(async {
        db::table("tenant_provisions").delete().await?;
        db::table(EVENTS).delete().await
    })
    .await?;
    let welcomed = seen("life-old").len();

    app.command("provisioning:adopt --tenant life-old")
        .await
        .assert_successful();
    work(&app).await;
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();

    assert!(old.run(names()).await.is_ok());
    assert_eq!(count_all().await?, 0);
    assert_eq!(seen("life-old").len(), welcomed);

    Ok(())
}

#[laravel::test(app = provisioning)]
async fn a_failing_listener_is_retried_apart_from_on_ready(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    fail("life-retried", 2);
    let acme = sign_up("life-retried").await?;

    work(&app).await;

    // The tenant is open, and the welcome waits for the sweep.
    assert_eq!(
        acme.provisioning().await?.map(|p| p.status()),
        Some(Status::Ready)
    );
    let id = acme
        .provisioning()
        .await?
        .expect("its provisioning")
        .id()
        .to_owned();
    assert_eq!(seen("life-retried"), [format!("recipe:{id}:failed")]);
    assert_eq!(recorded::<i64>("life-retried", "attempts").await?, 1);
    let first = recorded::<i64>("life-retried", "next_attempt_at").await? - now().await;
    assert!((9..=10).contains(&first), "{first}");

    let (logs, _guard) = common::capture_logs()?;
    // Not due yet.
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    assert_eq!(seen("life-retried").len(), 1);

    app.travel(11.seconds());
    app.command("tenants:dispatch-events")
        .await
        .assert_exit_code(1);
    let second = recorded::<i64>("life-retried", "next_attempt_at").await? - now().await;
    assert!((19..=20).contains(&second), "{second}");

    app.travel(21.seconds());
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    assert_eq!(
        seen("life-retried"),
        [
            format!("recipe:{id}:failed"),
            format!("recipe:{id}:failed"),
            format!("recipe:{id}:ran as Some(\"life-retried\")"),
        ]
    );
    assert!(records("life-retried").await?[0].3);

    let logs = std::fs::read_to_string(logs.path())?;
    let deliveries: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("tenancy::lifecycle") && line.contains(&id))
        .collect();
    assert_eq!(deliveries.len(), 2, "{logs}");
    assert!(deliveries[0].contains("attempts=2") && deliveries[0].contains("outcome=Failed"));
    assert!(deliveries[1].contains("attempts=3") && deliveries[1].contains("outcome=Delivered"));
    assert!(
        deliveries
            .iter()
            .all(|line| line.contains("life-retried") && !line.contains("://"))
    );

    Ok(())
}

#[laravel::test(app = create)]
async fn a_listener_that_always_fails_waits_an_hour_at_most(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let pending = pending(&app).await?;
    fail(&pending.slug, u32::MAX);
    Tenant::pull_pending().await?.expect("the pending tenant");
    tenancy::central(async {
        db::table(EVENTS)
            .filter(col("tenant_key").eq(pending.slug.as_str()))
            .update(values! { attempts: 40_i64 })
            .await
    })
    .await?;

    app.command("tenants:dispatch-events")
        .await
        .assert_exit_code(1);

    let wait = recorded::<i64>(&pending.slug, "next_attempt_at").await? - now().await;
    assert!((3599..=3600).contains(&wait), "{wait}");
    assert_eq!(recorded::<i64>(&pending.slug, "attempts").await?, 41);
    // It's never given up on.
    app.travel(3601.seconds());
    app.command("tenants:dispatch-events")
        .await
        .assert_exit_code(1);
    assert_eq!(recorded::<i64>(&pending.slug, "attempts").await?, 42);

    Ok(())
}

#[laravel::test(app = create)]
async fn a_delivery_that_outlives_its_lease_leaves_the_record_to_its_successor(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let pending = pending(&app).await?;
    OUTLIVING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .push(pending.slug.clone());
    Tenant::pull_pending().await?.expect("the pending tenant");

    let operation = recorded::<String>(&pending.slug, "operation_id").await?;
    let (logs, _guard) = common::capture_logs()?;
    app.command("tenants:dispatch-events")
        .await
        .assert_successful()
        .assert_error_output_contains("Delivered 0 tenant event(s).");

    let logs = std::fs::read_to_string(logs.path())?;
    assert!(
        logs.lines().any(|line| line.contains("tenancy::lifecycle")
            && line.contains(&operation)
            && line.contains(&pending.slug)
            && line.contains("outcome=TakenOver")),
        "{logs}"
    );

    // The listener ran, but the record is the successor's to settle, and this sweep doesn't
    // count it as delivered.
    assert_eq!(seen(&pending.slug).len(), 1);
    assert!(!records(&pending.slug).await?[0].3);
    assert_eq!(
        recorded::<Option<String>>(&pending.slug, "attempt_token").await?,
        Some("successor".to_owned())
    );

    Ok(())
}

#[laravel::test(app = create)]
async fn a_held_event_is_delivered_once_its_lease_runs_out(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let pending = pending(&app).await?;
    Tenant::pull_pending().await?.expect("the pending tenant");
    // Taken by a delivery whose process then stopped.
    let now = now().await;
    tenancy::central(async {
        db::table(EVENTS)
            .filter(col("tenant_key").eq(pending.slug.as_str()))
            .update(values! {
                attempt_token: "stopped",
                attempts: 1_i64,
                lease_until: now.saturating_add(60),
                next_attempt_at: now.saturating_add(60),
            })
            .await
    })
    .await?;

    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    assert!(seen(&pending.slug).is_empty());

    app.travel(61.seconds());
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    assert_eq!(seen(&pending.slug).len(), 1);
    assert!(records(&pending.slug).await?[0].3);

    Ok(())
}

#[laravel::test(app = create)]
async fn a_ready_event_runs_only_as_the_tenant_it_is_about(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();

    // Renamed before it's delivered.
    let renamed = pending(&app).await?;
    fail(&renamed.slug, 1);
    let mut given = Tenant::pull_pending().await?.expect("the pending tenant");
    app.command("tenants:dispatch-events")
        .await
        .assert_exit_code(1);
    given.rename("life-renamed").await?;
    app.travel(11.seconds());
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    assert!(
        seen(&renamed.slug)
            .last()
            .is_some_and(|line| line.ends_with(":stale"))
    );

    // Moved to another database before it's delivered.
    let moved = pending(&app).await?;
    fail(&moved.slug, 1);
    Tenant::pull_pending().await?.expect("the pending tenant");
    app.command("tenants:dispatch-events")
        .await
        .assert_exit_code(1);
    tenancy::central(async {
        Tenant::query()
            .filter(Tenant::id.eq(moved.id))
            .update()
            .database(Some("life_moved".to_owned()))
            .await
    })
    .await?;
    app.travel(11.seconds());
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    assert!(
        seen(&moved.slug)
            .last()
            .is_some_and(|line| line.ends_with(":stale"))
    );

    // Pending again before it's delivered.
    let again = pending(&app).await?;
    fail(&again.slug, 1);
    Tenant::pull_pending().await?.expect("the pending tenant");
    app.command("tenants:dispatch-events")
        .await
        .assert_exit_code(1);
    tenancy::central(async {
        Tenant::query()
            .filter(Tenant::id.eq(again.id))
            .update()
            .name("Pending")
            .await
    })
    .await?;
    app.travel(11.seconds());
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    assert!(
        seen(&again.slug)
            .last()
            .is_some_and(|line| line.ends_with(":stale"))
    );

    // Deleted before it's delivered: still delivered, centrally, and refused.
    let deleted = pending(&app).await?;
    fail(&deleted.slug, 1);
    let given = Tenant::pull_pending().await?.expect("the pending tenant");
    app.command("tenants:dispatch-events")
        .await
        .assert_exit_code(1);
    tenancy::central(async {
        Tenant::query()
            .filter(Tenant::id.eq(given.id))
            .delete()
            .await
    })
    .await?;
    app.travel(11.seconds());
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    assert!(
        seen(&deleted.slug)
            .last()
            .is_some_and(|line| line.ends_with(":stale"))
    );
    assert!(records(&deleted.slug).await?[0].3);

    // Down for maintenance: refused, but not stale, so it's tried again.
    let down = pending(&app).await?;
    fail(&down.slug, 1);
    let mut given = Tenant::pull_pending().await?.expect("the pending tenant");
    app.command("tenants:dispatch-events")
        .await
        .assert_exit_code(1);
    given.put_down_for_maintenance().await?;
    app.travel(11.seconds());
    app.command("tenants:dispatch-events")
        .await
        .assert_exit_code(1);
    assert!(
        seen(&down.slug)
            .last()
            .is_some_and(|line| line.contains(":refused: "))
    );
    assert!(!records(&down.slug).await?[0].3);

    // None of them wrote anything centrally.
    assert!(names().await?.is_empty());

    Ok(())
}

fn checked_every_time() -> Application {
    common::create_from(listening(
        common::configure().with_envs([("TENANCY_CHECK_INTERVAL", "0")]),
    ))
}

#[laravel::test(app = checked_every_time)]
async fn a_missing_lifecycle_table_names_the_migration_on_entry(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("life-missing").await?;
    // Warm: entered once with the table there.
    acme.run(names()).await?;

    tenancy::central(async {
        db::manager()
            .default_connection()?
            .query("DROP TABLE tenant_lifecycle_events")
            .statement()
            .await
    })
    .await?;

    let error = acme
        .try_run(names())
        .await
        .expect_err("no entry without the table");
    let message = error.to_string();
    assert!(message.contains("tenant_lifecycle_events"), "{message}");
    assert!(
        message.contains("create_tenant_lifecycle_tables"),
        "{message}"
    );
    assert!(
        message.contains("tenancy::lifecycle::tables!();"),
        "{message}"
    );
    // Not a missing tenant: it's there.
    let response = app.get("/whoami").for_tenant(&acme).await;
    assert_ne!(response.status(), 404);
    assert!(response.status().is_server_error());
    for command in ["tenants:dispatch-events", "tenants:prune"] {
        app.command(command)
            .await
            .assert_failed()
            .assert_error_output_contains("create_tenant_lifecycle_tables");
    }
    let check = app.command("tenants:check --json").await;
    assert!(
        check.output().contains("lifecycle-tables"),
        "{}",
        check.output()
    );

    Ok(())
}

#[laravel::test(app = checked_every_time)]
async fn a_lifecycle_table_missing_a_column_is_refused_too(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("life-column").await?;
    tenancy::central(async {
        let central = db::manager().default_connection()?;
        central
            .query("DROP TABLE tenant_lifecycle_events")
            .statement()
            .await?;
        central
            .query(
                "CREATE TABLE tenant_lifecycle_events (kind varchar(16), operation_id varchar(26))",
            )
            .statement()
            .await
    })
    .await?;

    let error = acme
        .try_run(names())
        .await
        .expect_err("no entry without the columns");
    assert!(
        error.to_string().contains("create_tenant_lifecycle_tables"),
        "{error}"
    );

    Ok(())
}

/// An upgraded application boots with pending and closing tenants (and so teardowns) turned
/// on before the lifecycle tables exist, so `migrate` can still run and create them.
#[laravel::test(app = common::create)]
async fn an_application_with_lifecycle_options_migrates_before_its_lifecycle_tables_exist(
    app: Application,
) -> laravel::Result<()> {
    let before = tenancy::central(async { db::table(EVENTS).count().await }).await;
    assert!(before.is_err(), "the lifecycle tables aren't there yet");

    app.command("migrate --force").await.assert_successful();

    assert_eq!(
        tenancy::central(async { db::table(EVENTS).count().await }).await?,
        0
    );
    let acme = tenant("life-upgraded").await?;
    assert!(acme.run(names()).await?.is_empty());
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    app.command("tenants:prune").await.assert_successful();

    Ok(())
}

fn without_lifecycle_options() -> Application {
    common::create_from(common::configure_providing(
        tenancy::TenancyServiceProvider::<Tenant>::new()
            .maintenance_mode()
            .migrations(common::test_tenant_migrations()),
    ))
}

#[laravel::test(app = without_lifecycle_options)]
async fn an_application_without_lifecycle_options_needs_no_lifecycle_tables(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenancy::central(async {
        db::manager()
            .default_connection()?
            .query("DROP TABLE tenant_lifecycle_events")
            .statement()
            .await
    })
    .await?;

    let acme = tenant("life-plain").await?;

    assert!(acme.run(names()).await?.is_empty());
    app.command("tenants:dispatch-events")
        .await
        .assert_exit_code(1);

    Ok(())
}

/// What each link of a chain did, in order, as `step:tenant`.
static LINKS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn links(key: &str) -> Vec<String> {
    LINKS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|line| line.ends_with(&format!(":{key}")))
        .cloned()
        .collect()
}

/// One link of a chain: writes its step into the tenant, and, for the step named in `delete`,
/// deletes the tenant's row, or fails for the step named in `fail`.
#[derive(Queueable)]
struct Link {
    step: String,
    delete: bool,
    replace: bool,
    fail: bool,
}

#[job(tries = 1)]
impl Link {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let key = tenancy::key().expect("runs as the tenant");
        create!(Project {
            name: self.step.as_str()
        })
        .await?;
        LINKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(format!("{}:{key}", self.step));
        if self.delete || self.replace {
            tenancy::central(async {
                Tenant::query()
                    .filter(Tenant::slug.eq(key.as_str()))
                    .delete()
                    .await
            })
            .await?;
        }
        if self.replace {
            // Another tenant is given the key, as a new sign-up could be.
            tenancy::central(async {
                create!(Tenant {
                    slug: key.as_str(),
                    name: "Successor"
                })
                .await
            })
            .await?;
        }
        if self.fail {
            return Err(laravel::Error::msg("the link failed"));
        }

        Ok(())
    }
}

fn link(step: &str) -> Link {
    Link {
        step: step.to_owned(),
        delete: false,
        replace: false,
        fail: false,
    }
}

/// What the second link of each tenant's chain does, by tenant key: `delete` or `fail`.
static CHAINS: Mutex<Option<HashMap<String, &'static str>>> = Mutex::new(None);

/// Starts a chain of three links as the tenant, from its ready event. The second link deletes
/// the tenant or fails as [`CHAINS`] says, and a failed chain records, as the tenant it was
/// started for, that it was caught.
async fn chained(event: Event<TenantReady>) -> laravel::Result<()> {
    let key = event.tenant_key().to_owned();
    let mode = CHAINS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .get(&key)
        .copied();
    event
        .run(async {
            let mut second = link("two");
            second.delete = mode == Some("delete");
            second.replace = matches!(mode, Some("replace" | "replace-fail"));
            second.fail = matches!(mode, Some("fail" | "replace-fail"));
            laravel::queue::chain((link("one"), second, link("three")))
                .catch(Caught)
                .await
                .map(drop)
        })
        .await
}

/// Records, as the tenant the chain was started for, that the chain failed.
#[derive(Queueable)]
struct Caught;

#[laravel::queue::callback]
impl Caught {
    async fn catch(self, _error: &laravel::Error) -> laravel::Result<()> {
        // Called outside the jobs' middleware, so it enters the tenant itself.
        tenancy::queue::as_tenant(async { create!(Project { name: "caught" }).await.map(drop) })
            .await
    }
}

fn chaining() -> Application {
    common::create_from(
        common::configure()
            .with_envs([("QUEUE_CONNECTION", "database")])
            .with_events(|events, _| {
                events.listen(chained);
            }),
    )
}

/// Hands out a pending tenant, whose chain's second link does `mode`.
async fn hand_out(app: &Application, mode: Option<&'static str>) -> laravel::Result<Tenant> {
    let pending = pending(app).await?;
    if let Some(mode) = mode {
        CHAINS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_default()
            .insert(pending.slug.clone(), mode);
    }
    let given = Tenant::pull_pending().await?.expect("the pending tenant");
    assert_eq!(given.id, pending.id);

    Ok(given)
}

async fn failed_jobs() -> laravel::Result<u64> {
    tenancy::central(async { db::table("failed_jobs").count().await }).await
}

#[laravel::test(app = chaining)]
async fn a_ready_listener_can_start_three_jobs_in_order_on_the_central_queue(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let given = hand_out(&app, None).await?;
    let key = given.slug.clone();

    work(&app).await;

    assert_eq!(
        links(&key),
        [
            format!("one:{key}"),
            format!("two:{key}"),
            format!("three:{key}")
        ]
    );
    assert_eq!(given.run(names()).await?, ["one", "two", "three"]);
    // The jobs were kept centrally, and nothing was written there.
    assert!(names().await?.is_empty());
    assert_eq!(failed_jobs().await?, 0);
    let left = tenancy::central(async { db::table("jobs").count().await }).await?;
    assert_eq!(left, 0);

    Ok(())
}

#[laravel::test(app = chaining)]
async fn a_chain_stops_when_its_tenant_is_gone_between_links(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let given = hand_out(&app, Some("delete")).await?;
    let key = given.slug.clone();
    let other = tenant("life-chain-other").await?;

    work(&app).await;

    // The link after the deletion was refused, so the chain went no further.
    assert_eq!(links(&key), [format!("one:{key}"), format!("two:{key}")]);
    assert_eq!(failed_jobs().await?, 1);
    assert!(names().await?.is_empty());
    assert!(other.run(names()).await?.is_empty());

    Ok(())
}

#[laravel::test(app = chaining)]
async fn a_failed_chain_runs_its_callback_as_the_tenant_it_was_started_for(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let given = hand_out(&app, Some("fail")).await?;
    let key = given.slug.clone();
    let other = tenant("life-chain-bystander").await?;

    work(&app).await;

    assert_eq!(links(&key), [format!("one:{key}"), format!("two:{key}")]);
    assert_eq!(given.run(names()).await?, ["one", "two", "caught"]);
    assert_eq!(failed_jobs().await?, 1);
    assert!(names().await?.is_empty());
    assert!(other.run(names()).await?.is_empty());

    Ok(())
}

#[laravel::test(app = provisioning)]
async fn provisioning_dispatch_names_a_missing_lifecycle_table_even_with_nothing_due(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenancy::central(async {
        db::manager()
            .default_connection()?
            .query("DROP TABLE tenant_lifecycle_events")
            .statement()
            .await
    })
    .await?;

    app.command("provisioning:dispatch")
        .await
        .assert_failed()
        .assert_error_output_contains("create_tenant_lifecycle_tables");

    Ok(())
}

/// What the queued `TenantReady` listener did, by tenant key.
static LATER: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[laravel::event::listener(queued)]
async fn welcome_later(event: Event<TenantReady>) -> laravel::Result<()> {
    let ran = event
        .run(async {
            create!(Project {
                name: "welcomed later"
            })
            .await?;
            Ok(tenancy::key())
        })
        .await?;
    LATER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(format!("{}:{ran:?}", event.tenant_key()));

    Ok(())
}

fn queued_listener() -> Application {
    common::create_from(
        common::configure()
            .with_envs([("QUEUE_CONNECTION", "database")])
            .with_events(|events, _| {
                events.listen(welcome_later);
            }),
    )
}

/// Edits every queued job's payload that holds `from`, as a forged or damaged job would be.
async fn tamper(from: &str, to: &str) -> laravel::Result<()> {
    let jobs = tenancy::central(async {
        db::table("jobs")
            .select(["id", "payload"])
            .get::<(i64, String)>()
            .await
    })
    .await?;
    let mut tampered = 0;
    for (id, payload) in jobs {
        if payload.contains(from) {
            tenancy::central(async {
                db::table("jobs")
                    .filter(col("id").eq(id))
                    .update(values! { payload: payload.replace(from, to) })
                    .await
            })
            .await?;
            tampered += 1;
        }
    }
    assert!(tampered > 0, "no job holds {from}");

    Ok(())
}

#[laravel::test(app = queued_listener)]
async fn a_queued_ready_listener_runs_as_its_tenant_and_a_forged_one_never_runs(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let first = pending(&app).await?;
    let given = Tenant::pull_pending().await?.expect("the pending tenant");
    work(&app).await;

    assert_eq!(
        LATER
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|line| line.starts_with(&format!("{}:", first.slug)))
            .cloned()
            .collect::<Vec<_>>(),
        [format!("{}:Some({:?})", first.slug, first.slug)]
    );
    assert_eq!(given.run(names()).await?, ["welcomed later"]);

    // A hand-out whose queued copy claims to be about a database build instead.
    let second = pending(&app).await?;
    let given = Tenant::pull_pending().await?.expect("the pending tenant");
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    tamper(r#"{"kind":"handed_out"}"#, r#"{"kind":"ordinary"}"#).await?;
    work(&app).await;

    assert!(
        !LATER
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|line| line.starts_with(&format!("{}:", second.slug)))
    );
    assert!(given.run(names()).await?.is_empty());
    assert!(names().await?.is_empty());
    let failures =
        tenancy::central(async { db::table("failed_jobs").pluck::<String>("error").await }).await?;
    assert!(
        failures
            .iter()
            .any(|error| error.contains("forged or damaged")),
        "{failures:?}"
    );

    Ok(())
}

#[laravel::test(app = chaining)]
async fn a_chain_stops_when_another_tenant_takes_its_key_between_links(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let given = hand_out(&app, Some("replace")).await?;
    let key = given.slug.clone();

    work(&app).await;

    assert_eq!(links(&key), [format!("one:{key}"), format!("two:{key}")]);
    assert_eq!(failed_jobs().await?, 1);
    assert!(names().await?.is_empty());

    Ok(())
}

#[laravel::test(app = chaining)]
async fn a_failed_chains_callback_never_runs_as_a_tenant_that_took_its_key(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let given = hand_out(&app, Some("replace-fail")).await?;
    let key = given.slug.clone();

    work(&app).await;

    assert_eq!(links(&key), [format!("one:{key}"), format!("two:{key}")]);
    // The callback was refused: nothing was caught anywhere, centrally included.
    assert!(names().await?.is_empty());
    let successor = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::slug.eq(key.as_str()))
            .first()
            .await
    })
    .await?
    .expect("the successor");
    assert_ne!(successor.id, given.id);

    Ok(())
}

/// What the context-checking listeners saw, as `tenant:where:value`.
static CONTEXTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn saw_context(key: &str, place: &str) {
    let value = laravel::context::get_hidden::<String>("customer");
    CONTEXTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(format!("{key}:{place}:{value:?}"));
}

/// Looks for a value an earlier listener left, centrally and as the tenant, then leaves its own
/// tenant's customer in its context, as a listener might for the jobs it dispatches.
async fn leave_and_look(event: Event<TenantReady>) -> laravel::Result<()> {
    let key = event.tenant_key().to_owned();
    saw_context(&key, "central");
    event
        .run(async {
            saw_context(&key, "run");
            Ok(())
        })
        .await?;
    laravel::context::add_hidden("customer", format!("customer of {key}"));

    Ok(())
}

#[laravel::event::listener(queued)]
async fn look_later(event: Event<TenantReady>) -> laravel::Result<()> {
    saw_context(event.tenant_key(), "queued");

    Ok(())
}

fn looking_at_contexts() -> Application {
    common::create_from(
        common::configure()
            .with_envs([("QUEUE_CONNECTION", "database")])
            .with_events(|events, _| {
                events.listen(leave_and_look).listen(look_later);
            }),
    )
}

#[laravel::test(app = looking_at_contexts)]
async fn nothing_one_tenants_listener_leaves_in_its_context_reaches_the_next(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    laravel::context::add_hidden("customer", "the sign-up's customer");
    app.command("tenants:pending-create --count 2")
        .await
        .assert_successful();
    let first = Tenant::pull_pending().await?.expect("a pending tenant");
    let second = Tenant::pull_pending().await?.expect("a pending tenant");
    // The wakeups queued for them carry nothing of the sign-up's context.
    let payloads: Vec<String> =
        tenancy::central(async { db::table("jobs").pluck("payload").await }).await?;
    assert!(!payloads.is_empty());
    assert!(
        payloads
            .iter()
            .all(|payload| !payload.contains("sign-up's customer"))
    );
    // Both delivered by one sweep, one after the other.
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    work(&app).await;

    let seen = CONTEXTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    for tenant in [&first, &second] {
        for place in ["central", "run", "queued"] {
            let line = seen
                .iter()
                .find(|line| line.starts_with(&format!("{}:{place}:", tenant.slug)))
                .unwrap_or_else(|| panic!("{} {place}: {seen:?}", tenant.slug));
            // A queued copy may carry its own tenant's customer, and nobody else's.
            let own = format!(
                "{}:{place}:Some(\"customer of {}\")",
                tenant.slug, tenant.slug
            );
            assert!(
                line.ends_with(":None") || (place == "queued" && *line == own),
                "{line}"
            );
        }
    }

    Ok(())
}

fn short_of_room() -> Application {
    common::create_from(common::configure().with_envs([
        ("QUEUE_CONNECTION", "database"),
        ("TENANCY_MAX_OPEN_TENANTS", "1"),
        ("TENANCY_OPEN_TENANT_WAIT", "30"),
    ]))
}

#[laravel::test(app = short_of_room)]
async fn a_job_whose_tenant_is_deleted_while_it_waits_for_room_never_runs(
    app: Application,
) -> laravel::Result<()> {
    wait_for_room(&app, false).await
}

#[laravel::test(app = short_of_room)]
async fn a_job_whose_tenant_moves_while_it_waits_for_room_never_runs(
    app: Application,
) -> laravel::Result<()> {
    wait_for_room(&app, true).await
}

/// Starts a job for acme while globex holds the only pool, and deletes or moves acme, its
/// database left behind, before the pool comes free. The job must not run.
async fn wait_for_room(app: &Application, moved: bool) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("life-room-acme").await?;
    let globex = tenant("life-room-globex").await?;
    acme.run(async { common::RecordTenant.dispatch().await.map(drop) })
        .await?;

    let (held, holding) = tokio::sync::oneshot::channel();
    let busy = {
        let globex = globex.clone();
        let acme_id = acme.id;
        laravel::task::spawn(async move {
            globex
                .run(async move {
                    let _ = held.send(());
                    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                    tenancy::central(async {
                        let acme = Tenant::query().filter(Tenant::id.eq(acme_id));
                        if moved {
                            acme.update()
                                .database(Some("life_room_moved".to_owned()))
                                .await
                        } else {
                            acme.delete().await
                        }
                    })
                    .await?;
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    Ok::<_, laravel::Error>(())
                })
                .await
        })
    };
    holding.await.expect("globex is at work");
    work(app).await;
    busy.await.expect("no panic")?;

    assert_eq!(failed_jobs().await?, 1);
    assert!(names().await?.is_empty());
    assert!(
        globex
            .run(names())
            .await?
            .iter()
            .all(|name| name != "ran as life-room-acme")
    );

    Ok(())
}

// An application that upgraded with pending tenants but hasn't migrated yet.
#[laravel::test(app = checked_every_time)]
async fn a_missing_lifecycle_table_isnt_taken_for_an_empty_pool(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let pending = pending(&app).await?;
    tenancy::central(async {
        db::manager()
            .default_connection()?
            .query("DROP TABLE tenant_lifecycle_events")
            .statement()
            .await
    })
    .await?;

    let error = Tenant::pull_pending()
        .await
        .expect_err("not `None`, which would send the sign-up to make a tenant of its own");
    assert!(
        error.to_string().contains("create_tenant_lifecycle_tables"),
        "{error}"
    );
    let still = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::id.eq(pending.id))
            .first()
            .await
    })
    .await?
    .expect("the pending tenant");
    assert!(still.is_pending());

    Ok(())
}

#[laravel::test(app = create)]
async fn two_sweeps_at_once_deliver_an_event_once(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let pending = pending(&app).await?;
    Tenant::pull_pending().await?.expect("the pending tenant");

    let (first, second) = tokio::join!(
        app.command("tenants:dispatch-events"),
        app.command("tenants:dispatch-events")
    );
    first.assert_successful();
    second.assert_successful();

    assert_eq!(seen(&pending.slug).len(), 1);
    assert!(records(&pending.slug).await?[0].3);

    Ok(())
}

fn shared_pool_database() -> Application {
    common::create_from(listening(common::configure()))
}

#[laravel::test(app = shared_pool_database)]
async fn a_pending_tenant_whose_database_another_tenant_names_is_never_handed_out(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let pending = create!(Tenant {
        slug: "life-pool-named",
        name: "Pending",
        database: Some("life_pool_shared".to_owned())
    })
    .await?;
    pending.create_database().await?;
    // Its pool is warm, and checked a moment ago.
    pending.run(names()).await?;
    // Another tenant's row names the same database, as a mistake or an edited row would.
    create!(Tenant {
        slug: "life-pool-other",
        name: "Other",
        database: Some("life_pool_shared".to_owned())
    })
    .await?;

    assert!(Tenant::pull_pending().await?.is_none());

    let still = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::id.eq(pending.id))
            .first()
            .await
    })
    .await?
    .expect("the pending tenant");
    assert!(still.is_pending());
    assert!(records("life-pool-named").await?.is_empty());

    Ok(())
}

#[laravel::test(app = create)]
async fn a_panicking_listener_fails_its_own_delivery_and_the_sweep_goes_on(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // Handed out first, so the sweep reaches it first.
    let panicking = pending(&app).await?;
    PANICKING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .push(panicking.slug.clone());
    Tenant::pull_pending().await?.expect("the pending tenant");
    let fine = pending(&app).await?;
    Tenant::pull_pending().await?.expect("the pending tenant");

    app.command("tenants:dispatch-events")
        .await
        .assert_exit_code(1);

    // The other tenant's event was delivered in the same sweep.
    assert_eq!(seen(&fine.slug).len(), 1);
    assert!(records(&fine.slug).await?[0].3);
    // The panicking one waits out its first backoff, not a lease.
    assert!(!records(&panicking.slug).await?[0].3);
    let next: i64 = tenancy::central(async {
        db::table(EVENTS)
            .filter(col("tenant_key").eq(panicking.slug.as_str()))
            .value("next_attempt_at")
            .await
    })
    .await?
    .expect("its record");
    assert!(next <= now().await + 10, "{next}");

    Ok(())
}

#[laravel::test(app = queued_listener)]
async fn a_queued_ready_listener_still_runs_after_its_record_is_pruned(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let first = pending(&app).await?;
    let given = Tenant::pull_pending().await?.expect("the pending tenant");
    // Delivered, which queues the listener, and its record pruned a week later, before a
    // worker gets to the listener.
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    app.travel(8.days());
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    assert!(records(&first.slug).await?.is_empty());

    work(&app).await;

    assert_eq!(given.run(names()).await?, ["welcomed later"]);

    Ok(())
}

#[laravel::test(app = create)]
async fn a_delivery_that_fails_after_another_took_it_over_leaves_the_outcome_to_it(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let pending = pending(&app).await?;
    OUTLIVING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .push(pending.slug.clone());
    fail(&pending.slug, 1);
    Tenant::pull_pending().await?.expect("the pending tenant");

    // Not counted as a failure of this sweep, and the record is left as the successor holds it.
    app.command("tenants:dispatch-events")
        .await
        .assert_successful()
        .assert_error_output_contains("Delivered 0 tenant event(s).");
    let token: Option<String> = tenancy::central(async {
        db::table(EVENTS)
            .filter(col("tenant_key").eq(pending.slug.as_str()))
            .value("attempt_token")
            .await
    })
    .await?
    .expect("its record");
    assert_eq!(token.as_deref(), Some("successor"));

    Ok(())
}

#[laravel::test(app = create)]
async fn a_delivery_whose_outcome_cant_be_recorded_is_delivered_again_with_the_same_id(
    app: Application,
) -> laravel::Result<()> {
    // The trigger that refuses the record is SQLite's.
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let pending = pending(&app).await?;
    Tenant::pull_pending().await?.expect("the pending tenant");
    let refuse = |sql: &'static str| async move {
        tenancy::central(async {
            db::manager()
                .default_connection()?
                .query(sql)
                .statement()
                .await
        })
        .await
    };
    refuse(
        "CREATE TRIGGER refuse_delivered BEFORE UPDATE OF delivered_at ON tenant_lifecycle_events \
         WHEN NEW.delivered_at IS NOT NULL BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .await?;

    app.command("tenants:dispatch-events")
        .await
        .assert_exit_code(1);
    assert_eq!(seen(&pending.slug).len(), 1);
    assert!(!records(&pending.slug).await?[0].3);

    // Held until its lease runs out, then delivered again under the same ID.
    refuse("DROP TRIGGER refuse_delivered").await?;
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    assert_eq!(seen(&pending.slug).len(), 1);
    app.travel(61.seconds());
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();
    let seen = seen(&pending.slug);
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], seen[1]);
    assert!(records(&pending.slug).await?[0].3);

    Ok(())
}

#[laravel::test(app = queued)]
async fn a_wakeup_that_cant_be_queued_leaves_the_event_to_the_sweep(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let pending = pending(&app).await?;
    let rename = |sql: &'static str| async move {
        tenancy::central(async {
            db::manager()
                .default_connection()?
                .query(sql)
                .statement()
                .await
        })
        .await
    };
    // The queue's table is out of reach as the claim commits.
    rename("ALTER TABLE jobs RENAME TO jobs_away").await?;
    let given = Tenant::pull_pending().await;
    rename("ALTER TABLE jobs_away RENAME TO jobs").await?;
    let given = given?.expect("the hand-out, whether or not its wakeup was queued");
    assert_eq!(given.id, pending.id);
    assert!(!records(&pending.slug).await?[0].3);

    app.command("tenants:dispatch-events")
        .await
        .assert_successful();

    assert_eq!(seen(&pending.slug).len(), 1);
    assert!(records(&pending.slug).await?[0].3);

    Ok(())
}

#[laravel::test]
async fn unready_work_is_reported_as_skipped_even_with_stop_on_failure() -> laravel::Result<()> {
    use tenancy::events::{CommandOutcome, TenantCommandFinished};
    let app = common::create_from(
        common::configure_providing(
            common::provisioning_provider()
                .provision_with::<Welcome>()
                .tenant_command::<common::projects_report>(),
        )
        .with_envs([
            ("QUEUE_CONNECTION", "database"),
            ("WORKFLOW_STORE", "database"),
        ]),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        for key in ["unready-a", "unready-b"] {
            create!(Tenant {
                slug: key,
                name: key
            })
            .await?;
        }
        let fake = laravel::event::fake();
        app.command("tenants:run projects:report --stop-on-failure")
            .await
            .assert_successful();
        let events = fake.dispatched::<TenantCommandFinished>();
        assert_eq!(events.len(), 2);
        assert!(
            events
                .iter()
                .all(|event| event.outcome == CommandOutcome::Skipped)
        );
        Ok(())
    })
    .await
}

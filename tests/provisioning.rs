//! Setting new tenants up in the background, with no work running as a tenant until it's ready.

mod common;

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

use common::{Account, Member, Project, Tenant, names};
use laravel::db::{self, col, values};
use laravel::model::{create, update};
use laravel::queue::{Queueable, job};
use laravel::time::ToSpan;
use tenancy::provisioning::{Provisioned, Setup, Status};
use tenancy::testing::prelude::*;
use tenancy::{HasPending as _, Synced};

laravel::db::migrations!(fn later_tenant_migrations = "tests/database/provisioning_later");

/// How many times each `key:step` ran.
static RAN: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);
/// The tenant keys whose `administrator` step fails.
static FAILING: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// The tenant keys whose `on_ready` fails.
static FAILING_READY: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// The synced members each tenant's `administrator` step found in the tenant.
static SEEN: Mutex<Option<HashMap<String, Vec<String>>>> = Mutex::new(None);

fn seen(key: &str) -> Option<Vec<String>> {
    SEEN.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .get(key)
        .cloned()
}

fn ran(key: &str, step: &str) -> u32 {
    RAN.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .get(&format!("{key}:{step}"))
        .copied()
        .unwrap_or_default()
}

fn count(key: &str, step: &str) {
    *RAN.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .entry(format!("{key}:{step}"))
        .or_default() += 1;
}

fn set(flags: &Mutex<Option<HashSet<String>>>, key: &str, on: bool) {
    let mut flags = flags.lock().unwrap_or_else(PoisonError::into_inner);
    let flags = flags.get_or_insert_default();
    if on {
        flags.insert(key.to_owned());
    } else {
        flags.remove(key);
    }
}

fn is_set(flags: &Mutex<Option<HashSet<String>>>, key: &str) -> bool {
    flags
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .contains(key)
}

/// The test recipe: two steps that each write a project into the tenant's database, and an
/// `on_ready` that writes a third.
struct Onboard;

impl tenancy::provisioning::Provision for Onboard {
    const NAME: &'static str = "onboard";

    async fn setup(setup: &Setup<'_>) -> laravel::Result<()> {
        let key = setup.tenant_key().to_owned();
        let first = key.clone();
        setup
            .step("defaults", move || async move {
                count(&first, "defaults");
                create!(Project { name: "defaults" }).await?;
                crash_at("defaults");

                Ok(())
            })
            .await?;
        setup
            .step("administrator", move || async move {
                count(&key, "administrator");
                let members = Member::query().get().await?;
                SEEN.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get_or_insert_default()
                    .insert(
                        key.clone(),
                        members.into_iter().map(|member| member.name).collect(),
                    );
                if is_set(&FAILING, &key) {
                    return Err(laravel::Error::msg("the administrator couldn't be created"));
                }
                create!(Project {
                    name: "administrator"
                })
                .await
                .map(drop)
            })
            .tries(1)
            .await?;

        Ok(())
    }

    // A plain function that builds its query before the future is awaited, as the trait lets
    // it: the query must still go to the tenant, and never to the central database.
    fn on_ready(
        provisioning: Provisioned,
    ) -> impl std::future::Future<Output = laravel::Result<()>> + Send {
        let key = provisioning.tenant_key().to_owned();
        count(&key, "on_ready");
        let failing = is_set(&FAILING_READY, &key);
        let now = laravel::now().timestamp();
        let insert = db::table("projects").insert([values! {
            name: "ready",
            created_at: now,
            updated_at: now,
        }]);

        async move {
            if failing {
                return Err(laravel::Error::msg("the welcome mail couldn't be sent"));
            }
            insert.await?;
            crash_at("on_ready");

            Ok(())
        }
    }
}

/// In a worker process a crash test starts, stops the process dead at `point` when the test
/// asks for it, as a worker killed mid-job would.
fn crash_at(point: &str) {
    if std::env::var(CRASH).as_deref() == Ok(point) {
        std::process::abort();
    }
}

/// Names the point a worker process stops dead at.
const CRASH: &str = "TENANCY_TEST_PROVISION_CRASH";
/// What a worker process does: `work`, or `signup:<slug>`.
const MODE: &str = "TENANCY_TEST_PROVISION_MODE";
/// The central database, tenant prefix, and isolation a test shares with its worker processes.
const SHARED: &str = "TENANCY_TEST_PROVISION_SHARED";

fn app() -> Application {
    common::create_from(
        common::configure_providing(common::provisioning_provider().provision_with::<Onboard>())
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
            ]),
    )
}

/// Creates a tenant and provisions it, in one transaction.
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

async fn status(tenant: &Tenant) -> laravel::Result<Option<Status>> {
    Ok(tenant
        .provisioning()
        .await?
        .map(|provisioning| provisioning.status()))
}

async fn work(app: &Application) {
    app.command("queue:work --stop-when-empty").await;
}

/// The databases, schemas, or SQLite files this process's tests made on the central server
/// whose names end with `key`. Each test's names hold its process's ID.
async fn places_named(key: &str) -> laravel::Result<Vec<String>> {
    let mine = format!("test_{}_", std::process::id());
    let pattern = format!("%{mine}%{key}");
    tenancy::central(async {
        let connection = db::manager().default_connection()?;
        let sql = match connection.driver() {
            db::Driver::Sqlite => {
                let rows = connection
                    .query("PRAGMA database_list")
                    .select()
                    .await?;
                let file: String = rows
                    .first()
                    .expect("the central database")
                    .try_get("file")?;
                let directory = std::path::Path::new(&file)
                    .parent()
                    .expect("a directory")
                    .to_owned();
                return Ok(std::fs::read_dir(directory)?
                    .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
                    .filter(|name| name.contains(&mine) && name.contains(key))
                    .collect());
            }
            db::Driver::Postgres => {
                "SELECT datname AS name FROM pg_database WHERE datname LIKE $1 \
                 UNION SELECT schema_name AS name FROM information_schema.schemata WHERE schema_name LIKE $2"
            }
            _ => "SELECT schema_name AS name FROM information_schema.schemata WHERE schema_name LIKE ? \
                  OR schema_name LIKE ?",
        };
        let rows = connection
            .query(db::AssertSqlSafe(sql))
            .bind(pattern.as_str())
            .bind(pattern.as_str())
            .select()
            .await?;
        rows.iter()
            .map(|row| row.try_get::<String>("name"))
            .collect()
    })
    .await
}

async fn provisions() -> laravel::Result<u64> {
    tenancy::central(async { db::table("tenant_provisions").count().await }).await
}

/// The run of the provisioning of the tenant whose key is `key`.
async fn run_of(key: &str) -> laravel::Result<String> {
    Ok(tenancy::central(async {
        db::table("tenant_provisions")
            .filter(col("tenant_key").eq(key))
            .value::<Option<String>>("run_id")
            .await
    })
    .await?
    .flatten()
    .expect("a run"))
}

async fn members(tenant: &Tenant) -> laravel::Result<Vec<String>> {
    let members = tenant.run(Member::query().get()).await?;

    Ok(members.into_iter().map(|member| member.name).collect())
}

async fn ada() -> laravel::Result<Account> {
    create!(Account {
        name: "Ada",
        email: "ada@example.com",
        plan: "free",
    })
    .await
}

#[laravel::test(app = app)]
async fn a_new_tenant_is_closed_until_its_setup_is_done_and_each_step_runs_once(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p1-acme").await?;

    // Nothing runs as the tenant before a worker has set it up.
    assert_eq!(status(&acme).await?, Some(Status::Pending));
    app.get("/whoami")
        .for_tenant(&acme)
        .await
        .assert_not_found();
    assert!(acme.try_run(names()).await.is_err());

    work(&app).await;

    assert_eq!(status(&acme).await?, Some(Status::Ready));
    let mut projects = acme.run(names()).await?;
    projects.sort();
    assert_eq!(projects, ["administrator", "defaults", "ready"]);
    for step in ["defaults", "administrator", "on_ready"] {
        assert_eq!(ran("p1-acme", step), 1, "{step}");
    }
    // Nothing was written centrally.
    assert!(names().await?.is_empty());
    app.get("/whoami").for_tenant(&acme).await.assert_ok();

    Ok(())
}

#[laravel::test(app = app)]
async fn a_signup_that_rolls_back_leaves_no_provisioning_and_no_run(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();

    let failed: laravel::Result<()> = db::transaction(async |_| {
        let tenant = create!(Tenant {
            slug: "p2-acme",
            name: "Acme"
        })
        .await?;
        let _ = tenant.provision().await?;

        Err(laravel::Error::msg("the signup failed"))
    })
    .await;
    assert!(failed.is_err());

    assert_eq!(provisions().await?, 0);
    assert_eq!(db::table("workflow_runs").count().await?, 0);
    work(&app).await;
    assert_eq!(ran("p2-acme", "defaults"), 0);

    Ok(())
}

#[laravel::test(app = app)]
async fn a_failed_step_keeps_the_tenant_closed_and_a_retry_runs_only_what_hadnt_finished(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING, "p3-acme", true);
    let acme = sign_up("p3-acme").await?;

    work(&app).await;

    let provisioning = acme.provisioning().await?.expect("a provisioning");
    assert_eq!(provisioning.status(), Status::Failed);
    assert_eq!(provisioning.failed_step(), Some("administrator"));
    assert_eq!(provisioning.completed_steps().await?.unwrap(), ["defaults"]);
    assert!(provisioning.is_retryable());
    app.get("/whoami")
        .for_tenant(&acme)
        .await
        .assert_not_found();
    assert!(acme.try_run(names()).await.is_err());

    set(&FAILING, "p3-acme", false);
    assert!(provisioning.retry().await?);
    work(&app).await;

    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert_eq!(ran("p3-acme", "defaults"), 1);
    assert_eq!(ran("p3-acme", "administrator"), 2);
    assert_eq!(
        provisioning.completed_steps().await?.unwrap(),
        ["defaults", "administrator"]
    );
    let mut projects = acme.run(names()).await?;
    projects.sort();
    assert_eq!(projects, ["administrator", "defaults", "ready"]);
    // A ready tenant's provisioning has nothing to retry.
    assert!(
        !acme
            .provisioning()
            .await?
            .expect("a provisioning")
            .retry()
            .await?
    );

    Ok(())
}

#[laravel::test(app = app)]
async fn a_lost_start_is_started_once_by_the_dispatch_command(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p4-acme").await?;
    // A start dispatched again while the first waits for a worker starts nothing more.
    app.command("provisioning:dispatch --after=0 --notify-after=0")
        .await
        .assert_successful();
    assert_eq!(db::table("workflow_runs").count().await?, 1);

    // As when the process stopped between the commit and the push of the run.
    tenancy::central(async {
        db::table("workflow_runs").delete().await?;
        db::table("jobs").delete().await
    })
    .await?;
    // Each dispatch moves the time it was last dispatched on by at least a second.
    app.travel(2.seconds());
    app.command("provisioning:dispatch --after=0 --notify-after=0")
        .await
        .assert_successful();
    app.command("provisioning:dispatch --after=0 --notify-after=0")
        .await
        .assert_successful();
    assert_eq!(db::table("workflow_runs").count().await?, 1);

    work(&app).await;

    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert_eq!(ran("p4-acme", "defaults"), 1);

    Ok(())
}

#[laravel::test(app = app)]
async fn a_tenant_replaced_under_its_key_stops_the_old_provisioning_before_its_next_step(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING, "p5-acme", true);
    let old = sign_up("p5-acme").await?;
    work(&app).await;
    assert_eq!(status(&old).await?, Some(Status::Failed));
    let run: String = tenancy::central(async {
        db::table("tenant_provisions")
            .value::<String>("run_id")
            .await
    })
    .await?
    .expect("a run");

    // The tenant's row goes without the model's events, so its provisioning stays behind, and
    // a new tenant takes the key.
    tenancy::central(async {
        db::table("tenants")
            .filter(col("id").eq(old.id))
            .delete()
            .await
    })
    .await?;
    let successor = create!(Tenant {
        slug: "p5-acme",
        name: "Successor"
    })
    .await?;
    set(&FAILING, "p5-acme", false);

    // The old run, retried, stops at its next step, and writes nothing anywhere.
    assert!(laravel::workflow::retry(run.parse().expect("a run ID")).await?);
    work(&app).await;
    assert_eq!(ran("p5-acme", "administrator"), 1);
    let state: Option<String> = tenancy::central(async {
        db::table("tenant_provisions")
            .value::<String>("state")
            .await
    })
    .await?;
    assert_eq!(state.as_deref(), Some("stopped"));
    // The successor was never provisioned, so it's closed, and has no database.
    assert!(successor.try_run(names()).await.is_err());
    assert_eq!(status(&successor).await?, None);
    assert!(names().await?.is_empty());

    Ok(())
}

#[laravel::test(app = app)]
async fn a_deleted_tenants_provisioning_goes_with_it_and_a_successor_starts_afresh(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING, "p6-acme", true);
    let old = sign_up("p6-acme").await?;
    work(&app).await;
    let old_id = old
        .provisioning()
        .await?
        .expect("a provisioning")
        .id()
        .to_owned();
    let run: String = tenancy::central(async {
        db::table("tenant_provisions")
            .value::<String>("run_id")
            .await
    })
    .await?
    .expect("a run");

    // Cancelled, its database may be dropped, and must be, for the database's name to be free
    // for the successor.
    assert!(
        old.provisioning()
            .await?
            .expect("a provisioning")
            .cancel()
            .await?
    );
    old.drop_database().await?;
    old.delete().await?;
    assert_eq!(provisions().await?, 0);
    set(&FAILING, "p6-acme", false);
    let successor = sign_up("p6-acme").await?;
    assert_ne!(
        successor
            .provisioning()
            .await?
            .expect("a provisioning")
            .id(),
        old_id
    );
    // The old provisioning can't be retried by its ID, and its run, retried, stops.
    app.command(&format!("provisioning:retry {old_id}"))
        .await
        .assert_exit_code(1);
    assert!(laravel::workflow::retry(run.parse().expect("a run ID")).await?);

    work(&app).await;

    assert_eq!(status(&successor).await?, Some(Status::Ready));
    let mut projects = successor.run(names()).await?;
    projects.sort();
    assert_eq!(projects, ["administrator", "defaults", "ready"]);

    Ok(())
}

#[laravel::test(app = app)]
async fn a_provisioning_recorded_for_another_version_of_the_recipe_stops(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING, "p7-acme", true);
    let acme = sign_up("p7-acme").await?;
    work(&app).await;
    let provisioning = acme.provisioning().await?.expect("a provisioning");
    let run: String = tenancy::central(async {
        db::table("tenant_provisions")
            .value::<String>("run_id")
            .await
    })
    .await?
    .expect("a run");
    set(&FAILING, "p7-acme", false);

    // As when the recipe's version was raised since the provisioning started.
    tenancy::central(async {
        db::table("tenant_provisions")
            .update(values! { version: 2_i64 })
            .await
    })
    .await?;
    assert!(provisioning.retry().await.is_err());
    assert!(laravel::workflow::retry(run.parse().expect("a run ID")).await?);
    work(&app).await;

    assert_eq!(status(&acme).await?, Some(Status::Stopped));
    assert_eq!(ran("p7-acme", "administrator"), 1);
    assert!(acme.try_run(names()).await.is_err());

    Ok(())
}

#[laravel::test(app = app)]
async fn a_tenant_made_before_provisioning_is_closed_until_it_is_adopted(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p8-acme").await?;
    work(&app).await;
    // As a tenant made before provisioning was turned on: built, with no provisioning.
    tenancy::central(async { db::table("tenant_provisions").delete().await }).await?;
    let empty = create!(Tenant {
        slug: "p8-empty",
        name: "Empty"
    })
    .await?;

    assert!(acme.try_run(names()).await.is_err());
    app.get("/whoami")
        .for_tenant(&acme)
        .await
        .assert_not_found();

    app.command("provisioning:adopt --tenant p8-acme")
        .await
        .assert_successful();
    // A tenant without a built database of its own isn't adopted.
    app.command("provisioning:adopt --tenant p8-empty")
        .await
        .assert_exit_code(1);

    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert!(acme.try_run(names()).await.is_ok());
    assert_eq!(status(&empty).await?, None);
    assert!(empty.try_run(names()).await.is_err());
    assert!(places_named("p8-empty").await?.is_empty());

    Ok(())
}

#[laravel::test(app = app)]
async fn an_on_ready_that_fails_leaves_the_tenant_ready_and_is_dispatched_again(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING_READY, "p9-acme", true);
    let acme = sign_up("p9-acme").await?;
    work(&app).await;

    assert_eq!(status(&acme).await?, Some(Status::Ready));
    let mut projects = acme.run(names()).await?;
    projects.sort();
    assert_eq!(projects, ["administrator", "defaults"]);

    set(&FAILING_READY, "p9-acme", false);
    app.command("provisioning:dispatch --after=0 --notify-after=0")
        .await
        .assert_successful();
    work(&app).await;
    let mut projects = acme.run(names()).await?;
    projects.sort();
    assert_eq!(projects, ["administrator", "defaults", "ready"]);

    // Once it has run, it isn't dispatched again.
    let before = ran("p9-acme", "on_ready");
    app.command("provisioning:dispatch --after=0 --notify-after=0")
        .await
        .assert_successful();
    work(&app).await;
    assert_eq!(ran("p9-acme", "on_ready"), before);

    Ok(())
}

#[laravel::test(app = app)]
async fn provisioning_is_central_work_and_a_tenant_has_one(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p10-acme").await?;
    let globex = create!(Tenant {
        slug: "p10-globex",
        name: "Globex"
    })
    .await?;
    work(&app).await;

    // Left waiting for a worker, so a cancel that got through would show.
    let provisioning = globex.provision().await?;
    let acme_provisioning = acme.provisioning().await?.expect("a provisioning");

    // Whoever runs as one tenant can't set up, look at, retry or cancel another's.
    let inside = acme
        .run(async {
            [
                globex.provision().await.is_err(),
                globex.provisioning().await.is_err(),
                provisioning.retry().await.is_err(),
                provisioning.cancel().await.is_err(),
                acme_provisioning.cancel().await.is_err(),
            ]
        })
        .await;
    assert_eq!(inside, [true; 5]);
    assert_eq!(status(&globex).await?, Some(Status::Pending));
    assert_eq!(status(&acme).await?, Some(Status::Ready));

    // Provisioning again returns the same provisioning.
    let again = globex.provision().await?;
    assert_eq!(provisioning.id(), again.id());

    Ok(())
}

#[laravel::test(app = app)]
async fn a_tenant_that_isnt_ready_has_its_database_built_by_nothing_else(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p11-acme").await?;

    assert!(acme.create_database().await.is_err());
    assert!(acme.migrate().await.is_err());
    // Refused before anything was made for it.
    assert!(places_named("p11-acme").await?.is_empty());
    // Its database can't be dropped while its provisioning may still build it.
    assert!(acme.drop_database().await.is_err());
    app.command("tenants:migrate --force")
        .await
        .assert_successful()
        .assert_error_output_contains("p11-acme: skipped: its provisioning hasn't made it ready.");

    // Cancelled, it's never made ready, and may be cleaned up.
    let provisioning = acme.provisioning().await?.expect("a provisioning");
    assert!(provisioning.cancel().await?);
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Cancelled));
    assert_eq!(ran("p11-acme", "defaults"), 0);
    assert!(acme.try_run(names()).await.is_err());
    acme.drop_database().await?;

    Ok(())
}

#[laravel::test(app = app)]
async fn a_record_attached_before_setup_is_copied_in_before_the_recipes_steps_run(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p12-acme").await?;
    let ada = create!(Account {
        name: "Ada",
        email: "ada@example.com",
        plan: "free",
    })
    .await?;

    // Its database isn't built yet, so its copy waits, nothing is made for it, and nothing is
    // written centrally.
    ada.attach(&acme).await?;
    assert!(places_named("p12-acme").await?.is_empty());
    assert_eq!(tenancy::central(Member::query().count()).await?, 0);

    work(&app).await;

    // Copied in once its database was built, so the recipe's steps found it.
    assert_eq!(seen("p12-acme"), Some(vec!["Ada".to_owned()]));
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    let members = acme.run(Member::query().get()).await?;
    assert_eq!(
        members
            .iter()
            .map(|member| member.name.as_str())
            .collect::<Vec<_>>(),
        ["Ada"]
    );
    assert_eq!(tenancy::central(Member::query().count()).await?, 0);

    Ok(())
}

#[laravel::test(app = app)]
async fn a_failed_provisioning_keeps_its_database_until_it_is_cancelled_and_then_never_goes_on(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING, "p13-acme", true);
    let acme = sign_up("p13-acme").await?;
    work(&app).await;
    let provisioning = acme.provisioning().await?.expect("a provisioning");
    assert_eq!(provisioning.status(), Status::Failed);
    let run = run_of("p13-acme").await?;

    // A failed provisioning can still be retried, which would build in what was dropped.
    assert!(acme.drop_database().await.is_err());
    assert!(!places_named("p13-acme").await?.is_empty());

    assert!(provisioning.cancel().await?);
    acme.drop_database().await?;
    assert!(places_named("p13-acme").await?.is_empty());

    // Neither the package's retry nor Laravel's own goes on with it.
    set(&FAILING, "p13-acme", false);
    assert!(!provisioning.retry().await?);
    app.command(&format!("provisioning:retry {}", provisioning.id()))
        .await
        .assert_exit_code(1);
    assert!(laravel::workflow::retry(run.parse().expect("a run ID")).await?);
    work(&app).await;

    assert_eq!(ran("p13-acme", "administrator"), 1);
    assert_eq!(status(&acme).await?, Some(Status::Cancelled));
    assert!(places_named("p13-acme").await?.is_empty());
    assert!(acme.try_run(names()).await.is_err());

    Ok(())
}

#[laravel::test(app = app)]
async fn on_ready_runs_as_its_tenant_under_the_key_it_has_now(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING_READY, "p14-acme", true);
    // Its database is named in a column, so a new key leaves it where it is.
    let acme = db::transaction(async |_| {
        let tenant = create!(Tenant {
            slug: "p14-acme",
            name: "Acme",
            database: Some("p14_acme".to_owned())
        })
        .await?;
        let _ = tenant.provision().await?;

        Ok(tenant)
    })
    .await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));

    // Renamed before its `on_ready` ran, and its old key given to another tenant.
    let mut renaming = tenant_named("p14-acme").await?.expect("acme");
    renaming.rename("p14-renamed").await?;
    let other = create!(Tenant {
        slug: "p14-acme",
        name: "Other"
    })
    .await?;
    set(&FAILING_READY, "p14-acme", false);
    let before = ran("p14-acme", "on_ready");

    app.command("provisioning:dispatch --after=0 --notify-after=0")
        .await
        .assert_successful();
    work(&app).await;

    assert_eq!(ran("p14-renamed", "on_ready"), 1);
    assert_eq!(ran("p14-acme", "on_ready"), before);
    let renamed = tenancy::central(
        Tenant::query()
            .filter(Tenant::slug.eq("p14-renamed"))
            .first(),
    )
    .await?
    .expect("the renamed tenant");
    assert!(renamed.run(names()).await?.contains(&"ready".to_owned()));
    assert!(other.try_run(names()).await.is_err());
    assert!(names().await?.is_empty());

    Ok(())
}

#[laravel::test(app = app)]
async fn an_on_ready_left_from_another_version_of_the_recipe_doesnt_run(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING_READY, "p15-acme", true);
    let acme = sign_up("p15-acme").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));

    // As when a new version of the recipe was deployed before `on_ready` ran again.
    tenancy::central(async {
        db::table("tenant_provisions")
            .update(values! { version: 2_i64 })
            .await
    })
    .await?;
    set(&FAILING_READY, "p15-acme", false);
    let before = ran("p15-acme", "on_ready");
    app.command("provisioning:dispatch --after=0 --notify-after=0")
        .await
        .assert_successful();
    work(&app).await;

    assert_eq!(ran("p15-acme", "on_ready"), before);
    assert!(!acme.run(names()).await?.contains(&"ready".to_owned()));
    // Given up on, so it isn't dispatched again.
    let notified: Option<i64> = tenancy::central(async {
        db::table("tenant_provisions")
            .value::<Option<i64>>("notified_at")
            .await
    })
    .await?
    .flatten();
    assert!(notified.is_some());

    Ok(())
}

#[laravel::test(app = app)]
async fn a_record_detached_while_a_tenant_is_set_up_is_gone_before_it_opens(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING, "p16-acme", true);
    let acme = sign_up("p16-acme").await?;
    let ada = ada().await?;
    ada.attach(&acme).await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Failed));
    assert_eq!(seen("p16-acme"), Some(vec!["Ada".to_owned()]));

    // Detached while the tenant is closed: its copy goes now, not once the tenant has opened.
    ada.detach(&acme).await?;
    set(&FAILING, "p16-acme", false);
    assert!(
        acme.provisioning()
            .await?
            .expect("a provisioning")
            .retry()
            .await?
    );
    work(&app).await;

    assert_eq!(seen("p16-acme"), Some(Vec::new()));
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert!(members(&acme).await?.is_empty());
    assert_eq!(tenancy::central(Member::query().count()).await?, 0);

    Ok(())
}

#[laravel::test(app = app)]
async fn a_record_detached_while_a_tenant_waits_to_be_adopted_is_gone_once_it_opens(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p17-acme").await?;
    let ada = ada().await?;
    ada.attach(&acme).await?;
    work(&app).await;
    assert_eq!(members(&acme).await?, ["Ada"]);
    // As a tenant made before provisioning was turned on.
    tenancy::central(async { db::table("tenant_provisions").delete().await }).await?;

    ada.detach(&acme).await?;
    app.command("provisioning:adopt --tenant p17-acme")
        .await
        .assert_successful();

    assert!(members(&acme).await?.is_empty());
    assert_eq!(tenancy::central(Member::query().count()).await?, 0);

    Ok(())
}

#[laravel::test(app = app)]
async fn a_detach_whose_copy_was_never_removed_is_put_right_before_the_tenant_opens(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING, "p23-acme", true);
    let acme = sign_up("p23-acme").await?;
    let ada = ada().await?;
    ada.attach(&acme).await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Failed));
    assert_eq!(seen("p23-acme"), Some(vec!["Ada".to_owned()]));

    // Detached, and its process died before the copy was removed or a job was queued for it.
    tenancy::central(async {
        db::table("tenant_resources")
            .update(values! { detached_at: laravel::now().timestamp().as_second() })
            .await
    })
    .await?;
    set(&FAILING, "p23-acme", false);
    assert!(
        acme.provisioning()
            .await?
            .expect("a provisioning")
            .retry()
            .await?
    );
    work(&app).await;

    // The build step isn't run again on the retry, so only the step that opens the tenant can
    // put it right.
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert!(members(&acme).await?.is_empty());
    assert!(!ada.is_attached_to(&acme).await?);
    assert_eq!(tenancy::central(Member::query().count()).await?, 0);

    Ok(())
}

/// Whether the next check of `p24-acme`'s migrations fails, once.
static MIGRATIONS_UNREADABLE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[laravel::test(app = app)]
async fn a_detach_whose_tenant_cant_be_checked_while_it_is_closed_isnt_kept(
    app: Application,
) -> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    app.command("migrate --force").await.assert_successful();
    db::manager().before_executing(|query| {
        let migrations = query.sql.contains("migrations")
            || format!("{:?}", query.bindings).contains("\"migrations\"");
        if query.connection.starts_with("tenant_p24-acme")
            && migrations
            && MIGRATIONS_UNREADABLE.swap(false, Ordering::SeqCst)
        {
            return Err(laravel::Error::msg("the tenant's server went away"));
        }

        Ok(())
    });
    set(&FAILING, "p24-acme", true);
    let acme = sign_up("p24-acme").await?;
    let ada = ada().await?;
    ada.attach(&acme).await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Failed));

    // Whether the tenant's database is built can't be told just now. That's an error, never "not
    // built", which would skip the copy and keep the detach with the copy still there.
    MIGRATIONS_UNREADABLE.store(true, Ordering::SeqCst);
    assert!(ada.detach(&acme).await.is_err());
    assert!(
        !MIGRATIONS_UNREADABLE.load(Ordering::SeqCst),
        "the check ran"
    );
    assert!(ada.is_attached_to(&acme).await?);

    // Still attached, it's there when the tenant opens.
    set(&FAILING, "p24-acme", false);
    assert!(
        acme.provisioning()
            .await?
            .expect("a provisioning")
            .retry()
            .await?
    );
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert_eq!(members(&acme).await?, ["Ada"]);

    // Tried again, it's detached, and its copy goes.
    assert_eq!(ada.detach(&acme).await?, 1);
    assert!(members(&acme).await?.is_empty());

    Ok(())
}

#[laravel::test(app = app)]
async fn the_dispatch_command_works_through_every_ready_tenant_in_batches_and_skips_finished_ones(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // 600 ready tenants whose `on_ready` hasn't finished, and 50 whose has, all older than any
    // of them.
    let rows: Vec<_> = (0..650_i64)
        .map(|i| {
            let notified = (i >= 600).then_some(1_i64);
            values! {
                id: format!("p25{i:023}"),
                tenant_id: format!("p25-{i}"),
                tenant_key: format!("p25-{i}"),
                location: "elsewhere",
                recipe: "onboard",
                version: 1_i64,
                state: "ready",
                run_id: format!("p25-run-{i}"),
                notified_at: notified,
                dispatched_at: if i >= 600 { 1 } else { 1_000 + i },
                created_at: 1_i64,
                updated_at: if i >= 600 { 1 } else { 1_000 + i },
            }
        })
        .collect();
    tenancy::central(async {
        for chunk in rows.chunks(100) {
            db::table("tenant_provisions")
                .insert(chunk.to_vec())
                .await?;
        }

        Ok::<_, laravel::Error>(())
    })
    .await?;
    let untouched = || {
        tenancy::central(async {
            db::table("tenant_provisions")
                .filter(col("notified_at").is_null())
                .filter(col("dispatched_at").lt(2_000_i64))
                .count()
                .await
        })
    };

    // At most 500 at a time, the least recently dispatched first, and each one sent to the back.
    app.command("provisioning:dispatch --after=0 --notify-after=0")
        .await
        .assert_successful()
        .assert_error_output_contains("for 500 ready tenant(s)");
    assert_eq!(untouched().await?, 100);
    app.command("provisioning:dispatch --after=0 --notify-after=0")
        .await
        .assert_successful()
        .assert_error_output_contains("for 500 ready tenant(s)");
    assert_eq!(
        untouched().await?,
        0,
        "the second dispatch reached the rest"
    );

    // The ones whose `on_ready` finished are never looked at.
    let finished = tenancy::central(async {
        db::table("tenant_provisions")
            .filter(col("notified_at").is_not_null())
            .filter(col("dispatched_at").eq(1_i64))
            .count()
            .await
    })
    .await?;
    assert_eq!(finished, 50);

    Ok(())
}

#[laravel::test(app = app)]
async fn a_rollout_whose_first_tenant_isnt_ready_stops_before_the_rest(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let other = sign_up("p54-other").await?;
    work(&app).await;
    assert_eq!(status(&other).await?, Some(Status::Ready));
    // Signed up, and not set up yet.
    let canary = sign_up("p54-canary").await?;
    assert_eq!(status(&canary).await?, Some(Status::Pending));

    app.command(
        "tenants:migrate --first p54-canary --tenant p54-canary --tenant p54-other --force",
    )
    .await
    .assert_exit_code(1)
    .assert_error_output_contains("can't try the migration first")
    .assert_error_output_contains("weren't migrated: p54-other");

    Ok(())
}

#[laravel::test(app = app)]
async fn a_provisioning_whose_run_was_pruned_is_recorded_as_stopped(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING, "p57-acme", true);
    let acme = sign_up("p57-acme").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Failed));
    app.command("workflow:prune --hours 0")
        .await
        .assert_successful();
    let state = || async {
        tenancy::central(async {
            db::table("tenant_provisions")
                .filter(col("tenant_key").eq("p57-acme"))
                .value::<String>("state")
                .await
        })
        .await
    };

    // Read inside a transaction, whose snapshot may be from before a run was saved, it isn't
    // taken for pruned.
    let inside = tenancy::central(db::transaction(async |_| {
        Ok(acme
            .provisioning()
            .await?
            .map(|provisioning| provisioning.status()))
    }))
    .await?;
    assert_eq!(inside, Some(Status::Building));
    assert_eq!(state().await?.as_deref(), Some("building"));

    // The run is gone, so the provisioning can't go on: nothing holds the database back.
    acme.drop_database().await?;
    let state: Option<String> = tenancy::central(async {
        db::table("tenant_provisions")
            .filter(col("tenant_key").eq("p57-acme"))
            .value("state")
            .await
    })
    .await?;
    assert_eq!(state.as_deref(), Some("stopped"));
    assert_eq!(status(&acme).await?, Some(Status::Stopped));
    app.command("provisioning:adopt --tenant p57-acme")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("is stopped");

    Ok(())
}

#[laravel::test(app = app)]
async fn a_tenant_due_to_close_isnt_pruned_while_it_is_provisioned(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING, "p18-acme", true);
    let mut acme = sign_up("p18-acme").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Failed));
    acme.close_in(1.days()).await?;
    app.travel(2.days());

    app.command("tenants:prune")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("still being provisioned");
    let kept =
        tenancy::central(Tenant::query().filter(Tenant::slug.eq("p18-acme")).count()).await?;
    assert_eq!(kept, 1);
    assert_eq!(provisions().await?, 1);
    assert!(!places_named("p18-acme").await?.is_empty());

    // Cancelled, it's pruned with its database.
    assert!(
        acme.provisioning()
            .await?
            .expect("a provisioning")
            .cancel()
            .await?
    );
    app.command("tenants:prune")
        .await
        .assert_successful()
        .assert_error_output_contains("p18-acme: deleted.");
    assert_eq!(provisions().await?, 0);
    assert!(places_named("p18-acme").await?.is_empty());

    Ok(())
}

#[laravel::test(app = app)]
async fn a_run_saved_without_its_first_step_queued_is_woken_by_the_scheduled_recovery(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p19-acme").await?;
    // As when the process stopped after the run was saved and before its first step was queued.
    tenancy::central(async { db::table("jobs").delete().await }).await?;

    // The run is there, so starting it again starts nothing.
    app.command("provisioning:dispatch --after=0 --notify-after=0")
        .await
        .assert_successful();
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Pending));

    // Laravel gives a busy queue 15 minutes before it recovers a missing step.
    app.command("schedule:list")
        .await
        .assert_successful()
        .assert_output_contains("workflow:recover");
    app.travel(14.minutes());
    app.command("workflow:recover").await.assert_successful();
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Pending));

    app.travel(2.minutes());
    app.command("workflow:recover").await.assert_successful();
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert_eq!(ran("p19-acme", "defaults"), 1);

    Ok(())
}

/// What a [`Meddle`] job was refused, in order: looking at another tenant's provisioning, from
/// its own work and from `tenancy::central`, then retrying and cancelling it.
static REFUSED: Mutex<Option<[bool; 4]>> = Mutex::new(None);

/// The target's provisioning, read centrally by the test, for [`Meddle`] to try the rest on.
static HANDED: Mutex<Option<tenancy::provisioning::Provisioning>> = Mutex::new(None);

/// A job a tenant dispatches without `TenantAware`, which carries the tenant all the same, and
/// tries to reach the provisioning of the tenant `target`.
#[derive(Queueable)]
struct Meddle {
    target: String,
}

#[job]
impl Meddle {
    async fn handle(self) -> laravel::Result<()> {
        let target = tenancy::central(
            Tenant::query()
                .filter(Tenant::slug.eq(self.target.as_str()))
                .first(),
        )
        .await?
        .expect("the target");
        let provisioning = HANDED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .expect("a provisioning");
        let refused = [
            target.provisioning().await.is_err(),
            // Central work inside the tenant's job is the tenant's work all the same.
            tenancy::central(target.provisioning()).await.is_err(),
            provisioning.retry().await.is_err(),
            provisioning.cancel().await.is_err(),
        ];
        *REFUSED.lock().unwrap_or_else(PoisonError::into_inner) = Some(refused);

        Ok(())
    }
}

#[laravel::test(app = app)]
async fn a_tenants_job_without_tenant_aware_cant_reach_another_tenants_provisioning(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p20-acme").await?;
    work(&app).await;
    let globex = sign_up("p20-globex").await?;
    *HANDED.lock().unwrap_or_else(PoisonError::into_inner) = globex.provisioning().await?;

    acme.run(async {
        Meddle {
            target: "p20-globex".to_owned(),
        }
        .dispatch()
        .await
    })
    .await?;
    app.command("queue:work --stop-when-empty --queue default")
        .await;

    assert_eq!(
        *REFUSED.lock().unwrap_or_else(PoisonError::into_inner),
        Some([true; 4])
    );
    // Its provisioning wasn't cancelled, and goes on.
    assert_eq!(status(&globex).await?, Some(Status::Ready));

    Ok(())
}

#[laravel::test(app = app)]
async fn a_tenant_given_another_database_while_it_is_set_up_stops_there(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING, "p21-acme", true);
    let acme = sign_up("p21-acme").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Failed));

    tenancy::central(async {
        db::table("tenants")
            .filter(col("id").eq(acme.id))
            .update(values! { database: "p21_elsewhere" })
            .await
    })
    .await?;
    set(&FAILING, "p21-acme", false);
    assert!(laravel::workflow::retry(run_of("p21-acme").await?.parse().expect("a run ID")).await?);
    work(&app).await;

    // Read through the tenant as it is now: a handle loaded before the move is refused.
    assert!(acme.provisioning().await.is_err());
    let moved = tenant_named("p21-acme").await?.expect("acme");
    assert_eq!(status(&moved).await?, Some(Status::Stopped));
    assert_eq!(ran("p21-acme", "administrator"), 1);
    assert!(places_named("p21_elsewhere").await?.is_empty());

    Ok(())
}

#[laravel::test(app = app)]
async fn tenants_check_fails_when_readiness_cant_be_read(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p22-acme").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));

    tenancy::central(async {
        db::manager()
            .default_connection()?
            .query("DROP TABLE tenant_provisions")
            .statement()
            .await
    })
    .await?;

    app.command("tenants:check --json")
        .await
        .assert_exit_code(1)
        .assert_output_contains("provisioning-unreadable");

    Ok(())
}

#[laravel::test]
async fn provisioning_refuses_to_boot_where_it_cant_keep_tenants_closed() -> laravel::Result<()> {
    let provider = || common::provisioning_provider().provision_with::<Onboard>();
    let cases = [
        (
            common::configure_providing(provider())
                .with_envs([("QUEUE_CONNECTION", "sync"), ("WORKFLOW_STORE", "database")]),
            "can't be `sync`",
        ),
        (
            common::configure_providing(provider()).with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "memory"),
            ]),
            "must be a `database` store",
        ),
        (
            common::configure_providing(provider().pending_tenants()).with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
            ]),
            "pending tenants",
        ),
        (
            common::configure_providing(provider()).with_envs([
                ("QUEUE_CONNECTION", "discard"),
                ("WORKFLOW_STORE", "database"),
            ]),
            "`discard`",
        ),
        (
            common::configure_providing(provider())
                .with_envs([("WORKFLOW_STORE", "database")])
                .with_config(|config, _| {
                    let mut fifo = laravel::config::queue::SqsQueue::new();
                    fifo.queue = "signups.fifo".to_owned();
                    config.queue.add_connection("signups", fifo);
                    config.queue.default = "signups".to_owned();
                }),
            "SQS FIFO",
        ),
    ];
    // Named the way Laravel Rust names them: the suffix goes before `.fifo`, a full URL is kept
    // as it is, and a suffix can make a standard name a FIFO one.
    let named = [
        ("signups.fifo", "-production"),
        (
            "https://sqs.us-east-1.amazonaws.com/123456789012/signups.fifo",
            "-production",
        ),
        ("signups", ".fifo"),
    ];
    let cases = cases.into_iter().chain(named.map(|(queue, suffix)| {
        (
            common::configure_providing(provider())
                .with_envs([("WORKFLOW_STORE", "database")])
                .with_config(move |config, _| {
                    let mut fifo = laravel::config::queue::SqsQueue::new();
                    fifo.queue = queue.to_owned();
                    fifo.suffix = suffix.to_owned();
                    config.queue.add_connection("signups", fifo);
                    config.queue.default = "signups".to_owned();
                }),
            "SQS FIFO",
        )
    }));
    for (builder, expected) in cases {
        let error = common::create_from(builder)
            .boot()
            .await
            .expect_err("the application refuses to boot");
        assert!(format!("{error:#}").contains(expected), "{error:#}");
    }

    Ok(())
}

/// What a crash test shares with the worker processes it starts: one central database, and one
/// prefix for its tenants' databases. Both are named after the test's process, so later test
/// runs drop what a test leaves behind once it's gone.
#[derive(Clone)]
struct Shared {
    url: String,
    prefix: String,
    isolation: String,
}

impl Shared {
    fn new() -> Self {
        static TESTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let test = TESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let process = std::process::id();
        let url = match std::env::var("TENANCY_TEST_SERVER") {
            Ok(server) => {
                common::sweep::central_databases(&server, "tenancy_central");
                format!(
                    "{}/tenancy_central_{process}_c{test}",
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
            prefix: format!("tenant_test_{process}_c{test}_"),
            isolation: std::env::var("TENANCY_TEST_ISOLATION")
                .unwrap_or_else(|_| "database".to_owned()),
        }
    }

    fn encode(&self) -> String {
        [&self.url, &self.prefix, &self.isolation]
            .map(String::as_str)
            .join("\n")
    }

    fn decode(text: &str) -> Self {
        let mut parts = text.split('\n').map(str::to_owned);
        let mut next = || parts.next().expect("a shared setting");

        Self {
            url: next(),
            prefix: next(),
            isolation: next(),
        }
    }

    /// The application, as the test and each worker process run it. It isn't a testing
    /// application, which would give each process's tenants databases of their own.
    fn app(&self) -> Application {
        self.builder().create()
    }

    fn builder(&self) -> laravel::foundation::ApplicationBuilder {
        self.builder_providing(common::provisioning_provider().provision_with::<Onboard>())
    }

    /// The application with pending tenants instead of provisioning, and a `TenantReady`
    /// listener that welcomes each tenant handed out.
    fn pool_app(&self) -> Application {
        self.builder_providing(common::provider())
            .with_events(|events, _| {
                events.listen(welcome);
            })
            .create()
    }

    /// As [`Shared::builder`], with the package's provider set up another way.
    fn builder_providing(
        &self,
        provider: tenancy::TenancyServiceProvider<Tenant>,
    ) -> laravel::foundation::ApplicationBuilder {
        common::configure_providing(provider)
            .with_envs([
                ("APP_ENV", "local"),
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
            ])
            .with_env("DATABASE_URL", self.url.as_str())
            .with_env("TENANCY_DATABASE_PREFIX", self.prefix.as_str())
            .with_env("TENANCY_ISOLATION", self.isolation.as_str())
    }

    /// Runs a worker process: this test binary again, running only
    /// [`a_provisioning_worker_process`]. Returns whether it exited cleanly.
    async fn process(&self, mode: &str, crash: Option<&str>) -> bool {
        let mut command =
            std::process::Command::new(std::env::current_exe().expect("the test binary"));
        command
            .args([
                "a_crash_after_a_hand_out_commits_cannot_lose_its_ready_event",
                "--exact",
                "--nocapture",
            ])
            .env(SHARED, self.encode())
            .env(MODE, mode)
            .env_remove(CRASH)
            .stdout(std::process::Stdio::null());
        if let Some(crash) = crash {
            command.env(CRASH, crash);
        }

        tokio::task::spawn_blocking(move || command.status().expect("the worker process ran"))
            .await
            .expect("the worker process was waited for")
            .success()
    }
}

/// Laravel leaves a job, and a workflow run, that a dead worker took for 60 seconds before
/// another worker may take it.
async fn wait_out_a_dead_workers_lease() {
    tokio::time::sleep(std::time::Duration::from_secs(62)).await;
}

async fn a_provisioning_worker_process() -> laravel::Result<()> {
    let shared = std::env::var(SHARED)?;
    let mode = std::env::var(MODE).unwrap_or_default();
    let shared = Shared::decode(&shared);
    let app = if mode.starts_with("pool-") {
        shared.pool_app()
    } else {
        shared.app()
    };

    app.scope(async || {
        if mode == "pool-replace" {
            let old = Tenant::query()
                .filter(Tenant::slug.eq("acme"))
                .first_or_fail()
                .await?;
            old.drop_database().await?;
            old.delete().await?;
            let next = common::tenant("acme").await?;
            next.run(async { create!(Project { name: "New" }).await })
                .await?;
            return Ok(());
        }
        if mode == "pool-handout" {
            return db::transaction(async |_| {
                // Runs first after the commit, before the hand-out's delivery is queued, as
                // for `signup:` below.
                db::transaction(async |_| {
                    db::after_commit(|| async {
                        crash_at("after-commit");
                        Ok(())
                    })
                    .await
                })
                .await?;
                Tenant::pull_pending().await?.expect("a pending tenant");

                Ok(())
            })
            .await;
        }
        if mode == "pool-sweep" {
            app.command("tenants:dispatch-events")
                .await
                .assert_successful();
            return Ok(());
        }
        match mode.strip_prefix("signup:") {
            Some(slug) => {
                let slug = slug.to_owned();
                db::transaction(async |_| {
                    let tenant = create!(Tenant {
                        slug: slug.as_str(),
                        name: slug.as_str()
                    })
                    .await?;
                    // Runs first after the commit, before the provisioning's run is pushed.
                    // Laravel runs a savepoint's after-commit work before its parent's, and
                    // `provision()` registers its start in a savepoint of its own, so this goes
                    // in an earlier savepoint too.
                    db::transaction(async |_| {
                        db::after_commit(|| async {
                            crash_at("after-commit");
                            Ok(())
                        })
                        .await
                    })
                    .await?;
                    let _ = tenant.provision().await?;

                    Ok(())
                })
                .await
            }
            None => {
                app.command("queue:work --stop-when-empty").await;
                Ok(())
            }
        }
    })
    .await
}

/// Welcomes a tenant handed out, as the tenant, writing the event's ID into it, then stops the
/// process dead when the test asks, before the delivery is recorded.
async fn welcome(
    event: laravel::event::Event<tenancy::events::TenantReady>,
) -> laravel::Result<()> {
    let name = format!("welcomed {}", event.id());
    event
        .run(async {
            create!(Project {
                name: name.as_str()
            })
            .await
            .map(drop)
        })
        .await?;
    crash_at("welcomed");

    Ok(())
}

/// The ready events recorded, as `(operation, delivered)`.
async fn ready_events() -> laravel::Result<Vec<(String, bool)>> {
    let rows = tenancy::central(async {
        db::table("tenant_lifecycle_events")
            .into_query()
            .select()
            .await
    })
    .await?;
    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("operation_id")?,
                row.try_get::<Option<i64>>("delivered_at")?.is_some(),
            ))
        })
        .collect()
}

/// The one tenant `tenants:pending-create` made, read again.
async fn the_pool_tenant() -> laravel::Result<Tenant> {
    Ok(Tenant::query()
        .filter(Tenant::slug.like("pending-%"))
        .first()
        .await?
        .expect("the pool's tenant"))
}

#[laravel::test]
async fn a_crash_after_a_hand_out_commits_cannot_lose_its_ready_event() -> laravel::Result<()> {
    // The child runs only the worker half against the parent's disposable installation.
    if std::env::var_os(SHARED).is_some() {
        return a_provisioning_worker_process().await;
    }
    let shared = Shared::new();
    let app = shared.pool_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        app.command("tenants:pending-create --count 1")
            .await
            .assert_successful();

        Ok::<_, laravel::Error>(())
    })
    .await?;

    // Killed once the claim commits, before the delivery is queued.
    assert!(!shared.process("pool-handout", Some("after-commit")).await);
    let given = app
        .scope(async || {
            let given = the_pool_tenant().await?;
            assert!(!given.is_pending());
            assert_eq!(ready_events().await?.len(), 1);
            assert!(!ready_events().await?[0].1);
            assert_eq!(db::table("jobs").count().await?, 0);

            Ok::<_, laravel::Error>(given)
        })
        .await?;

    // The next sweep, in another process, delivers it.
    assert!(shared.process("pool-sweep", None).await);

    app.scope(async || {
        let events = ready_events().await?;
        assert!(events[0].1);
        assert_eq!(
            given.run(names()).await?,
            [format!("welcomed {}", events[0].0)]
        );
        assert!(names().await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_crash_after_a_listener_ran_delivers_the_same_event_again() -> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.pool_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        app.command("tenants:pending-create --count 1")
            .await
            .assert_successful();
        Tenant::pull_pending().await?.expect("the pool's tenant");

        Ok::<_, laravel::Error>(())
    })
    .await?;

    // Killed after the listener's work, before its delivery is recorded.
    assert!(!shared.process("pool-sweep", Some("welcomed")).await);
    let given = app
        .scope(async || {
            assert!(!ready_events().await?[0].1);
            the_pool_tenant().await
        })
        .await?;
    // Held by the dead sweep until its lease runs out.
    assert!(shared.process("pool-sweep", None).await);
    app.scope(async || {
        assert_eq!(given.run(names()).await?.len(), 1);
        Ok::<_, laravel::Error>(())
    })
    .await?;

    wait_out_a_dead_workers_lease().await;
    assert!(shared.process("pool-sweep", None).await);

    app.scope(async || {
        let events = ready_events().await?;
        assert!(events[0].1);
        // At least once, and under the same ID each time, so a listener can tell.
        let welcomed = format!("welcomed {}", events[0].0);
        assert_eq!(given.run(names()).await?, [welcomed.clone(), welcomed]);

        Ok(())
    })
    .await
}

async fn count_named(tenant: &Tenant, name: &str) -> laravel::Result<usize> {
    Ok(tenant
        .run(names())
        .await?
        .iter()
        .filter(|project| *project == name)
        .count())
}

#[laravel::test]
async fn a_worker_killed_mid_step_leaves_the_tenant_closed_and_another_worker_finishes_it()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    let acme = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            sign_up("crash-step").await
        })
        .await?;

    // Killed after the step's write commits, and before the step is recorded.
    assert!(!shared.process("work", Some("defaults")).await);
    app.scope(async || {
        assert_eq!(status(&acme).await?, Some(Status::Building));
        assert!(acme.try_run(names()).await.is_err());
        app.get("/whoami")
            .for_tenant(&acme)
            .await
            .assert_not_found();

        Ok::<_, laravel::Error>(())
    })
    .await?;

    wait_out_a_dead_workers_lease().await;
    assert!(shared.process("work", None).await);

    app.scope(async || {
        assert_eq!(status(&acme).await?, Some(Status::Ready));
        // A step a worker dies in runs again: steps must be safe to run twice.
        assert_eq!(count_named(&acme, "defaults").await?, 2);
        assert_eq!(count_named(&acme, "administrator").await?, 1);
        assert_eq!(count_named(&acme, "ready").await?, 1);
        assert!(names().await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_worker_killed_in_on_ready_leaves_the_tenant_ready_and_on_ready_runs_again()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    let acme = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            sign_up("crash-ready").await
        })
        .await?;

    assert!(!shared.process("work", Some("on_ready")).await);
    app.scope(async || {
        assert_eq!(status(&acme).await?, Some(Status::Ready));
        assert!(acme.try_run(names()).await.is_ok());

        Ok::<_, laravel::Error>(())
    })
    .await?;

    wait_out_a_dead_workers_lease().await;
    assert!(shared.process("work", None).await);

    app.scope(async || {
        // At least once: the run it died in, and the one after.
        assert_eq!(count_named(&acme, "ready").await?, 2);
        let notified: Option<i64> = tenancy::central(async {
            db::table("tenant_provisions")
                .value::<Option<i64>>("notified_at")
                .await
        })
        .await?
        .flatten();
        assert!(notified.is_some());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_signup_whose_process_dies_before_its_run_is_pushed_is_started_by_dispatch()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        Ok::<_, laravel::Error>(())
    })
    .await?;

    assert!(
        !shared
            .process("signup:crash-start", Some("after-commit"))
            .await
    );
    let acme = app
        .scope(async || {
            let acme = Tenant::query()
                .filter(Tenant::slug.eq("crash-start"))
                .first()
                .await?
                .expect("the committed tenant");
            assert_eq!(status(&acme).await?, Some(Status::Pending));
            assert_eq!(db::table("workflow_runs").count().await?, 0);
            app.command("provisioning:dispatch --after=0 --notify-after=0")
                .await
                .assert_successful();

            Ok::<_, laravel::Error>(acme)
        })
        .await?;

    assert!(shared.process("work", None).await);

    app.scope(async || {
        assert_eq!(status(&acme).await?, Some(Status::Ready));
        assert_eq!(count_named(&acme, "administrator").await?, 1);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn provisioning_reads_its_tenant_from_the_writer_when_a_replica_is_behind()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        // Shown with two SQLite files. The queries are the same on every server.
        return Ok(());
    }
    let shared = Shared::new();
    let directory = tempfile::tempdir().expect("a temporary directory").keep();
    let replica = directory.join("replica.sqlite");
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // Every table, and none of the rows saved since, as a replica that's fallen behind has.
        db::manager()
            .default_connection()?
            .query(db::AssertSqlSafe(format!(
                "VACUUM INTO '{}'",
                replica.display()
            )))
            .statement()
            .await
            .map(drop)
    })
    .await?;

    let reads = format!("sqlite://{}?mode=rwc", replica.display());
    let app = shared
        .builder()
        .with_config(move |config, _| {
            let central = config
                .database
                .connections
                .get_mut("central")
                .expect("the central connection");
            central.read = Some(laravel::config::database::Endpoint::new(reads.clone()));
            central.sticky = false;
        })
        .create();
    app.scope(async || {
        let acme = sign_up("replica-acme").await?;
        let ada = ada().await?;
        ada.attach(&acme).await?;
        work(&app).await;

        // The replica knows neither the tenant nor its attachment. The writer does.
        assert_eq!(status(&acme).await?, Some(Status::Ready));
        assert_eq!(seen("replica-acme"), Some(vec!["Ada".to_owned()]));
        assert_eq!(count_named(&acme, "ready").await?, 1);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_record_deleted_while_a_replica_is_behind_leaves_no_copy_in_a_tenant_attached_since()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        // Shown with two SQLite files. The queries are the same on every server.
        return Ok(());
    }
    let shared = Shared::new();
    let directory = tempfile::tempdir().expect("a temporary directory").keep();
    let replica = directory.join("replica.sqlite");
    // Without provisioning: a deleted record's attachments are read the same way either way.
    let app = shared
        .builder_providing(common::provisioning_provider())
        .create();
    let acme = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = common::tenant("p61-acme").await?;
            let ada = ada().await?;
            // The replica stops here, before Ada is attached.
            db::manager()
                .default_connection()?
                .query(db::AssertSqlSafe(format!(
                    "VACUUM INTO '{}'",
                    replica.display()
                )))
                .statement()
                .await?;
            ada.attach(&acme).await?;
            assert_eq!(members(&acme).await?, ["Ada"]);

            Ok::<_, laravel::Error>(acme)
        })
        .await?;

    let reads = format!("sqlite://{}?mode=rwc", replica.display());
    let app = shared
        .builder_providing(common::provisioning_provider())
        .with_config(move |config, _| {
            let central = config
                .database
                .connections
                .get_mut("central")
                .expect("the central connection");
            central.read = Some(laravel::config::database::Endpoint::new(reads.clone()));
            central.sticky = false;
        })
        .create();
    app.scope(async || {
        let ada = tenancy::central(async {
            Account::query()
                .filter(col("email").eq("ada@example.com"))
                .first()
                .await
        })
        .await?
        .expect("Ada");
        ada.delete().await?;
        work(&app).await;

        assert!(members(&acme).await?.is_empty());
        let left = tenancy::central(async {
            db::table("tenant_resources")
                .use_write_connection()
                .filter(col("detached_at").is_null())
                .count()
                .await
        })
        .await?;
        assert_eq!(left, 0);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn adopting_reads_its_tenant_from_the_writer_when_a_replica_is_behind() -> laravel::Result<()>
{
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        // Shown with two SQLite files. The queries are the same on every server.
        return Ok(());
    }
    let shared = Shared::new();
    let directory = tempfile::tempdir().expect("a temporary directory").keep();
    let replica = directory.join("replica.sqlite");
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // A tenant made before provisioning was turned on, with a database that's built.
        let globex = db::transaction(async |_| {
            let tenant = create!(Tenant {
                slug: "adopt-globex",
                name: "Globex",
                database: Some("adopt_globex_old".to_owned())
            })
            .await?;
            let _ = tenant.provision().await?;

            Ok(tenant)
        })
        .await?;
        work(&app).await;
        assert_eq!(status(&globex).await?, Some(Status::Ready));
        tenancy::central(async { db::table("tenant_provisions").delete().await }).await?;
        // The replica stops here, with the tenant at the database that's built.
        db::manager()
            .default_connection()?
            .query(db::AssertSqlSafe(format!(
                "VACUUM INTO '{}'",
                replica.display()
            )))
            .statement()
            .await?;

        // The writer has it at a database that's never been built.
        tenancy::central(async {
            db::table("tenants")
                .filter(col("id").eq(globex.id))
                .update(values! { database: "adopt_globex_new" })
                .await
        })
        .await
        .map(drop)
    })
    .await?;

    let reads = format!("sqlite://{}?mode=rwc", replica.display());
    let app = shared
        .builder()
        .with_config(move |config, _| {
            let central = config
                .database
                .connections
                .get_mut("central")
                .expect("the central connection");
            central.read = Some(laravel::config::database::Endpoint::new(reads.clone()));
            central.sticky = false;
        })
        .create();
    app.scope(async || {
        app.command("provisioning:adopt --tenant adopt-globex")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("no built database");

        let recorded = tenancy::central(async {
            db::table("tenant_provisions")
                .use_write_connection()
                .count()
                .await
        })
        .await?;
        assert_eq!(recorded, 0, "the tenant stays closed");
        assert!(places_named("adopt_globex_new").await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenant_read_from_a_replica_that_is_behind_its_move_never_has_its_old_database_rebuilt()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        // Shown with two SQLite files. The queries are the same on every server.
        return Ok(());
    }
    let shared = Shared::new();
    let directory = tempfile::tempdir().expect("a temporary directory").keep();
    let replica = directory.join("replica.sqlite");
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let globex = db::transaction(async |_| {
            let tenant = create!(Tenant {
                slug: "p53-globex",
                name: "Globex",
                database: Some("p53_globex_old".to_owned())
            })
            .await?;
            let _ = tenant.provision().await?;

            Ok(tenant)
        })
        .await?;
        work(&app).await;
        assert_eq!(status(&globex).await?, Some(Status::Ready));
        globex
            .run(async { create!(Project { name: "Kept" }).await })
            .await?;
        // The replica stops here, with the tenant at its old database.
        db::manager()
            .default_connection()?
            .query(db::AssertSqlSafe(format!(
                "VACUUM INTO '{}'",
                replica.display()
            )))
            .statement()
            .await?;

        // The writer has it moved, to a database that's never been built.
        tenancy::central(async {
            db::table("tenants")
                .filter(col("id").eq(globex.id))
                .update(values! { database: "p53_globex_new" })
                .await
        })
        .await
        .map(drop)
    })
    .await?;

    let reads = format!("sqlite://{}?mode=rwc", replica.display());
    let app = shared
        .builder()
        .with_config(move |config, _| {
            let central = config
                .database
                .connections
                .get_mut("central")
                .expect("the central connection");
            central.read = Some(laravel::config::database::Endpoint::new(reads.clone()));
            central.sticky = false;
        })
        .create();
    app.scope(async || {
        app.command("tenants:migrate-fresh --tenant p53-globex --force")
            .await
            .assert_error_output_contains("skipped");

        assert!(places_named("p53_globex_new").await?.is_empty());

        Ok::<_, laravel::Error>(())
    })
    .await?;

    // The old database the tenant left is as it was: nothing dropped or rebuilt it. Read with
    // provisioning off, after putting the tenant back there.
    let app = shared
        .builder_providing(common::provisioning_provider())
        .create();
    app.scope(async || {
        tenancy::central(async {
            db::table("tenants")
                .filter(col("slug").eq("p53-globex"))
                .update(values! { database: "p53_globex_old" })
                .await
        })
        .await?;
        let globex = Tenant::query()
            .filter(col("slug").eq("p53-globex"))
            .first()
            .await?
            .expect("the tenant");
        let names: Vec<String> = globex
            .run(Project::query().get())
            .await?
            .into_iter()
            .map(|project| project.name)
            .collect();
        assert!(names.contains(&"Kept".to_owned()), "{names:?}");

        Ok(())
    })
    .await
}

/// Whether the next read of a tenant's row first lets another process detach Ada from
/// `p59-acme` at the database it moved to, and move it back home, once.
static MOVE_BACK_WHILE_ADMITTING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[laravel::test]
async fn a_tenant_moved_back_home_as_it_is_let_in_is_never_paired_with_its_provisioning_from_before()
-> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    let shared = Shared::new();
    let elsewhere = format!("{}p59_two", shared.prefix);
    let app = shared.app();
    let (home, moved, ada_id) = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = sign_up("p59-acme").await?;
            let ada = ada().await?;
            ada.attach(&acme).await?;
            work(&app).await;
            assert_eq!(members(&acme).await?, ["Ada"]);
            let home = tenant_named("p59-acme").await?.expect("acme");

            tenancy::central(async {
                db::table("tenants")
                    .filter(col("id").eq(acme.id))
                    .update(values! { database: elsewhere.as_str() })
                    .await
            })
            .await?;
            let moved = tenant_named("p59-acme").await?.expect("acme");

            Ok::<_, laravel::Error>((home, moved, ada.id))
        })
        .await?;
    // Its data copied over, Ada with it.
    let without = shared
        .builder_providing(common::provisioning_provider())
        .create();
    without
        .scope(async || {
            moved.create_database().await?;
            moved.migrate().await?;
            moved
                .run(async {
                    db::table("members")
                        .insert([values! {
                            account_id: ada_id,
                            name: "Ada",
                            email: "ada@example.com",
                            created_at: laravel::time::Timestamp::now(),
                            updated_at: laravel::time::Timestamp::now(),
                        }])
                        .await
                })
                .await
                .map(drop)
        })
        .await?;

    app.scope(async || {
        let other = Mutex::new(Some(shared.encode()));
        // Work with a value loaded at home is being let in. As it reads the tenant, another
        // process detaches Ada at the database the tenant moved to, then moves it back home,
        // where Ada's copy is still in place.
        db::manager().before_executing(move |query| {
            let reading_tenant = query.sql.starts_with("select")
                && query.sql.contains("tenants")
                && !query.sql.contains("tenant_resources");
            if !(reading_tenant && MOVE_BACK_WHILE_ADMITTING.swap(false, Ordering::SeqCst)) {
                return Ok(());
            }
            let other = other
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("one move");
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            let moved = tenant_named("p59-acme").await?.expect("acme");
                            let ada = Account::query()
                                .filter(col("id").eq(ada_id))
                                .first()
                                .await?
                                .expect("Ada");
                            ada.detach(&moved).await?;
                            tenancy::central(async {
                                db::table("tenants")
                                    .filter(col("slug").eq("p59-acme"))
                                    .update(values! { database: None::<String> })
                                    .await
                            })
                            .await
                            .map(drop)
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")
            .map_err(|error| laravel::Error::msg(format!("the move failed: {error:#}")))
        });
        MOVE_BACK_WHILE_ADMITTING.store(true, Ordering::SeqCst);
        let let_in = home.try_run(members_of_home()).await;

        assert!(
            !MOVE_BACK_WHILE_ADMITTING.load(Ordering::SeqCst),
            "the race was run"
        );
        assert!(let_in.is_err(), "closed until it's checked: {let_in:?}");

        Ok(())
    })
    .await
}

/// The names of the members in the current tenant.
async fn members_of_home() -> laravel::Result<Vec<String>> {
    Ok(Member::query()
        .get()
        .await?
        .into_iter()
        .map(|member| member.name)
        .collect())
}

/// Whether the next write of a provisioning's key first lets another process rename the tenant
/// `p58-second` from a value it loads then, once.
static RENAME_WHILE_FOLLOWING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The other process's rename, once it's started.
static SECOND_RENAME: Mutex<Option<std::thread::JoinHandle<laravel::Result<()>>>> =
    Mutex::new(None);

#[laravel::test]
async fn a_rename_from_a_value_loaded_before_another_rename_is_refused() -> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // Its database is named in a column, so a new key leaves it where it is.
        let acme = db::transaction(async |_| {
            let tenant = create!(Tenant {
                slug: "p58-acme",
                name: "Acme",
                database: Some(format!("{}p58_data", shared.prefix))
            })
            .await?;
            let _ = tenant.provision().await?;

            Ok(tenant)
        })
        .await?;
        work(&app).await;
        assert_eq!(status(&acme).await?, Some(Status::Ready));

        // Two values loaded before either rename. The second can't say the tenant is still
        // `p58-acme`, and would leave its provisioning behind under `p58-second`.
        let mut first = acme.clone();
        let mut second = acme.clone();
        first.rename("p58-second").await?;
        assert!(second.rename("p58-third").await.is_err());
        assert!(tenant_named("p58-third").await?.is_none());
        let renamed = tenant_named("p58-second")
            .await?
            .expect("acme, renamed once");
        assert_eq!(status(&renamed).await?, Some(Status::Ready));
        assert!(renamed.try_run(names()).await.is_ok());

        let other = Mutex::new(Some(shared.encode()));
        // A rename's key has been checked, and is about to be written into its provisioning.
        // Another process loads the tenant, as it's committed then, and renames it too.
        db::manager().before_executing(move |query| {
            let following = query.sql.starts_with("update")
                && query.sql.contains("tenant_provisions")
                && query.sql.contains("tenant_key");
            if !(following && RENAME_WHILE_FOLLOWING.swap(false, Ordering::SeqCst)) {
                return Ok(());
            }
            let other = other
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("one rename");
            let (done, finished) = std::sync::mpsc::channel();
            let handle = std::thread::spawn(move || {
                let renamed = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            let mut acme = tenancy::central(
                                Tenant::query()
                                    .filter(Tenant::slug.eq("p58-second"))
                                    .first(),
                            )
                            .await?
                            .expect("acme, as it's committed");
                            acme.rename("p58-fifth").await
                        })
                        .await
                    });
                let _ = done.send(());
                renamed
            });
            // The second rename finishes now unless it waits for the first, which it should.
            let _ = finished.recv_timeout(std::time::Duration::from_millis(500));
            *SECOND_RENAME.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);

            Ok(())
        });
        RENAME_WHILE_FOLLOWING.store(true, Ordering::SeqCst);
        first.rename("p58-fourth").await?;
        let other = SECOND_RENAME
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .expect("the race was run");
        let raced = other.join().expect("the other process finished");
        assert!(raced.is_err(), "the second rename went through");

        assert!(tenant_named("p58-fifth").await?.is_none());
        let fourth = tenant_named("p58-fourth")
            .await?
            .expect("acme, renamed twice");
        assert_eq!(status(&fourth).await?, Some(Status::Ready));
        assert!(fourth.try_run(names()).await.is_ok());

        // Loaded again, it's renamed, and followed to its last key.
        let mut fourth = fourth;
        fourth.rename("p58-fifth").await?;
        assert_eq!(status(&fourth).await?, Some(Status::Ready));
        assert!(fourth.try_run(names()).await.is_ok());

        Ok(())
    })
    .await
}

/// Whether the next query that makes `p26-acme`'s database first lets another process cancel its
/// provisioning and clean up after it, once.
static CANCEL_BEFORE_CREATING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[laravel::test]
async fn a_provisioning_cancelled_while_its_database_is_being_made_doesnt_get_it_back()
-> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = sign_up("p26-acme").await?;
        let other = std::sync::Mutex::new(Some(shared.encode()));
        // The worker has been let in, and is about to make the database. Another process
        // cancels the provisioning and drops what there is to drop, as `tenants:prune` would,
        // before the worker goes on.
        db::manager().before_executing(move |query| {
            // On SQLite, the connection that first opens the file makes it. This application has
            // no other tenant.
            let creating = ((query.sql.starts_with("CREATE DATABASE")
                || query.sql.starts_with("CREATE SCHEMA")
                || query.sql.starts_with("CREATE ROLE"))
                && query.sql.contains("p26"))
                || (query.connection == "on-demand" && query.sql == "SELECT 1");
            if !(creating && CANCEL_BEFORE_CREATING.swap(false, Ordering::SeqCst)) {
                return Ok(());
            }
            let other = other
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("one cancellation");
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            let acme = tenancy::central(
                                Tenant::query().filter(Tenant::slug.eq("p26-acme")).first(),
                            )
                            .await?
                            .expect("acme");
                            let provisioning = acme.provisioning().await?.expect("a provisioning");
                            assert!(provisioning.cancel().await?);
                            acme.drop_database().await
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")
            .map_err(|error| laravel::Error::msg(format!("the cancellation failed: {error:#}")))
        });
        CANCEL_BEFORE_CREATING.store(true, Ordering::SeqCst);
        work(&app).await;

        assert!(
            !CANCEL_BEFORE_CREATING.load(Ordering::SeqCst),
            "the race was run"
        );
        assert_eq!(status(&acme).await?, Some(Status::Cancelled));
        assert!(
            places_named("p26-acme").await?.is_empty(),
            "the database isn't made again"
        );
        assert_eq!(ran("p26-acme", "defaults"), 0);

        Ok(())
    })
    .await
}

/// Whether the next transaction the application begins first lets another process provision
/// `p27-acme`, once.
static PROVISION_BEFORE_PRUNING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[laravel::test]
async fn a_tenant_provisioned_while_it_is_pruned_isnt_deleted_from_under_its_provisioning()
-> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // A tenant due to close, with no provisioning: made before provisioning was turned on.
        let mut acme = create!(Tenant {
            slug: "p27-acme",
            name: "Acme"
        })
        .await?;
        acme.close_in(1.days()).await?;
        app.travel(2.days());

        // `tenants:prune` has found the tenant with no provisioning, and is about to delete it.
        // Another process provisions it first.
        let other = std::sync::Mutex::new(Some(shared.encode()));
        db::manager().before_starting_transaction(move |_, level| {
            if level > 0 || !PROVISION_BEFORE_PRUNING.swap(false, Ordering::SeqCst) {
                return Ok(());
            }
            let other = other
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("one provisioning");
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            let acme = tenancy::central(
                                Tenant::query().filter(Tenant::slug.eq("p27-acme")).first(),
                            )
                            .await?
                            .expect("acme");
                            acme.provision().await.map(drop)
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")
            .map_err(|error| laravel::Error::msg(format!("the provisioning failed: {error:#}")))
        });
        PROVISION_BEFORE_PRUNING.store(true, Ordering::SeqCst);
        app.command("tenants:prune")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("still being provisioned");

        assert!(
            !PROVISION_BEFORE_PRUNING.load(Ordering::SeqCst),
            "the race was run"
        );
        let kept =
            tenancy::central(Tenant::query().filter(Tenant::slug.eq("p27-acme")).count()).await?;
        assert_eq!(kept, 1);
        assert_eq!(provisions().await?, 1);
        assert_eq!(status(&acme).await?, Some(Status::Pending));

        Ok(())
    })
    .await
}

/// Whether the next look for out-of-date copies first lets another process detach a record
/// without removing its copy, once.
static DETACH_WHILE_OPENING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[laravel::test]
async fn a_record_detached_while_its_tenant_is_being_opened_keeps_it_closed_until_it_is_gone()
-> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = sign_up("p28-acme").await?;
        let ada = ada().await?;
        ada.attach(&acme).await?;

        // The recipe's steps are done, and the copies are being put right before the tenant
        // opens: they've been read, and the copies are looked over for strays. Another process
        // detaches Ada then, and its copy isn't removed yet.
        let other = std::sync::Mutex::new(Some(shared.encode()));
        let steps_done = std::sync::atomic::AtomicU32::new(0);
        db::manager().before_executing(move |query| {
            let ours = query.connection.contains("p28");
            if ours && query.sql.starts_with("insert into") && query.sql.contains("projects") {
                steps_done.fetch_add(1, Ordering::SeqCst);
            }
            let looking_for_strays = ours
                && query.sql.starts_with("select")
                && query.sql.contains("account_id")
                && query.sql.contains("members")
                && !query.sql.contains("where");
            if !(looking_for_strays
                && steps_done.load(Ordering::SeqCst) == 2
                && DETACH_WHILE_OPENING.swap(false, Ordering::SeqCst))
            {
                return Ok(());
            }
            let other = other
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("one detach");
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            tenancy::central(async {
                                db::table("tenant_resources")
                                    .update(values! {
                                        detached_at: laravel::now().timestamp().as_second()
                                    })
                                    .await
                            })
                            .await
                            .map(drop)
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")
            .map_err(|error| laravel::Error::msg(format!("the detach failed: {error:#}")))
        });
        DETACH_WHILE_OPENING.store(true, Ordering::SeqCst);
        work(&app).await;
        assert!(
            !DETACH_WHILE_OPENING.load(Ordering::SeqCst),
            "the race was run"
        );
        // The step that opens it refused, and is tried again after a while.
        assert_eq!(status(&acme).await?, Some(Status::Building));
        app.travel(1.hours());
        work(&app).await;

        // It opens only once the copy is gone.
        assert_eq!(status(&acme).await?, Some(Status::Ready));
        assert!(members(&acme).await?.is_empty());
        assert!(!ada.is_attached_to(&acme).await?);

        Ok(())
    })
    .await
}

/// Whether the next look at `tenant_provisions` by tenant first lets another process mark the
/// provisioning ready, once.
static READY_WHILE_ADMITTING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[laravel::test]
async fn a_step_whose_provisioning_became_ready_meanwhile_isnt_let_in_as_ordinary_work()
-> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        set(&FAILING, "p29-acme", true);
        let acme = sign_up("p29-acme").await?;
        work(&app).await;
        assert_eq!(status(&acme).await?, Some(Status::Failed));
        assert_eq!(ran("p29-acme", "administrator"), 1);
        set(&FAILING, "p29-acme", false);
        assert!(
            acme.provisioning()
                .await?
                .expect("a provisioning")
                .retry()
                .await?
        );

        // The retried step has been checked, and is being let into the tenant. Another process
        // marks the provisioning ready in between.
        let other = std::sync::Mutex::new(Some(shared.encode()));
        db::manager().before_executing(move |query| {
            let admitting = query.read
                && query.sql.contains("tenant_provisions")
                && query.sql.contains("tenant_id");
            if !(admitting && READY_WHILE_ADMITTING.swap(false, Ordering::SeqCst)) {
                return Ok(());
            }
            let other = other
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("one change");
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            tenancy::central(async {
                                db::table("tenant_provisions")
                                    .update(values! { state: "ready" })
                                    .await
                            })
                            .await
                            .map(drop)
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")
            .map_err(|error| laravel::Error::msg(format!("the change failed: {error:#}")))
        });
        READY_WHILE_ADMITTING.store(true, Ordering::SeqCst);
        work(&app).await;

        // A step is let in by its permit alone, which names a provisioning that's being built.
        assert!(
            !READY_WHILE_ADMITTING.load(Ordering::SeqCst),
            "the race was run"
        );
        assert_eq!(ran("p29-acme", "administrator"), 1);
        assert_eq!(count_named(&acme, "administrator").await?, 0);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_provisioning_copied_to_another_server_stops_before_it_builds_anything_there()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        // Shown with two SQLite directories, each the server of the tenants beside it.
        return Ok(());
    }
    let first = Shared::new();
    let directory = tempfile::tempdir().expect("a temporary directory").keep();
    let copy = directory.join("central.sqlite");
    let app = first.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // Recorded, with its run and first job saved, and nothing built yet.
        let _acme = sign_up("p30-acme").await?;
        db::manager()
            .default_connection()?
            .query(db::AssertSqlSafe(format!(
                "VACUUM INTO '{}'",
                copy.display()
            )))
            .statement()
            .await
            .map(drop)
    })
    .await?;

    // The same central database, tenant prefix and isolation, on another server.
    let second = Shared {
        url: format!("sqlite://{}?mode=rwc", copy.display()),
        prefix: first.prefix.clone(),
        isolation: first.isolation.clone(),
    };
    let app = second.app();
    app.scope(async || {
        work(&app).await;
        let acme = tenancy::central(Tenant::query().filter(Tenant::slug.eq("p30-acme")).first())
            .await?
            .expect("acme");

        assert_eq!(status(&acme).await?, Some(Status::Stopped));
        assert_eq!(ran("p30-acme", "defaults"), 0);
        assert!(places_named("p30-acme").await?.is_empty());

        Ok(())
    })
    .await
}

/// The connections the next `provision()` began a transaction on.
static BEGUN_ON: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[laravel::test]
async fn provisioning_records_its_tenant_in_a_central_transaction_whatever_the_callers_default()
-> laravel::Result<()> {
    let elsewhere = tempfile::tempdir().expect("a temporary directory").keep();
    let url = format!("sqlite://{}/reporting.sqlite?mode=rwc", elsewhere.display());
    let app = common::create_from(
        common::configure_providing(common::provisioning_provider().provision_with::<Onboard>())
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
            ])
            .with_config(move |config, _| {
                config.database.add_connection(
                    "reporting",
                    laravel::config::database::ConnectionConfig::new(url),
                );
            }),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = create!(Tenant {
            slug: "p31-acme",
            name: "Acme"
        })
        .await?;
        db::manager().before_starting_transaction(|connection, _| {
            BEGUN_ON
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(connection.to_owned());
            Ok(())
        });

        // Its lock on the tenant's row, and the provisioning it records, are one central
        // transaction, so `tenants:prune` waits for them.
        let _ = db::using_connection("reporting", acme.provision()).await?;

        let begun = BEGUN_ON
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert!(
            begun.iter().any(|connection| connection == "central"),
            "{begun:?}"
        );
        assert!(
            !begun.iter().any(|connection| connection == "reporting"),
            "{begun:?}"
        );
        assert_eq!(status(&acme).await?, Some(Status::Pending));

        Ok(())
    })
    .await
}

/// Deletes `old` and makes a tenant with its primary key and `slug` in one transaction, which
/// provisions it, and answers the successor with its provisioning's ID.
async fn replace_in_one_transaction(old: Tenant, slug: &str) -> laravel::Result<(Tenant, String)> {
    let slug = slug.to_owned();
    db::transaction(async |_| {
        let id = old.id;
        old.delete().await?;
        let successor = create!(Tenant {
            id,
            slug: slug.as_str(),
            name: slug.as_str()
        })
        .await?;
        assert_eq!(successor.id, id);
        let provisioning = successor.provision().await?;
        assert_eq!(provisioning.status(), Status::Pending);
        let operation = provisioning.id().to_owned();

        Ok((successor, operation))
    })
    .await
}

async fn tenant_named(slug: &str) -> laravel::Result<Option<Tenant>> {
    tenancy::central(Tenant::query().filter(Tenant::slug.eq(slug)).first()).await
}

#[laravel::test(app = app)]
async fn a_tenant_given_a_deleted_tenants_primary_key_in_the_same_transaction_is_set_up_afresh(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // Their `on_ready` fails, so each leaves a job that's dispatched again.
    set(&FAILING_READY, "p32-acme", true);
    set(&FAILING_READY, "p32-initech", true);
    let acme = sign_up("p32-acme").await?;
    let initech = sign_up("p32-initech").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    let acme_operation = acme
        .provisioning()
        .await?
        .expect("a provisioning")
        .id()
        .to_owned();
    let ready_before = ran("p32-acme", "on_ready");

    // Rolled back, the old tenant keeps its provisioning, and stays open.
    let abandoned: laravel::Result<()> = db::transaction(async |_| {
        // Boxed, as a transaction inside a transaction is a deep future.
        let _ = Box::pin(replace_in_one_transaction(
            tenant_named("p32-acme").await?.expect("acme"),
            "p32-globex",
        ))
        .await?;

        Err(laravel::Error::msg("the signup was abandoned"))
    })
    .await;
    assert!(abandoned.is_err());
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert_eq!(
        acme.provisioning().await?.expect("a provisioning").id(),
        acme_operation
    );

    // Committed, the new tenant has a provisioning of its own, and is closed until it's run,
    // under a new key and under the very same one.
    let (globex, globex_operation) =
        Box::pin(replace_in_one_transaction(acme, "p32-globex")).await?;
    assert_ne!(globex_operation, acme_operation);
    initech.drop_database().await?;
    let (successor, _) = Box::pin(replace_in_one_transaction(initech, "p32-initech")).await?;
    for tenant in [&globex, &successor] {
        assert_eq!(status(tenant).await?, Some(Status::Pending));
        assert!(tenant.try_run(names()).await.is_err());
    }

    // The old tenants' `on_ready`, dispatched again, never runs for their successors.
    set(&FAILING_READY, "p32-acme", false);
    set(&FAILING_READY, "p32-initech", false);
    app.command("provisioning:dispatch --after=0 --notify-after=0")
        .await
        .assert_successful();
    work(&app).await;
    assert_eq!(ran("p32-acme", "on_ready"), ready_before);
    for (tenant, key) in [(&globex, "p32-globex"), (&successor, "p32-initech")] {
        assert_eq!(status(tenant).await?, Some(Status::Ready));
        let mut projects = tenant.run(names()).await?;
        projects.sort();
        assert_eq!(projects, ["administrator", "defaults", "ready"], "{key}");
    }
    assert_eq!(ran("p32-globex", "defaults"), 1);
    assert!(names().await?.is_empty());

    Ok(())
}

#[laravel::test(app = app)]
async fn a_tenant_given_a_deleted_tenants_primary_key_and_key_is_never_set_up_on_its_database(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p47-acme").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    acme.run(async { create!(Project { name: "Secret" }).await })
        .await?;

    // Deleted without its database being dropped, then the same primary key and key are given
    // to a new tenant: the database left behind says it's this primary key's.
    let (successor, _) = Box::pin(replace_in_one_transaction(acme, "p47-acme")).await?;
    work(&app).await;

    // Its provisioning stops rather than set it up, or open it, on what Acme left.
    assert_eq!(status(&successor).await?, Some(Status::Stopped));
    assert!(successor.try_run(names()).await.is_err());
    app.get("/whoami")
        .for_tenant(&successor)
        .await
        .assert_not_found();
    assert_eq!(ran("p47-acme", "on_ready"), 1);
    // Nor is it adopted there.
    app.command("provisioning:adopt --tenant p47-acme")
        .await
        .assert_exit_code(1);
    assert_eq!(status(&successor).await?, Some(Status::Stopped));
    assert!(successor.try_run(names()).await.is_err());

    // With the database dropped, the tenant signed up again under the same primary key and key
    // is set up afresh.
    successor.drop_database().await?;
    let (successor, _) = Box::pin(replace_in_one_transaction(successor, "p47-acme")).await?;
    work(&app).await;
    assert_eq!(status(&successor).await?, Some(Status::Ready));
    let mut projects = successor.run(names()).await?;
    projects.sort();
    assert_eq!(projects, ["administrator", "defaults", "ready"]);

    Ok(())
}

#[laravel::test]
async fn a_record_attached_before_setup_never_reaches_a_database_a_deleted_tenant_left_behind()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    let successor = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = sign_up("p49-acme").await?;
            work(&app).await;
            assert_eq!(status(&acme).await?, Some(Status::Ready));

            // Deleted without its database being dropped, and its primary key and key given to
            // a new tenant, which has a record attached before its provisioning starts.
            let (successor, _) = Box::pin(replace_in_one_transaction(acme, "p49-acme")).await?;
            ada().await?.attach(&successor).await?;
            work(&app).await;
            assert_eq!(status(&successor).await?, Some(Status::Stopped));

            Ok::<_, laravel::Error>(successor)
        })
        .await?;

    // Read by a release without provisioning: nothing was written into the database left behind.
    let without = shared
        .builder_providing(common::provisioning_provider())
        .create();
    without
        .scope(async || {
            assert!(members(&successor).await?.is_empty());
            Ok(())
        })
        .await
}

#[laravel::test(app = app)]
async fn a_tenant_created_where_another_left_its_rows_starts_with_none_of_them(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING_READY, "p50-acme", true);
    let acme = sign_up("p50-acme").await?;
    let ada = ada().await?;
    ada.attach(&acme).await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    acme.settings().put("plan", "gold").await?;
    let tried = ran("p50-acme", "on_ready");

    // Deleted by a query, without the model's events: its provisioning, attachment and settings
    // stay behind under its primary key. A tenant created through the model with that primary
    // key finds none of them.
    tenancy::central(async {
        db::table("tenants")
            .filter(col("id").eq(acme.id))
            .delete()
            .await
    })
    .await?;
    let globex = create!(Tenant {
        id: acme.id,
        slug: "p50-globex",
        name: "Globex"
    })
    .await?;
    assert_eq!(globex.id, acme.id);
    assert_eq!(status(&globex).await?, None);
    assert!(!ada.is_attached_to(&globex).await?);
    assert!(globex.try_run(names()).await.is_err());

    // Provisioned, it's set up afresh: Acme's `on_ready` never runs as it, and it has no copy of
    // Acme's record and none of its settings.
    set(&FAILING_READY, "p50-acme", false);
    let _ = tenancy::central(globex.provision()).await?;
    app.command("provisioning:dispatch --after=0 --notify-after=0")
        .await
        .assert_successful();
    work(&app).await;
    assert_eq!(status(&globex).await?, Some(Status::Ready));
    assert_eq!(ran("p50-acme", "on_ready"), tried);
    assert_eq!(ran("p50-globex", "on_ready"), 1);
    assert!(members(&globex).await?.is_empty());
    assert_eq!(globex.settings().get::<String>("plan").await?, None);

    Ok(())
}

#[laravel::test]
async fn an_on_ready_left_by_a_tenant_removed_without_its_events_never_runs_as_its_successor()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    let globex = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            set(&FAILING_READY, "p33-acme", true);
            let acme = sign_up("p33-acme").await?;
            work(&app).await;
            assert_eq!(status(&acme).await?, Some(Status::Ready));

            // The row is replaced by hand, without the model's events, so the provisioning stays
            // behind under its primary key.
            tenancy::central(async {
                db::table("tenants")
                    .filter(col("id").eq(acme.id))
                    .delete()
                    .await?;
                db::table("tenants")
                    .insert([values! {
                        id: acme.id,
                        slug: "p33-globex",
                        name: "Globex",
                        created_at: laravel::time::Timestamp::now(),
                        updated_at: laravel::time::Timestamp::now(),
                    }])
                    .await
            })
            .await?;
            let globex = tenant_named("p33-globex").await?.expect("globex");
            assert_eq!(globex.id, acme.id);

            // The provisioning left behind was recorded at another database: Globex is closed,
            // and can't take that provisioning for its own, or have its database made.
            assert!(globex.try_run(names()).await.is_err());
            assert!(globex.provision().await.is_err());
            assert!(globex.create_database().await.is_err());

            Ok::<_, laravel::Error>(globex)
        })
        .await?;
    // Built anyway, by a release without provisioning, and recorded as this primary key's.
    let without = shared
        .builder_providing(common::provisioning_provider())
        .create();
    without
        .scope(async || {
            globex.create_database().await?;
            globex.migrate().await.map(drop)
        })
        .await?;

    app.scope(async || {
        app.command("provisioning:dispatch --after=0 --notify-after=0")
            .await
            .assert_successful();
        work(&app).await;

        assert_eq!(ran("p33-globex", "on_ready"), 0);
        assert!(globex.try_run(names()).await.is_err());
        // Nor is it adopted with the provisioning that was Acme's.
        app.command("provisioning:adopt --tenant p33-globex")
            .await
            .assert_exit_code(1);
        assert!(globex.try_run(names()).await.is_err());
        // Done with, so it isn't dispatched again every minute.
        let notified: Option<Option<i64>> = tenancy::central(async {
            db::table("tenant_provisions")
                .value::<Option<i64>>("notified_at")
                .await
        })
        .await?;
        assert!(notified.flatten().is_some());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_ready_tenant_moved_with_a_copy_that_should_be_gone_never_opens_with_it()
-> laravel::Result<()> {
    let shared = Shared::new();
    let elsewhere = format!("{}p48_two", shared.prefix);
    let app = shared.app();
    let (moved, ada_id) = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = sign_up("p48-acme").await?;
            let ada = ada().await?;
            ada.attach(&acme).await?;
            work(&app).await;
            assert_eq!(members(&acme).await?, ["Ada"]);
            ada.detach(&acme).await?;
            assert!(members(&acme).await?.is_empty());

            tenancy::central(async {
                db::table("tenants")
                    .filter(col("id").eq(acme.id))
                    .update(values! { database: elsewhere.as_str() })
                    .await
            })
            .await?;
            let moved = tenant_named("p48-acme").await?.expect("acme");

            Ok::<_, laravel::Error>((moved, ada.id))
        })
        .await?;
    // Its data moved from a copy taken before Ada was detached.
    let without = shared
        .builder_providing(common::provisioning_provider())
        .create();
    without
        .scope(async || {
            moved.create_database().await?;
            moved.migrate().await?;
            moved
                .run(async {
                    db::table("members")
                        .insert([values! {
                            account_id: ada_id,
                            name: "Ada",
                            email: "ada@example.com",
                            created_at: laravel::time::Timestamp::now(),
                            updated_at: laravel::time::Timestamp::now(),
                        }])
                        .await
                })
                .await
                .map(drop)
        })
        .await?;

    app.scope(async || {
        app.command("provisioning:adopt --tenant p48-acme")
            .await
            .assert_successful();
        assert!(members(&moved).await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_record_detached_while_its_tenant_was_moved_away_is_gone_before_it_opens_back_home()
-> laravel::Result<()> {
    let shared = Shared::new();
    let elsewhere = format!("{}p55_two", shared.prefix);
    let app = shared.app();
    let (moved, ada_id) = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = sign_up("p55-acme").await?;
            let ada = ada().await?;
            ada.attach(&acme).await?;
            work(&app).await;
            assert_eq!(members(&acme).await?, ["Ada"]);

            tenancy::central(async {
                db::table("tenants")
                    .filter(col("id").eq(acme.id))
                    .update(values! { database: elsewhere.as_str() })
                    .await
            })
            .await?;
            let moved = tenant_named("p55-acme").await?.expect("acme");

            Ok::<_, laravel::Error>((moved, ada.id))
        })
        .await?;
    // Its data copied over, Ada with it.
    let without = shared
        .builder_providing(common::provisioning_provider())
        .create();
    without
        .scope(async || {
            moved.create_database().await?;
            moved.migrate().await?;
            moved
                .run(async {
                    db::table("members")
                        .insert([values! {
                            account_id: ada_id,
                            name: "Ada",
                            email: "ada@example.com",
                            created_at: laravel::time::Timestamp::now(),
                            updated_at: laravel::time::Timestamp::now(),
                        }])
                        .await
                })
                .await
                .map(drop)
        })
        .await?;

    app.scope(async || {
        // Detached while it's at the other database, where its copy goes.
        let ada = Account::query()
            .filter(col("id").eq(ada_id))
            .first()
            .await?
            .expect("Ada");
        ada.detach(&moved).await?;

        // Moved back home, where Ada's copy is still in place.
        tenancy::central(async {
            db::table("tenants")
                .filter(col("slug").eq("p55-acme"))
                .update(values! { database: None::<String> })
                .await
        })
        .await?;
        let home = tenant_named("p55-acme").await?.expect("acme");
        assert!(
            home.try_run(names()).await.is_err(),
            "closed until it's checked"
        );
        assert_eq!(status(&home).await?, Some(Status::NeedsAdoption));
        assert_eq!(home.provision().await?.status(), Status::NeedsAdoption);
        app.command("tenants:check --json")
            .await
            .assert_output_contains("needs-adoption");

        app.command("provisioning:adopt --tenant p55-acme")
            .await
            .assert_successful();
        assert_eq!(status(&home).await?, Some(Status::Ready));
        assert!(members(&home).await?.is_empty());

        Ok(())
    })
    .await
}

/// Whether the next listing of a tenant's copies first lets another process move `p62-acme`
/// home, detach Ada there, and move it back, once.
static DETACH_AT_HOME_WHILE_ADOPTING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[laravel::test]
async fn a_record_detached_elsewhere_while_its_tenant_is_adopted_is_gone_before_it_opens()
-> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    let shared = Shared::new();
    let elsewhere = format!("{}p62_two", shared.prefix);
    let app = shared.app();
    let (moved, ada_id) = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = sign_up("p62-acme").await?;
            let ada = ada().await?;
            ada.attach(&acme).await?;
            work(&app).await;
            assert_eq!(members(&acme).await?, ["Ada"]);

            tenancy::central(async {
                db::table("tenants")
                    .filter(col("id").eq(acme.id))
                    .update(values! { database: elsewhere.as_str() })
                    .await
            })
            .await?;
            let moved = tenant_named("p62-acme").await?.expect("acme");

            Ok::<_, laravel::Error>((moved, ada.id))
        })
        .await?;
    // Built where it moved to, its data copied over, Ada with it.
    let without = shared
        .builder_providing(common::provisioning_provider())
        .create();
    without
        .scope(async || {
            moved.create_database().await?;
            moved.migrate().await?;
            moved
                .run(async {
                    db::table("members")
                        .insert([values! {
                            account_id: ada_id,
                            name: "Ada",
                            email: "ada@example.com",
                            created_at: laravel::time::Timestamp::now(),
                            updated_at: laravel::time::Timestamp::now(),
                        }])
                        .await
                })
                .await
                .map(drop)
        })
        .await?;

    app.scope(async || {
        let other = Mutex::new(Some(shared.encode()));
        let moved_to = elsewhere.clone();
        // The check has put Ada's copy right where the tenant is, and is about to look for copies
        // no attachment accounts for. Another process moves the tenant home, detaches Ada
        // there, where the copy is removed and the attachment with it, and moves it back.
        db::manager().before_executing(move |query| {
            let listing = query.sql.starts_with("select")
                && query.sql.contains("members")
                && query.sql.contains("account_id")
                && !query.sql.contains("where");
            if !(listing && DETACH_AT_HOME_WHILE_ADOPTING.swap(false, Ordering::SeqCst)) {
                return Ok(());
            }
            let other = other
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("one detach");
            let moved_to = moved_to.clone();
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            let move_to = async |database: Option<&str>| {
                                tenancy::central(async {
                                    db::table("tenants")
                                        .filter(col("slug").eq("p62-acme"))
                                        .update(values! { database: database })
                                        .await
                                })
                                .await
                            };
                            move_to(None).await?;
                            let home = tenant_named("p62-acme").await?.expect("acme");
                            let ada = Account::query()
                                .filter(col("id").eq(ada_id))
                                .first()
                                .await?
                                .expect("Ada");
                            assert_eq!(ada.detach(&home).await?, 1);
                            move_to(Some(moved_to.as_str())).await.map(drop)
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")
            .map_err(|error| laravel::Error::msg(format!("the detach failed: {error:#}")))
        });
        DETACH_AT_HOME_WHILE_ADOPTING.store(true, Ordering::SeqCst);
        app.command("provisioning:adopt --tenant p62-acme")
            .await
            .assert_successful();
        assert!(
            !DETACH_AT_HOME_WHILE_ADOPTING.load(Ordering::SeqCst),
            "the race was run"
        );

        let there = tenant_named("p62-acme").await?.expect("acme");
        assert_eq!(status(&there).await?, Some(Status::Ready));
        let ada = Account::query()
            .filter(col("id").eq(ada_id))
            .first()
            .await?
            .expect("Ada");
        assert!(!ada.is_attached_to(&there).await?);
        assert!(members(&there).await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test(app = app)]
async fn a_record_detached_through_a_value_from_before_a_query_rename_keeps_its_tenant_closed(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // Its database is named in a column, so a new key leaves it where it is.
    let acme = db::transaction(async |_| {
        let tenant = create!(Tenant {
            slug: "p63-acme",
            name: "Acme",
            database: Some("p63_data".to_owned())
        })
        .await?;
        let _ = tenant.provision().await?;

        Ok(tenant)
    })
    .await?;
    let ada = ada().await?;
    ada.attach(&acme).await?;
    work(&app).await;
    assert_eq!(members(&acme).await?, ["Ada"]);

    let rename = |slug: &'static str| async move {
        tenancy::central(async {
            db::table("tenants")
                .filter(col("slug").is_in(["p63-acme", "p63-renamed"]))
                .update(values! { slug: slug })
                .await
        })
        .await
    };
    // Renamed by a query, then detached through a value from before, outside a transaction: the
    // copy's delivery finds no tenant under the key the value has.
    rename("p63-renamed").await?;
    assert_eq!(ada.detach(&acme).await?, 1);

    // Given its key back, it stays closed until it's checked, which removes Ada's copy.
    rename("p63-acme").await?;
    let home = tenant_named("p63-acme").await?.expect("acme");
    assert!(home.try_run(names()).await.is_err());
    assert_eq!(status(&home).await?, Some(Status::NeedsAdoption));
    app.command("provisioning:adopt --tenant p63-acme")
        .await
        .assert_successful();
    assert_eq!(status(&home).await?, Some(Status::Ready));
    assert!(members(&home).await?.is_empty());

    Ok(())
}

#[laravel::test(app = app)]
async fn a_tenant_renamed_whose_database_is_named_from_its_key_is_closed_until_its_database_moves(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let mut acme = sign_up("p64-acme").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));

    // Its database is named from its key, so the new key names another database, where nothing
    // was set up.
    acme.rename("p64-corp").await?;
    assert_eq!(acme.slug, "p64-corp");
    assert!(acme.try_run(names()).await.is_err());
    assert_eq!(status(&acme).await?, Some(Status::NeedsAdoption));
    app.command("provisioning:adopt --tenant p64-corp")
        .await
        .assert_exit_code(1);
    assert!(acme.try_run(names()).await.is_err());

    Ok(())
}

/// Whether the next read of a provisioning fails, as a delivery that never comes would.
static LOSE_DELIVERY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// As [`LOSE_DELIVERY`], for the test of a detach in an older transaction: each test that runs
/// at the same time has a flag of its own.
static LOSE_OLDER_DELIVERY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[laravel::test]
async fn a_detach_made_while_its_tenant_was_away_keeps_it_closed_back_home_even_undelivered()
-> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    let shared = Shared::new();
    let elsewhere = format!("{}p60_two", shared.prefix);
    let app = shared.app();
    let (moved, ada_id) = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = sign_up("p60-acme").await?;
            let ada = ada().await?;
            ada.attach(&acme).await?;
            work(&app).await;
            assert_eq!(members(&acme).await?, ["Ada"]);

            tenancy::central(async {
                db::table("tenants")
                    .filter(col("id").eq(acme.id))
                    .update(values! { database: elsewhere.as_str() })
                    .await
            })
            .await?;
            let moved = tenant_named("p60-acme").await?.expect("acme");

            Ok::<_, laravel::Error>((moved, ada.id))
        })
        .await?;
    let without = shared
        .builder_providing(common::provisioning_provider())
        .create();
    without
        .scope(async || {
            moved.create_database().await?;
            moved.migrate().await.map(drop)
        })
        .await?;

    app.scope(async || {
        // The delivery after the commit never reaches the provisioning, as when the process
        // stops right after the commit.
        db::manager().before_executing(|query| {
            if query.sql.starts_with("select")
                && query.sql.contains("tenant_provisions")
                && LOSE_DELIVERY.swap(false, Ordering::SeqCst)
            {
                return Err(laravel::Error::msg("the process stopped"));
            }
            Ok(())
        });
        let ada = Account::query()
            .filter(col("id").eq(ada_id))
            .first()
            .await?
            .expect("Ada");
        tenancy::central(db::transaction(async |_| {
            ada.detach(&moved).await?;
            LOSE_DELIVERY.store(true, Ordering::SeqCst);

            Ok(())
        }))
        .await?;
        assert!(
            !LOSE_DELIVERY.load(Ordering::SeqCst),
            "the delivery was lost"
        );

        // Moved back home, where Ada's copy is still in place.
        tenancy::central(async {
            db::table("tenants")
                .filter(col("slug").eq("p60-acme"))
                .update(values! { database: None::<String> })
                .await
        })
        .await?;
        let home = tenant_named("p60-acme").await?.expect("acme");
        assert!(
            home.try_run(names()).await.is_err(),
            "closed until it's checked"
        );
        assert_eq!(status(&home).await?, Some(Status::NeedsAdoption));

        app.command("provisioning:adopt --tenant p60-acme")
            .await
            .assert_successful();
        assert!(members(&home).await?.is_empty());

        Ok(())
    })
    .await
}

/// Runs on PostgreSQL and MySQL. SQLite lets one transaction write at a time, so the move can't
/// happen while the detach's transaction is open.
#[laravel::test]
async fn a_detach_in_a_transaction_older_than_its_tenants_move_still_closes_it_back_home()
-> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    if std::env::var("TENANCY_TEST_SERVER").is_err() {
        return Ok(());
    }
    let shared = Shared::new();
    let elsewhere = format!("{}p65_two", shared.prefix);
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = sign_up("p65-acme").await?;
        let ada = ada().await?;
        ada.attach(&acme).await?;
        work(&app).await;
        assert_eq!(members(&acme).await?, ["Ada"]);

        db::manager().before_executing(|query| {
            if query.sql.starts_with("select")
                && query.sql.contains("tenant_provisions")
                && LOSE_OLDER_DELIVERY.swap(false, Ordering::SeqCst)
            {
                return Err(laravel::Error::msg("the process stopped"));
            }
            Ok(())
        });
        let other = shared.encode();
        tenancy::central(db::transaction(async |_| {
            // The transaction has read the tenant at home, which MySQL's repeatable read keeps
            // answering ordinary reads with.
            let _ = tenant_named("p65-acme").await?;
            let _: u64 = db::table("tenant_provisions").count().await?;

            // Another process moves the tenant away and commits.
            let elsewhere = elsewhere.clone();
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            tenancy::central(async {
                                db::table("tenants")
                                    .filter(col("slug").eq("p65-acme"))
                                    .update(values! { database: elsewhere.as_str() })
                                    .await
                            })
                            .await
                            .map(drop)
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")?;

            // Detached in this transaction, whose delivery after the commit never comes.
            ada.detach(&acme).await?;
            LOSE_OLDER_DELIVERY.store(true, Ordering::SeqCst);

            Ok(())
        }))
        .await?;
        assert!(
            !LOSE_OLDER_DELIVERY.load(Ordering::SeqCst),
            "the delivery was lost"
        );

        // Moved back home, where Ada's copy is still in place.
        tenancy::central(async {
            db::table("tenants")
                .filter(col("slug").eq("p65-acme"))
                .update(values! { database: None::<String> })
                .await
        })
        .await?;
        let home = tenant_named("p65-acme").await?.expect("acme");
        assert!(
            home.try_run(names()).await.is_err(),
            "closed until it's checked"
        );
        assert_eq!(status(&home).await?, Some(Status::NeedsAdoption));
        app.command("provisioning:adopt --tenant p65-acme")
            .await
            .assert_successful();
        assert!(members(&home).await?.is_empty());

        Ok(())
    })
    .await
}

/// Runs on PostgreSQL and MySQL, as the test above does.
#[laravel::test]
async fn a_tenant_closed_after_a_transaction_began_isnt_let_in_by_it() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_err() {
        return Ok(());
    }
    let shared = Shared::new();
    let elsewhere = format!("{}p66_two", shared.prefix);
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = sign_up("p66-acme").await?;
        let ada = ada().await?;
        ada.attach(&acme).await?;
        work(&app).await;
        assert_eq!(members(&acme).await?, ["Ada"]);

        let other = shared.encode();
        let ada_id = ada.id;
        let let_in = tenancy::central(db::transaction(async |_| {
            // The transaction has read the tenant ready at home, which MySQL's repeatable read
            // keeps answering ordinary reads with.
            let _ = tenant_named("p66-acme").await?;
            let _: u64 = db::table("tenant_provisions").count().await?;

            // Another process moves the tenant away, detaches Ada there, which closes it until
            // it's checked, and moves it back home, where Ada's copy is still in place.
            let elsewhere = elsewhere.clone();
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            let move_to = async |database: Option<&str>| {
                                tenancy::central(async {
                                    db::table("tenants")
                                        .filter(col("slug").eq("p66-acme"))
                                        .update(values! { database: database })
                                        .await
                                })
                                .await
                            };
                            move_to(Some(elsewhere.as_str())).await?;
                            let away = tenant_named("p66-acme").await?.expect("acme");
                            let ada = Account::query()
                                .filter(col("id").eq(ada_id))
                                .first()
                                .await?
                                .expect("Ada");
                            ada.detach(&away).await?;
                            move_to(None).await.map(drop)
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")?;

            Ok(acme.try_run(names()).await.is_ok())
        }))
        .await?;

        assert!(!let_in, "let in with a copy that should be gone");
        let home = tenant_named("p66-acme").await?.expect("acme");
        assert_eq!(status(&home).await?, Some(Status::NeedsAdoption));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_on_ready_that_hadnt_run_never_runs_at_a_database_its_tenant_moved_to()
-> laravel::Result<()> {
    let shared = Shared::new();
    let elsewhere = format!("{}p56_two", shared.prefix);
    let app = shared.app();
    let moved = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            set(&FAILING_READY, "p56-acme", true);
            let acme = sign_up("p56-acme").await?;
            work(&app).await;
            assert_eq!(status(&acme).await?, Some(Status::Ready));

            tenancy::central(async {
                db::table("tenants")
                    .filter(col("id").eq(acme.id))
                    .update(values! { database: elsewhere.as_str() })
                    .await
            })
            .await?;

            Ok::<_, laravel::Error>(tenant_named("p56-acme").await?.expect("acme"))
        })
        .await?;
    // A database built there by hand, which the recipe never set up.
    let without = shared
        .builder_providing(common::provisioning_provider())
        .create();
    without
        .scope(async || {
            moved.create_database().await?;
            moved.migrate().await.map(drop)
        })
        .await?;

    app.scope(async || {
        app.command("provisioning:adopt --tenant p56-acme")
            .await
            .assert_successful();
        set(&FAILING_READY, "p56-acme", false);
        let before = ran("p56-acme", "on_ready");
        app.command("provisioning:dispatch --after=0 --notify-after=0")
            .await
            .assert_successful();
        work(&app).await;

        assert_eq!(ran("p56-acme", "on_ready"), before);
        assert!(moved.run(names()).await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test(app = app)]
async fn a_tenant_given_a_deleted_tenants_primary_key_and_database_by_hand_is_never_opened_on_it(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // Its database is named in a column, which the next tenant is given too.
    let acme = db::transaction(async |_| {
        let tenant = create!(Tenant {
            slug: "p51-acme",
            name: "Acme",
            database: Some("p51_data".to_owned())
        })
        .await?;
        let _ = tenant.provision().await?;

        Ok(tenant)
    })
    .await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    acme.run(async { create!(Project { name: "Secret" }).await })
        .await?;

    // Replaced by queries, without the model's events: its provisioning stays behind under its
    // primary key, recorded under its key, at the database the new tenant is given.
    tenancy::central(async {
        db::table("tenants")
            .filter(col("id").eq(acme.id))
            .delete()
            .await?;
        db::table("tenants")
            .insert([values! {
                id: acme.id,
                slug: "p51-globex",
                name: "Globex",
                database: "p51_data",
                created_at: laravel::time::Timestamp::now(),
                updated_at: laravel::time::Timestamp::now(),
            }])
            .await
    })
    .await?;
    let globex = tenant_named("p51-globex").await?.expect("globex");

    // Acme's provisioning isn't taken for Globex's, so Globex never opens on Acme's data.
    assert!(globex.try_run(names()).await.is_err());
    app.get("/whoami")
        .for_tenant(&globex)
        .await
        .assert_not_found();
    assert!(globex.provision().await.is_err());
    assert_eq!(status(&globex).await?, Some(Status::NeedsAdoption));
    app.command("provisioning:adopt --tenant p51-globex")
        .await
        .assert_exit_code(1);
    assert!(globex.try_run(names()).await.is_err());

    let recorded = || async {
        tenancy::central(async {
            db::table("tenant_provisions")
                .value::<String>("tenant_key")
                .await
        })
        .await
    };

    // A value kept from before Acme was removed names Globex's row now. Renaming it is refused,
    // so Globex isn't handed the provisioning recorded under Acme's key.
    let mut kept = acme.clone();
    assert!(kept.rename("p51-acme-new").await.is_err());
    assert!(tenant_named("p51-acme-new").await?.is_none());
    assert_eq!(recorded().await?.as_deref(), Some("p51-acme"));

    // An update through it writes the key, which nothing can stop, but takes nothing with it.
    let mut kept = acme.clone();
    assert!(
        update!(kept {
            slug: "p51-acme-new"
        })
        .await
        .is_err()
    );
    let globex = tenant_named("p51-acme-new")
        .await?
        .expect("globex, renamed");
    assert!(globex.try_run(names()).await.is_err());
    assert_eq!(status(&globex).await?, Some(Status::NeedsAdoption));
    assert_eq!(recorded().await?.as_deref(), Some("p51-acme"));

    // Renamed itself, it takes nothing recorded under Acme's key with it.
    let mut globex = globex;
    globex.rename("p51-globex-new").await?;
    assert!(globex.try_run(names()).await.is_err());
    assert_eq!(status(&globex).await?, Some(Status::NeedsAdoption));
    assert_eq!(recorded().await?.as_deref(), Some("p51-acme"));

    // Nor can it take Acme's key, under which Acme's provisioning is recorded, at the database
    // Globex was given: that would open Globex on Acme's data.
    assert!(globex.rename("p51-acme").await.is_err());
    assert_eq!(globex.slug, "p51-globex-new");
    assert!(tenant_named("p51-acme").await?.is_none());
    assert!(globex.try_run(names()).await.is_err());
    assert_eq!(status(&globex).await?, Some(Status::NeedsAdoption));
    assert_eq!(recorded().await?.as_deref(), Some("p51-acme"));

    Ok(())
}

#[laravel::test(app = app)]
async fn a_tenant_renamed_by_a_query_is_closed_until_it_is_given_its_key_back_and_renamed(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // Its database is named in a column, so a new key leaves it where it is.
    let acme = db::transaction(async |_| {
        let tenant = create!(Tenant {
            slug: "p52-acme",
            name: "Acme",
            database: Some("p52_data".to_owned())
        })
        .await?;
        let _ = tenant.provision().await?;

        Ok(tenant)
    })
    .await?;
    let ada = ada().await?;
    ada.attach(&acme).await?;
    work(&app).await;
    assert_eq!(members(&acme).await?, ["Ada"]);

    // Renamed by a query: nothing tells it from a tenant given Acme's primary key.
    let rename = |slug: &'static str| async move {
        tenancy::central(async {
            db::table("tenants")
                .filter(col("slug").is_in(["p52-acme", "p52-renamed"]))
                .update(values! { slug: slug })
                .await
        })
        .await
    };
    rename("p52-renamed").await?;
    let renamed = tenant_named("p52-renamed").await?.expect("renamed");
    assert!(renamed.try_run(names()).await.is_err());
    assert_eq!(status(&renamed).await?, Some(Status::NeedsAdoption));
    assert!(!ada.is_attached_to(&renamed).await?);
    app.command("tenants:check --json")
        .await
        .assert_output_contains("needs-adoption");

    // Saved through its model with another change, as it is now, the rename still isn't
    // followed: the model didn't make it.
    let mut saved = tenant_named("p52-renamed").await?.expect("renamed");
    update!(saved { name: "Acme Two" }).await?;
    assert_eq!(status(&saved).await?, Some(Status::NeedsAdoption));
    assert!(saved.try_run(names()).await.is_err());
    assert!(!ada.is_attached_to(&saved).await?);
    // Nor by a model loaded before the rename, saved with another change.
    let mut stale = acme.clone();
    update!(stale { name: "Acme Three" }).await?;
    assert_eq!(status(&saved).await?, Some(Status::NeedsAdoption));
    assert!(!ada.is_attached_to(&saved).await?);
    // Nor renamed from it: the row's key isn't the one it was loaded with.
    let mut stale = acme.clone();
    assert!(stale.rename("p52-other").await.is_err());
    assert_eq!(status(&saved).await?, Some(Status::NeedsAdoption));
    assert!(tenant_named("p52-other").await?.is_none());

    // Given its key back, then renamed, it's open, with its attachment.
    rename("p52-acme").await?;
    let mut back = tenant_named("p52-acme").await?.expect("acme");
    back.rename("p52-renamed").await?;
    assert_eq!(status(&back).await?, Some(Status::Ready));
    assert_eq!(members(&back).await?, ["Ada"]);
    assert!(ada.is_attached_to(&back).await?);

    Ok(())
}

#[laravel::test]
async fn a_ready_tenant_given_another_database_is_closed_until_it_is_checked_there()
-> laravel::Result<()> {
    let shared = Shared::new();
    let elsewhere = format!("{}p46_two", shared.prefix);
    let app = shared.app();
    let moved = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = sign_up("p46-acme").await?;
            work(&app).await;
            assert_eq!(status(&acme).await?, Some(Status::Ready));

            // Moved to a database nothing checked.
            tenancy::central(async {
                db::table("tenants")
                    .filter(col("id").eq(acme.id))
                    .update(values! { database: elsewhere.as_str() })
                    .await
            })
            .await?;
            let moved = tenant_named("p46-acme").await?.expect("acme");
            assert!(moved.try_run(names()).await.is_err());
            // A value loaded before the move isn't let in at the database the tenant has left.
            assert!(acme.try_run(names()).await.is_err());
            assert_eq!(status(&moved).await?, Some(Status::NeedsAdoption));
            app.get("/whoami")
                .for_tenant(&moved)
                .await
                .assert_not_found();
            // Not adopted where there's no database of its own.
            app.command("provisioning:adopt --tenant p46-acme")
                .await
                .assert_exit_code(1)
                .assert_error_output_contains("restore and migrate its database there");
            assert!(moved.try_run(names()).await.is_err());

            Ok::<_, laravel::Error>(moved)
        })
        .await?;
    // Its database is made at the new place, by a release without provisioning.
    let without = shared
        .builder_providing(common::provisioning_provider())
        .create();
    without
        .scope(async || {
            moved.create_database().await?;
            moved.migrate().await.map(drop)
        })
        .await?;

    app.scope(async || {
        // Checked there, it opens again, with the provisioning it had.
        let before = moved.provisioning().await?.expect("a provisioning");
        app.command("provisioning:adopt --tenant p46-acme")
            .await
            .assert_successful();
        assert_eq!(moved.try_run(names()).await??, Vec::<String>::new());
        let after = moved.provisioning().await?.expect("a provisioning");
        assert_eq!(after.id(), before.id());
        assert_eq!(after.status(), Status::Ready);

        Ok(())
    })
    .await
}

/// Whether `query` makes the database, schema or role of a tenant whose key holds `key`, or on
/// SQLite, where the connection that first opens a file makes it, any tenant's.
fn makes_database(query: &db::QueryInfo, key: &str) -> bool {
    ((query.sql.starts_with("CREATE DATABASE")
        || query.sql.starts_with("CREATE SCHEMA")
        || query.sql.starts_with("CREATE ROLE"))
        && query.sql.contains(key))
        || (query.connection == "on-demand" && query.sql == "SELECT 1")
}

/// Whether `query` reads a provisioning.
fn reads_provisioning(query: &db::QueryInfo) -> bool {
    query.read && query.sql.contains("tenant_provisions")
}

/// Once `p34-acme`'s database has been made: whether the next read of its provisioning first
/// lets another process mark it ready.
static READY_ONCE_MADE: Mutex<(bool, bool)> = Mutex::new((false, false));

#[laravel::test]
async fn a_database_made_as_its_provisioning_became_ready_meanwhile_is_kept() -> laravel::Result<()>
{
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = sign_up("p34-acme").await?;
        // The worker has made the database, and is about to check again that its run may go on.
        // Another process marks the provisioning ready in between.
        let other = std::sync::Mutex::new(Some(shared.encode()));
        db::manager().before_executing(move |query| {
            let mut state = READY_ONCE_MADE
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let (armed, made) = &mut *state;
            if *armed && makes_database(query, "p34") {
                *made = true;
            }
            if !(*armed && *made && reads_provisioning(query)) {
                return Ok(());
            }
            *armed = false;
            drop(state);
            let other = other
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("one change");
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            tenancy::central(async {
                                db::table("tenant_provisions")
                                    .update(values! { state: "ready" })
                                    .await
                            })
                            .await
                            .map(drop)
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")
            .map_err(|error| laravel::Error::msg(format!("the change failed: {error:#}")))
        });
        *READY_ONCE_MADE
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = (true, false);
        work(&app).await;

        assert_eq!(
            *READY_ONCE_MADE
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            (false, true),
            "the race was run"
        );
        // A ready tenant's database is never dropped from under it.
        assert_eq!(status(&acme).await?, Some(Status::Ready));
        assert!(!places_named("p34-acme").await?.is_empty());

        Ok(())
    })
    .await
}

/// Once `p35-acme`'s database has been made: whether reads of provisionings fail, how many of
/// them have, and whether its database was still there once the worker had done with them.
static UNREADABLE_ONCE_MADE: Mutex<(bool, bool, u32, Option<bool>)> =
    Mutex::new((false, false, 0, None));

#[laravel::test]
async fn a_database_made_while_its_provisioning_cant_be_read_is_kept() -> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = sign_up("p35-acme").await?;
        // Once the worker has made the database, the central database doesn't answer two reads
        // of the provisioning: whether the run may go on, and whether it was cancelled. Another
        // process then looks for the database, as the worker records the step's failure.
        let other = std::sync::Mutex::new(Some(shared.encode()));
        db::manager().before_executing(move |query| {
            let mut state = UNREADABLE_ONCE_MADE
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let (armed, made, failures, _) = &mut *state;
            if !*armed {
                return Ok(());
            }
            if makes_database(query, "p35") {
                *made = true;
            }
            if !*made {
                return Ok(());
            }
            if reads_provisioning(query) && *failures < 2 {
                *failures += 1;
                return Err(laravel::Error::msg("the central database didn't answer"));
            }
            // The step's failure being recorded: whatever the worker did about the database is
            // done.
            if *failures < 2 || !query.sql.contains("workflow_") {
                return Ok(());
            }
            *armed = false;
            drop(state);
            let other = other
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("one look");
            let present = std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || -> laravel::Result<bool> {
                            Ok(!places_named("p35-acme").await?.is_empty())
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")
            .map_err(|error| laravel::Error::msg(format!("the look failed: {error:#}")))?;
            UNREADABLE_ONCE_MADE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .3 = Some(present);

            Ok(())
        });
        *UNREADABLE_ONCE_MADE
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = (true, false, 0, None);
        work(&app).await;

        let (_, made, failures, present) = std::mem::take(
            &mut *UNREADABLE_ONCE_MADE
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        assert!(made && failures == 2, "the reads failed");
        // Nothing is dropped on a guess.
        assert_eq!(present, Some(true), "the database was kept");
        if status(&acme).await? == Some(Status::Failed) {
            assert!(
                acme.provisioning()
                    .await?
                    .expect("a provisioning")
                    .retry()
                    .await?
            );
        }
        app.travel(1.hours());
        work(&app).await;
        assert_eq!(status(&acme).await?, Some(Status::Ready));
        let mut projects = acme.run(names()).await?;
        projects.sort();
        assert_eq!(projects, ["administrator", "defaults", "ready"]);

        Ok(())
    })
    .await
}

/// Whether the next write that makes a provisioning ready first lets another process detach a
/// record from `p36-acme`, once; and that process, which may still be waiting to.
static DETACH_AS_IT_OPENS: Mutex<(bool, Option<Process>)> = Mutex::new((false, None));

#[laravel::test]
async fn a_record_detached_as_its_tenant_is_made_ready_never_opens_it_with_the_copy()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = sign_up("p36-acme").await?;
        let ada = ada().await?;
        ada.attach(&acme).await?;

        // Everything's checked, and the provisioning is being marked ready. Another process
        // detaches Ada, and its copy isn't removed yet. The tenant may open before the detach,
        // which is then a ready tenant's, as any other; never after it, with the copy still in.
        let other = std::sync::Mutex::new(Some(shared.encode()));
        let committed_first = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = std::sync::Arc::clone(&committed_first);
        db::manager().before_executing(move |query| {
            let opening = query.sql.starts_with("update")
                && query.sql.contains("tenant_provisions")
                && query.sql.contains("notified_at")
                && query.sql.contains("run_id");
            let mut state = DETACH_AS_IT_OPENS
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !(opening && state.0) {
                return Ok(());
            }
            state.0 = false;
            let other = other
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("one detach");
            let (done, finished) = std::sync::mpsc::channel();
            state.1 = Some(std::thread::spawn(move || {
                let detached = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            tenancy::central(async {
                                db::table("tenant_resources")
                                    .update(values! {
                                        detached_at: laravel::now().timestamp().as_second()
                                    })
                                    .await
                            })
                            .await
                            .map(drop)
                        })
                        .await
                    });
                let _ = done.send(());

                detached
            }));
            drop(state);
            // Waits a while for the detach, which a lock on the attachment holds back until the
            // tenant is open.
            if finished
                .recv_timeout(std::time::Duration::from_millis(1500))
                .is_ok()
            {
                seen.store(true, std::sync::atomic::Ordering::SeqCst);
            }

            Ok(())
        });
        DETACH_AS_IT_OPENS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0 = true;
        work(&app).await;
        let detach = std::mem::take(
            &mut *DETACH_AS_IT_OPENS
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let detach = detach.1.expect("the race was run");

        let ready = status(&acme).await? == Some(Status::Ready);
        let with_the_copy = ready && !members(&acme).await?.is_empty();
        assert!(
            !(committed_first.load(std::sync::atomic::Ordering::SeqCst) && with_the_copy),
            "the tenant opened with the copy of a record detached before it did"
        );
        // The detach was held back, not lost: it goes through once the tenant is open, or, on
        // SQLite, gives up waiting for the tenant's opening to end.
        if let Err(error) = detach.join().expect("the other process finished") {
            assert!(
                format!("{error:#}").contains("locked"),
                "the detach failed: {error:#}"
            );
        }

        Ok(())
    })
    .await
}

/// Another process a test starts, and joins.
type Process = std::thread::JoinHandle<laravel::Result<()>>;

/// Whether the next write that records an adopted tenant first lets another process give the
/// tenant `.1` the database `.2`, once; and that process, which may still be waiting to.
static MOVE_AS_ADOPTED: Mutex<(bool, &str, &str, Option<Process>)> =
    Mutex::new((false, "", "", None));

#[laravel::test]
async fn a_tenant_moved_as_it_is_adopted_is_never_opened_at_a_database_nothing_checked()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // Made before provisioning was turned on: built, with no provisioning.
        let acme = sign_up("p37-acme").await?;
        let globex = sign_up("p37-globex").await?;
        work(&app).await;
        tenancy::central(async { db::table("tenant_provisions").delete().await }).await?;

        // The tenant is checked, and is being recorded as ready. Another process gives it
        // another database: one that was never built, or a name no tenant may have. The tenant
        // may be adopted before the move, which is then a ready tenant's, as any other; never
        // after it.
        let other = std::sync::Mutex::new(shared.encode());
        let committed_first = std::sync::Arc::new(Mutex::new(HashSet::<String>::new()));
        let seen = std::sync::Arc::clone(&committed_first);
        db::manager().before_executing(move |query| {
            let recording =
                query.sql.starts_with("insert") && query.sql.contains("tenant_provisions");
            let mut state = MOVE_AS_ADOPTED
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !(recording && state.0) {
                return Ok(());
            }
            state.0 = false;
            let (slug, database) = (state.1, state.2);
            let other = other.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let (done, finished) = std::sync::mpsc::channel();
            state.3 = Some(std::thread::spawn(move || {
                let moved = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            tenancy::central(async {
                                db::table("tenants")
                                    .filter(col("slug").eq(slug))
                                    .update(values! { database: database })
                                    .await
                            })
                            .await
                            .map(drop)
                        })
                        .await
                    });
                let _ = done.send(());

                moved
            }));
            drop(state);
            // Waits a while for the move, which a lock on the tenant's row holds back until the
            // tenant is adopted.
            if finished
                .recv_timeout(std::time::Duration::from_millis(1500))
                .is_ok()
            {
                seen.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(slug.to_owned());
            }

            Ok(())
        });

        for (tenant, slug, database) in [
            (&acme, "p37-acme", "p37_elsewhere"),
            (&globex, "p37-globex", "Not A Name!"),
        ] {
            *MOVE_AS_ADOPTED
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = (true, slug, database, None);
            let _ = app
                .command(&format!("provisioning:adopt --tenant {slug}"))
                .await;
            let mover = std::mem::take(
                &mut *MOVE_AS_ADOPTED
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
            )
            .3
            .expect("the race was run");

            let moved_first = committed_first
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(slug);
            // Read from the table: the tenant's handle is refused once the move goes through,
            // as it no longer names the tenant as it is. Adopting records it ready but closed,
            // with copies to put right, before it opens it.
            let recorded: Vec<(String, Option<i64>)> = tenancy::central(async {
                db::table("tenant_provisions")
                    .select(["state", "unsynced_at"])
                    .filter(col("tenant_id").eq(tenant.id.to_string()))
                    .get()
                    .await
            })
            .await?;
            let ready = matches!(recorded.as_slice(), [(state, None)] if state == "ready");
            assert!(
                !(moved_first && ready),
                "{slug} was opened at a database nothing checked"
            );
            // The move was held back, not lost: it goes through once the tenant is adopted, or,
            // on SQLite, gives up waiting for the adoption to end.
            if let Err(error) = mover.join().expect("the other process finished") {
                assert!(
                    format!("{error:#}").contains("locked"),
                    "the move failed: {error:#}"
                );
            }
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenant_migration_deployed_while_a_provisioning_waits_is_run_before_the_tenant_opens()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    let acme = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            set(&FAILING, "p38-acme", true);
            let acme = sign_up("p38-acme").await?;
            work(&app).await;
            assert_eq!(status(&acme).await?, Some(Status::Failed));

            Ok::<_, laravel::Error>(acme)
        })
        .await?;

    // The next release adds a tenant migration, and the provisioning is retried there. Its
    // database was built before the migration existed.
    let mut migrations = common::test_tenant_migrations();
    migrations.add(later_tenant_migrations());
    let released = shared
        .builder_providing(
            common::provisioning_provider()
                .migrations(migrations)
                .provision_with::<Onboard>(),
        )
        .create();
    released
        .scope(async || {
            set(&FAILING, "p38-acme", false);
            assert!(
                acme.provisioning()
                    .await?
                    .expect("a provisioning")
                    .retry()
                    .await?
            );
            work(&released).await;

            assert_eq!(status(&acme).await?, Some(Status::Ready));
            let invoices = acme
                .run(async { db::table("invoices").count().await })
                .await?;
            assert_eq!(invoices, 0);

            Ok(())
        })
        .await
}

/// Whether the next check that a tenant is still due to close first lets another process
/// provision it, once; and that process, which may still be waiting to.
static PROVISION_AS_PRUNED: Mutex<(bool, Option<Process>)> = Mutex::new((false, None));

#[laravel::test]
async fn a_tenant_provisioned_as_it_is_pruned_is_either_deleted_first_or_kept()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // A tenant due to close, with no provisioning: made before provisioning was turned on.
        let mut acme = create!(Tenant {
            slug: "p39-acme",
            name: "Acme"
        })
        .await?;
        acme.close_in(1.days()).await?;
        app.travel(2.days());

        // `tenants:prune` has begun deleting the tenant, and is checking it's still due.
        // Another process provisions it then. On MySQL, whose reads in a transaction answer from
        // the snapshot its first read took, the delete must still see the provisioning.
        let other = std::sync::Mutex::new(Some(shared.encode()));
        db::manager().before_executing(move |query| {
            // The claim, about to record the teardown with the tenant's row locked.
            let still_due =
                query.sql.contains("tenant_deprovisions") && query.sql.starts_with("insert");
            let mut state = PROVISION_AS_PRUNED
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !(still_due && state.0) {
                return Ok(());
            }
            state.0 = false;
            let other = other
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("one provisioning");
            let (done, finished) = std::sync::mpsc::channel();
            state.1 = Some(std::thread::spawn(move || {
                let provisioned = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            let acme = tenancy::central(
                                Tenant::query().filter(Tenant::slug.eq("p39-acme")).first(),
                            )
                            .await?
                            .expect("acme");
                            acme.provision().await.map(drop)
                        })
                        .await
                    });
                let _ = done.send(());

                provisioned
            }));
            drop(state);
            // Waits a while for the provisioning, which the lock on the tenant's row holds back
            // until the delete is done.
            let _ = finished.recv_timeout(std::time::Duration::from_millis(1500));

            Ok(())
        });
        PROVISION_AS_PRUNED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0 = true;
        let _ = app.command("tenants:prune").await;
        let provisioning = std::mem::take(
            &mut *PROVISION_AS_PRUNED
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
        .1
        .expect("the race was run");
        let provisioned = provisioning.join().expect("the other process finished");

        // Provisioned, it's kept, with its provisioning. Deleted, nothing provisioned it.
        let kept =
            tenancy::central(Tenant::query().filter(Tenant::slug.eq("p39-acme")).count()).await?;
        if provisioned.is_ok() {
            assert_eq!(kept, 1, "a tenant was deleted from under its provisioning");
            assert_eq!(status(&acme).await?, Some(Status::Pending));
        } else {
            assert_eq!(kept, 0);
            assert_eq!(provisions().await?, 0);
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn provisioning_works_with_strict_mode_where_work_has_to_say_where_it_runs()
-> laravel::Result<()> {
    let app = common::create_from(
        common::configure_providing(common::provisioning_provider().provision_with::<Onboard>())
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
                ("TENANCY_STRICT", "true"),
            ]),
    );
    app.scope(async || {
        app.command("migrate --database central --force")
            .await
            .assert_successful();
        let acme = tenancy::central(sign_up("p40-acme")).await?;
        assert_eq!(status(&acme).await?, Some(Status::Pending));

        work(&app).await;

        assert_eq!(status(&acme).await?, Some(Status::Ready));
        let mut projects = acme.run(names()).await?;
        projects.sort();
        assert_eq!(projects, ["administrator", "defaults", "ready"]);
        assert!(tenancy::central(names()).await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test(app = app)]
async fn a_handle_kept_past_its_tenant_never_reaches_the_provisioning_of_one_given_its_primary_key(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p42-acme").await?;
    let kept = tenant_named("p42-acme").await?.expect("acme");

    // Acme is deleted, and a new tenant is given its primary key and set up.
    let (globex, operation) = Box::pin(replace_in_one_transaction(acme, "p42-globex")).await?;

    // The handle kept from before can neither read, cancel nor start the new tenant's setup.
    assert!(kept.provisioning().await.is_err());
    assert!(kept.provision().await.is_err());
    let provisioning = globex.provisioning().await?.expect("a provisioning");
    assert_eq!(provisioning.id(), operation);
    assert_eq!(provisioning.status(), Status::Pending);
    assert_eq!(provisions().await?, 1);

    // Nor can it set up a new tenant given its primary key that has no provisioning yet, under
    // the old key and database.
    let initech = create!(Tenant {
        slug: "p42-initech",
        name: "Initech"
    })
    .await?;
    let kept = tenant_named("p42-initech").await?.expect("initech");
    let id = initech.id;
    initech.delete().await?;
    let hooli = create!(Tenant {
        id,
        slug: "p42-hooli",
        name: "Hooli"
    })
    .await?;
    assert!(kept.provision().await.is_err());
    assert_eq!(status(&hooli).await?, None);
    assert_eq!(provisions().await?, 1);

    // A handle kept past its tenant's deletion, with no tenant given its primary key since,
    // finds no provisioning.
    let kept = tenant_named("p42-globex").await?.expect("globex");
    assert!(provisioning.cancel().await?);
    globex.delete().await?;
    assert!(kept.provisioning().await?.is_none());

    Ok(())
}

/// Whether the next delete of a provisioning first lets another process forget `p43-acme`'s
/// provisioning, and give its primary key to a tenant it provisions, once.
static SUCCEED_AS_FORGOTTEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[laravel::test]
async fn an_on_ready_cleaning_up_after_a_deleted_tenant_leaves_its_successors_provisioning_alone()
-> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        set(&FAILING_READY, "p43-acme", true);
        let acme = sign_up("p43-acme").await?;
        work(&app).await;
        assert_eq!(status(&acme).await?, Some(Status::Ready));
        // The row goes without its model's events, so its provisioning stays behind, and its
        // `on_ready` is dispatched again.
        tenancy::central(async {
            db::table("tenants")
                .filter(col("id").eq(acme.id))
                .delete()
                .await
        })
        .await?;

        // `on_ready` has found no tenant, and is about to forget the provisioning. Meanwhile
        // another process forgets it, and gives the primary key to a new tenant it provisions.
        let other = std::sync::Mutex::new(Some(shared.encode()));
        let id = acme.id;
        db::manager().before_executing(move |query| {
            let forgetting =
                query.sql.starts_with("delete") && query.sql.contains("tenant_provisions");
            if !(forgetting && SUCCEED_AS_FORGOTTEN.swap(false, Ordering::SeqCst)) {
                return Ok(());
            }
            let other = other
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("one successor");
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            tenancy::central(async {
                                db::table("tenant_provisions").delete().await.map(drop)
                            })
                            .await?;
                            let globex = create!(Tenant {
                                id,
                                slug: "p43-globex",
                                name: "Globex"
                            })
                            .await?;
                            globex.provision().await.map(drop)
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")
            .map_err(|error| laravel::Error::msg(format!("the successor failed: {error:#}")))
        });
        SUCCEED_AS_FORGOTTEN.store(true, Ordering::SeqCst);
        app.command("provisioning:dispatch --after=0 --notify-after=0")
            .await
            .assert_successful();
        work(&app).await;

        assert!(
            !SUCCEED_AS_FORGOTTEN.load(Ordering::SeqCst),
            "the race was run"
        );
        let globex = tenant_named("p43-globex").await?.expect("globex");
        assert!(
            globex.provisioning().await?.is_some(),
            "the successor's provisioning is kept"
        );

        Ok(())
    })
    .await
}

/// Runs `work` in another process sharing `shared`'s databases, and waits up to `wait` for it:
/// whether it finished in that time, and the process, to join.
fn in_another_process<F>(shared: &Shared, wait: std::time::Duration, work: F) -> (bool, Process)
where
    F: FnOnce() -> std::pin::Pin<Box<dyn std::future::Future<Output = laravel::Result<()>>>>
        + Send
        + 'static,
{
    let other = shared.encode();
    let (done, finished) = std::sync::mpsc::channel();
    let process = std::thread::spawn(move || {
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
            .block_on(async {
                let app = Shared::decode(&other).app();
                app.scope(async || work().await).await
            });
        let _ = done.send(());

        result
    });

    (finished.recv_timeout(wait).is_ok(), process)
}

#[laravel::test]
async fn an_attachment_made_while_its_tenant_is_deleted_never_reaches_one_given_its_primary_key()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = create!(Tenant {
            slug: "p44-acme",
            name: "Acme"
        })
        .await?;
        let id = acme.id;
        create!(Account {
            name: "Ada",
            email: "ada@example.com",
            plan: "free",
        })
        .await?;

        // The transaction that deletes Acme, and gives its primary key to Globex, has already
        // read, which on MySQL fixes its snapshot. Another process attaches Ada to Acme then.
        let attacher = Box::pin(db::transaction(async |_| {
            let _ = Tenant::query().count().await?;
            let (_, attacher) =
                in_another_process(&shared, std::time::Duration::from_millis(1500), || {
                    Box::pin(async {
                        let acme = tenancy::central(
                            Tenant::query().filter(Tenant::slug.eq("p44-acme")).first(),
                        )
                        .await?
                        .expect("acme");
                        let ada = tenancy::central(Account::query().first())
                            .await?
                            .expect("ada");
                        ada.attach(&acme).await
                    })
                });
            acme.delete().await?;
            create!(Tenant {
                id,
                slug: "p44-globex",
                name: "Globex"
            })
            .await?;

            Ok(attacher)
        }))
        .await?;
        // Ada's attachment lands before the delete, and goes with it, or after, and is refused.
        let _ = attacher.join().expect("the other process finished");

        let globex = tenant_named("p44-globex").await?.expect("globex");
        let ada = tenancy::central(Account::query().first())
            .await?
            .expect("ada");
        assert!(!ada.is_attached_to(&globex).await?);
        let left = tenancy::central(async { db::table("tenant_resources").count().await }).await?;
        assert_eq!(left, 0, "Acme's attachment is never left for Globex");

        Ok(())
    })
    .await
}

/// Whether the next write that makes a provisioning ready first lets another process attach a
/// record to `p45-acme`, once; whether that attachment was made before the write; and that
/// process, which may still be waiting to.
static ATTACH_AS_IT_OPENS: Mutex<(bool, bool, Option<Process>)> = Mutex::new((false, false, None));

#[laravel::test]
async fn a_record_attached_as_its_tenant_is_made_ready_waits_for_it_to_open() -> laravel::Result<()>
{
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = sign_up("p45-acme").await?;
        ada().await?;

        // Everything's checked, and the provisioning is being marked ready. Another process
        // attaches Ada. Made before the tenant opens, it would open without a check that her copy
        // is in place; so it waits, and is a ready tenant's, as any other.
        let shared_for_hook = shared.encode();
        db::manager().before_executing(move |query| {
            let opening = query.sql.starts_with("update")
                && query.sql.contains("tenant_provisions")
                && query.sql.contains("notified_at")
                && query.sql.contains("run_id");
            let mut state = ATTACH_AS_IT_OPENS
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !(opening && state.0) {
                return Ok(());
            }
            state.0 = false;
            drop(state);
            let (finished, process) = in_another_process(
                &Shared::decode(&shared_for_hook),
                std::time::Duration::from_millis(1500),
                || {
                    Box::pin(async {
                        let acme = tenancy::central(
                            Tenant::query().filter(Tenant::slug.eq("p45-acme")).first(),
                        )
                        .await?
                        .expect("acme");
                        let ada = tenancy::central(Account::query().first())
                            .await?
                            .expect("ada");
                        ada.attach(&acme).await
                    })
                },
            );
            let mut state = ATTACH_AS_IT_OPENS
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.1 = finished;
            state.2 = Some(process);

            Ok(())
        });
        ATTACH_AS_IT_OPENS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0 = true;
        work(&app).await;
        let (_, attached_first, process) = std::mem::take(
            &mut *ATTACH_AS_IT_OPENS
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let process = process.expect("the race was run");

        let ready = status(&acme).await? == Some(Status::Ready);
        assert!(
            !(attached_first && ready),
            "a record was attached between the last check and the tenant opening"
        );
        // The attachment was held back, not lost: it goes through once the tenant is open, with
        // its copy, or, on SQLite, gives up waiting for the opening to end.
        match process.join().expect("the other process finished") {
            Ok(()) => assert_eq!(members(&acme).await?, ["Ada"]),
            Err(error) => assert!(
                format!("{error:#}").contains("locked"),
                "the attach failed: {error:#}"
            ),
        }

        Ok(())
    })
    .await
}

/// Creates a tenant whose database is named in a column, so a new key leaves it where it is, and
/// provisions it, in one transaction.
async fn sign_up_with_database(slug: &str, database: &str) -> laravel::Result<Tenant> {
    let (slug, database) = (slug.to_owned(), database.to_owned());
    db::transaction(async move |_| {
        let tenant = create!(Tenant {
            slug: slug,
            name: "Named",
            database: Some(database)
        })
        .await?;
        let _ = tenant.provision().await?;

        Ok(tenant)
    })
    .await
}

/// The key the tenant's provisioning is recorded under.
async fn recorded_key(tenant: &Tenant) -> laravel::Result<Option<String>> {
    let id = tenant.id.to_string();
    tenancy::central(async move {
        db::table("tenant_provisions")
            .filter(col("tenant_id").eq(id))
            .value::<String>("tenant_key")
            .await
    })
    .await
}

#[laravel::test(app = app)]
async fn a_rename_from_a_tenants_work_is_made_in_the_central_database_and_undone_there(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p67-acme").await?;
    let globex = sign_up_with_database("p67-globex", "p67_globex").await?;
    work(&app).await;
    assert_eq!(status(&globex).await?, Some(Status::Ready));

    // Renamed from Acme's work, where the default connection is Acme's: the rename's writes
    // are central, so they must be undone with the rest when the model's hook refuses the key.
    let mut kept = tenant_named("p67-globex").await?.expect("globex");
    let refused = acme
        .run(async move { kept.rename("refused-p67").await })
        .await;
    let error = refused.expect_err("the model refuses the key");
    assert!(
        error.to_string().contains("the model refused the key"),
        "{error}"
    );

    assert!(tenant_named("refused-p67").await?.is_none());
    let globex = tenant_named("p67-globex")
        .await?
        .expect("globex keeps its key");
    assert_eq!(recorded_key(&globex).await?.as_deref(), Some("p67-globex"));
    assert_eq!(status(&globex).await?, Some(Status::Ready));
    assert!(globex.run(names()).await.is_ok());

    // A rename from Acme's work that the model accepts is made and followed.
    let mut kept = globex.clone();
    let renamed = acme
        .run(async move {
            kept.rename("p67-renamed").await?;
            Ok::<_, laravel::Error>(kept)
        })
        .await?;
    assert_eq!(renamed.slug, "p67-renamed");
    assert!(tenant_named("p67-globex").await?.is_none());
    assert_eq!(
        recorded_key(&renamed).await?.as_deref(),
        Some("p67-renamed")
    );
    assert_eq!(status(&renamed).await?, Some(Status::Ready));
    assert!(renamed.run(names()).await.is_ok());

    Ok(())
}

#[laravel::test(app = app)]
async fn a_rename_the_models_hook_undoes_renames_nothing(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p68-acme").await?;
    work(&app).await;

    let mut renaming = tenant_named("p68-acme").await?.expect("acme");
    renaming.rename("undone-p68").await?;

    assert_eq!(renaming.slug, "p68-acme");
    assert!(tenant_named("undone-p68").await?.is_none());
    assert_eq!(recorded_key(&acme).await?.as_deref(), Some("p68-acme"));
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert!(acme.run(names()).await.is_ok());

    Ok(())
}

#[laravel::test(app = app)]
async fn a_rename_follows_the_key_the_models_hook_gives(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up_with_database("p69-acme", "p69_acme").await?;
    work(&app).await;

    let mut renaming = tenant_named("p69-acme").await?.expect("acme");
    renaming.rename("hooked-p69").await?;

    assert_eq!(renaming.slug, "hooked-p69-final");
    assert!(tenant_named("hooked-p69").await?.is_none());
    assert_eq!(
        recorded_key(&acme).await?.as_deref(),
        Some("hooked-p69-final")
    );
    assert_eq!(status(&renaming).await?, Some(Status::Ready));
    assert!(renaming.run(names()).await.is_ok());

    Ok(())
}

/// An `Updated` listener that runs after commit, and fails for a tenant renamed to a key
/// starting `failing-`, or named `Reviewed`.
async fn fails_after_a_rename(
    event: laravel::event::Event<laravel::model::Updated<Tenant>>,
) -> laravel::Result<()> {
    if event.model.slug.starts_with("failing-") || event.model.name == "Reviewed" {
        return Err(laravel::Error::msg("the listener failed"));
    }

    Ok(())
}

fn failing_after_commit() -> Application {
    common::create_from(
        common::configure_providing(common::provisioning_provider().provision_with::<Onboard>())
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
            ])
            .with_events(|events, _| {
                events.listen(fails_after_a_rename);
            }),
    )
}

#[laravel::test(app = failing_after_commit)]
async fn a_rename_whose_listener_fails_after_commit_is_still_followed_and_says_so(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up_with_database("p70-acme", "p70_acme").await?;
    work(&app).await;

    let mut renaming = tenant_named("p70-acme").await?.expect("acme");
    let error = renaming
        .rename("failing-p70")
        .await
        .expect_err("the listener's error");
    assert!(error.is::<db::AfterCommitError>(), "{error}");

    // Committed: the value, the row and the provisioning all have the new key.
    assert_eq!(renaming.slug, "failing-p70");
    assert!(tenant_named("p70-acme").await?.is_none());
    assert_eq!(recorded_key(&acme).await?.as_deref(), Some("failing-p70"));
    assert_eq!(status(&renaming).await?, Some(Status::Ready));
    assert!(renaming.run(names()).await.is_ok());

    Ok(())
}

#[laravel::test(app = app)]
async fn a_rename_whose_model_hook_picks_a_deleted_tenants_key_never_opens_on_its_data(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // Under a key the test model's `updating` hook gives a rename to `hooked-p72`.
    let acme = sign_up_with_database("hooked-p72-final", "p72_data").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    acme.run(async { create!(Project { name: "Secret" }).await })
        .await?;
    tenancy::central(async {
        db::table("tenants")
            .filter(col("id").eq(acme.id))
            .delete()
            .await?;
        db::table("tenants")
            .insert([values! {
                id: acme.id,
                slug: "p72-globex",
                name: "Globex",
                database: "p72_data",
                created_at: laravel::time::Timestamp::now(),
                updated_at: laravel::time::Timestamp::now(),
            }])
            .await
    })
    .await?;
    let mut globex = tenant_named("p72-globex").await?.expect("globex");
    assert!(globex.try_run(names()).await.is_err());

    // Asked for a key of its own, it's given Acme's by the hook, so it's refused.
    assert!(globex.rename("hooked-p72").await.is_err());
    assert_eq!(globex.slug, "p72-globex");
    assert!(tenant_named("hooked-p72-final").await?.is_none());
    assert_eq!(
        recorded_key(&globex).await?.as_deref(),
        Some("hooked-p72-final")
    );
    assert!(globex.try_run(names()).await.is_err());
    assert_eq!(status(&globex).await?, Some(Status::NeedsAdoption));

    Ok(())
}

/// Where the race in the next test is: 1 lets another process move `p73-acme` home at the next
/// listing of its copies, 2 moves it back at the next read of its provisioning, and 3 is done.
static MOVE_WHILE_ADOPTING: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[laravel::test]
async fn a_tenant_moved_away_and_back_while_its_copies_are_put_right_isnt_opened_by_that_check()
-> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    // The move back comes while the copies are put right, inside a central transaction, which on
    // SQLite holds the whole database's write lock.
    if std::env::var("TENANCY_TEST_SERVER").is_err() {
        return Ok(());
    }
    let shared = Shared::new();
    let elsewhere = format!("{}p73_two", shared.prefix);
    let app = shared.app();
    let (moved, ada_id) = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = sign_up("p73-acme").await?;
            let ada = ada().await?;
            ada.attach(&acme).await?;
            work(&app).await;
            assert_eq!(members(&acme).await?, ["Ada"]);
            ada.detach(&acme).await?;
            assert!(members(&acme).await?.is_empty());

            tenancy::central(async {
                db::table("tenants")
                    .filter(col("id").eq(acme.id))
                    .update(values! { database: elsewhere.as_str() })
                    .await
            })
            .await?;
            let moved = tenant_named("p73-acme").await?.expect("acme");

            Ok::<_, laravel::Error>((moved, ada.id))
        })
        .await?;
    // Its data moved from a copy taken before Ada was detached.
    let without = shared
        .builder_providing(common::provisioning_provider())
        .create();
    without
        .scope(async || {
            moved.create_database().await?;
            moved.migrate().await?;
            moved
                .run(async {
                    db::table("members")
                        .insert([values! {
                            account_id: ada_id,
                            name: "Ada",
                            email: "ada@example.com",
                            created_at: laravel::time::Timestamp::now(),
                            updated_at: laravel::time::Timestamp::now(),
                        }])
                        .await
                })
                .await
                .map(drop)
        })
        .await?;

    app.scope(async || {
        let encoded = shared.encode();
        let moved_to = elsewhere.clone();
        // The check has listed the copies where the tenant is, Ada's among them. Another process
        // moves the tenant home, where Ada's copy is already gone, and back once the check has
        // looked for Ada's copy there: no attachment changes.
        db::manager().before_executing(move |query| {
            let listing = query.sql.starts_with("select")
                && query.sql.contains("members")
                && query.sql.contains("account_id")
                && !query.sql.contains("where");
            let copy_read = query.sql.starts_with("select")
                && query.sql.contains("members")
                && query.sql.contains("account_id")
                && query.sql.contains("where");
            let database = match MOVE_WHILE_ADOPTING.load(Ordering::SeqCst) {
                1 if listing => None,
                2 if copy_read => Some(moved_to.clone()),
                _ => return Ok(()),
            };
            MOVE_WHILE_ADOPTING.fetch_add(1, Ordering::SeqCst);
            let other = encoded.clone();
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            tenancy::central(async {
                                db::table("tenants")
                                    .filter(col("slug").eq("p73-acme"))
                                    .update(values! { database: database.as_deref() })
                                    .await
                            })
                            .await
                            .map(drop)
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")
            .map_err(|error| laravel::Error::msg(format!("the move failed: {error:#}")))
        });
        MOVE_WHILE_ADOPTING.store(1, Ordering::SeqCst);
        app.command("provisioning:adopt --tenant p73-acme")
            .await
            .assert_exit_code(1);
        assert!(
            MOVE_WHILE_ADOPTING.load(Ordering::SeqCst) >= 2,
            "the race was run"
        );
        MOVE_WHILE_ADOPTING.store(3, Ordering::SeqCst);

        // Wherever it was left, it's closed until it's checked again where it is.
        tenancy::central(async {
            db::table("tenants")
                .filter(col("slug").eq("p73-acme"))
                .update(values! { database: elsewhere.as_str() })
                .await
        })
        .await?;
        let there = tenant_named("p73-acme").await?.expect("acme");
        assert_eq!(status(&there).await?, Some(Status::NeedsAdoption));
        assert!(there.try_run(names()).await.is_err());

        app.command("provisioning:adopt --tenant p73-acme")
            .await
            .assert_successful();
        assert_eq!(status(&there).await?, Some(Status::Ready));
        assert!(members(&there).await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test(app = app)]
async fn a_rename_the_models_hook_undoes_with_another_change_saves_that_change_and_no_key(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p74-acme").await?;
    work(&app).await;

    let mut renaming = tenant_named("p74-acme").await?.expect("acme");
    renaming.rename("undone-reviewed-p74").await?;

    // The value holds what was saved, as the row does.
    assert_eq!(renaming.slug, "p74-acme");
    assert_eq!(renaming.name, "Reviewed");
    let saved = tenant_named("p74-acme").await?.expect("acme keeps its key");
    assert_eq!(saved.name, "Reviewed");
    assert_eq!(saved.updated_at, renaming.updated_at);
    assert!(tenant_named("undone-reviewed-p74").await?.is_none());
    assert_eq!(recorded_key(&acme).await?.as_deref(), Some("p74-acme"));
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert!(acme.run(names()).await.is_ok());

    Ok(())
}

#[laravel::test(app = failing_after_commit)]
async fn a_rename_undone_by_the_hook_whose_listener_fails_after_commit_holds_what_was_saved(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p75-acme").await?;
    work(&app).await;

    let mut renaming = tenant_named("p75-acme").await?.expect("acme");
    let error = renaming
        .rename("undone-reviewed-p75")
        .await
        .expect_err("the listener's error");
    assert!(error.is::<db::AfterCommitError>(), "{error}");

    assert_eq!(renaming.slug, "p75-acme");
    assert_eq!(renaming.name, "Reviewed");
    assert!(tenant_named("undone-reviewed-p75").await?.is_none());
    assert_eq!(recorded_key(&acme).await?.as_deref(), Some("p75-acme"));
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert!(acme.run(names()).await.is_ok());

    Ok(())
}

#[laravel::test(app = app)]
async fn a_rename_inside_a_transaction_that_rolls_back_renames_nothing(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up_with_database("p76-acme", "p76_acme").await?;
    work(&app).await;

    let mut renaming = tenant_named("p76-acme").await?.expect("acme");
    let result = db::transaction(async |_| {
        renaming.rename("p76-renamed").await?;
        Err::<(), _>(laravel::Error::msg("a later step failed"))
    })
    .await;
    assert!(result.is_err());

    // The row and what's recorded for it rolled back together. The value doesn't: load it again.
    assert_eq!(renaming.slug, "p76-renamed");
    let reloaded = tenant_named("p76-acme").await?.expect("acme keeps its key");
    assert!(tenant_named("p76-renamed").await?.is_none());
    assert_eq!(recorded_key(&acme).await?.as_deref(), Some("p76-acme"));
    assert_eq!(status(&reloaded).await?, Some(Status::Ready));
    assert!(reloaded.run(names()).await.is_ok());

    Ok(())
}

#[laravel::test(app = failing_after_commit)]
async fn a_rename_inside_a_transaction_leaves_a_listener_failing_after_commit_to_that_transaction(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up_with_database("p77-acme", "p77_acme").await?;
    work(&app).await;

    let mut renaming = tenant_named("p77-acme").await?.expect("acme");
    let renamed = std::sync::Mutex::new(None);
    let result = db::transaction(async |_| {
        let inner = renaming.rename("failing-p77").await;
        *renamed.lock().unwrap_or_else(PoisonError::into_inner) = Some(inner.is_ok());
        inner
    })
    .await;

    // `rename` itself succeeded; the listener runs once the outer transaction commits, which
    // returns its error.
    assert_eq!(
        *renamed.lock().unwrap_or_else(PoisonError::into_inner),
        Some(true)
    );
    let error = result.expect_err("the listener's error");
    assert!(error.is::<db::AfterCommitError>(), "{error}");
    assert_eq!(renaming.slug, "failing-p77");
    assert!(tenant_named("p77-acme").await?.is_none());
    assert_eq!(recorded_key(&acme).await?.as_deref(), Some("failing-p77"));
    assert_eq!(status(&renaming).await?, Some(Status::Ready));
    assert!(renaming.run(names()).await.is_ok());

    Ok(())
}

/// What the at-dispatch listener in the next test detached.
static DETACHED_AT_DISPATCH: Mutex<Option<u64>> = Mutex::new(None);

/// An `Updated` listener that runs inside the transaction, and detaches Ada from a tenant renamed
/// to a key starting `detaching-`.
async fn detaches_on_a_rename(
    event: laravel::event::Event<laravel::model::Updated<Tenant>>,
) -> laravel::Result<()> {
    if !event.model.slug.starts_with("detaching-") {
        return Ok(());
    }
    let ada = Account::query()
        .filter(col("name").eq("Ada"))
        .first()
        .await?
        .expect("Ada");
    let detached = ada.detach(&event.model).await?;
    *DETACHED_AT_DISPATCH
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(detached);

    Ok(())
}

fn detaching_at_dispatch() -> Application {
    common::create_from(
        common::configure_providing(common::provisioning_provider().provision_with::<Onboard>())
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
            ])
            .with_events(|events, _| {
                events.listen_at_dispatch(detaches_on_a_rename);
            }),
    )
}

#[laravel::test(app = detaching_at_dispatch)]
async fn a_listener_inside_a_rename_finds_the_tenants_attachments_under_its_new_key(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up_with_database("p78-acme", "p78_acme").await?;
    let ada = ada().await?;
    ada.attach(&acme).await?;
    work(&app).await;
    assert_eq!(members(&acme).await?, ["Ada"]);

    let mut renaming = tenant_named("p78-acme").await?.expect("acme");
    renaming.rename("detaching-p78").await?;
    work(&app).await;

    assert_eq!(
        *DETACHED_AT_DISPATCH
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
        Some(1)
    );
    assert!(!ada.is_attached_to(&renaming).await?);
    assert!(members(&renaming).await?.is_empty());
    assert_eq!(status(&renaming).await?, Some(Status::Ready));

    Ok(())
}

/// What the at-dispatch listener in the next test found: whether running as the tenant, and
/// reading its provisioning, were refused, and the projects it saw if not.
static SEEN_AT_DISPATCH: Mutex<Option<SeenAtDispatch>> = Mutex::new(None);

/// The projects a listener saw running as the tenant, or why it was refused, and whether reading
/// the tenant's provisioning was refused.
type SeenAtDispatch = (Result<Vec<String>, String>, bool);

/// An `Updated` listener that runs inside the transaction, and tries to run as a tenant whose
/// key starts with `hooked-`, and to read its provisioning.
async fn runs_as_the_tenant_on_a_rename(
    event: laravel::event::Event<laravel::model::Updated<Tenant>>,
) -> laravel::Result<()> {
    if !event.model.slug.starts_with("hooked-") {
        return Ok(());
    }
    let ran = event
        .model
        .try_run(names())
        .await
        .and_then(|names| names)
        .map_err(|error| error.to_string());
    let provisioning_refused = event.model.provisioning().await.is_err();
    *SEEN_AT_DISPATCH
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some((ran, provisioning_refused));

    Ok(())
}

fn running_at_dispatch() -> Application {
    common::create_from(
        common::configure_providing(common::provisioning_provider().provision_with::<Onboard>())
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
            ])
            .with_events(|events, _| {
                events.listen_at_dispatch(runs_as_the_tenant_on_a_rename);
            }),
    )
}

#[laravel::test(app = running_at_dispatch)]
async fn a_listener_inside_a_rename_cant_run_as_the_tenant_under_a_key_the_hook_picked(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // Under a key the test model's `updating` hook gives a rename to `hooked-p79`.
    let acme = sign_up_with_database("hooked-p79-final", "p79_data").await?;
    work(&app).await;
    acme.run(async { create!(Project { name: "Secret" }).await })
        .await?;
    tenancy::central(async {
        db::table("tenants")
            .filter(col("id").eq(acme.id))
            .delete()
            .await?;
        db::table("tenants")
            .insert([values! {
                id: acme.id,
                slug: "p79-globex",
                name: "Globex",
                database: "p79_data",
                created_at: laravel::time::Timestamp::now(),
                updated_at: laravel::time::Timestamp::now(),
            }])
            .await
    })
    .await?;
    let mut globex = tenant_named("p79-globex").await?.expect("globex");

    // While the hook's key is written and not yet checked, the listener sees the tenant under
    // Acme's key, where Acme's provisioning is recorded. It's refused, and the rename is too.
    assert!(globex.rename("hooked-p79").await.is_err());
    let seen = SEEN_AT_DISPATCH
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .expect("the listener ran");
    assert!(
        seen.0.is_err(),
        "the listener ran as the tenant: {:?}",
        seen.0
    );
    assert!(seen.1, "the listener read the provisioning");
    assert!(tenant_named("hooked-p79-final").await?.is_none());
    assert!(globex.try_run(names()).await.is_err());

    Ok(())
}

/// What the listener in the next test saw: running as the first tenant from inside the nested
/// rename, and renaming the first tenant again from inside its own.
type SeenNested = (Option<Result<Vec<String>, String>>, Option<bool>);

static SEEN_NESTED: Mutex<SeenNested> = Mutex::new((None, None));

/// An `Updated` listener that runs inside the transaction. On a rename to `hooked-p92`, it tries
/// to rename that tenant again and renames another; inside that one, it runs as the first.
async fn renames_inside_a_rename(
    event: laravel::event::Event<laravel::model::Updated<Tenant>>,
) -> laravel::Result<()> {
    if event.model.slug.starts_with("hooked-p92") {
        let again = event.model.clone().rename("p92-again").await.is_err();
        SEEN_NESTED.lock().unwrap_or_else(PoisonError::into_inner).1 = Some(again);
        let mut other = tenant_named("p92-other").await?.expect("the other tenant");
        other.rename("p92-other-2").await?;
    } else if event.model.slug == "p92-other-2" {
        // Loaded as the transaction has it, under the key the first rename's hook gave.
        let first = tenant_named("hooked-p92-final")
            .await?
            .expect("the first tenant");
        let ran = first
            .try_run(names())
            .await
            .and_then(|names| names)
            .map_err(|error| error.to_string());
        SEEN_NESTED.lock().unwrap_or_else(PoisonError::into_inner).0 = Some(ran);
    }

    Ok(())
}

fn renaming_inside_a_rename() -> Application {
    common::create_from(
        common::configure_providing(common::provisioning_provider().provision_with::<Onboard>())
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
            ])
            .with_events(|events, _| {
                events.listen_at_dispatch(renames_inside_a_rename);
            }),
    )
}

#[laravel::test(app = renaming_inside_a_rename)]
async fn a_rename_inside_another_renames_listener_doesnt_lift_its_guard(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // Under a key the test model's `updating` hook gives a rename to `hooked-p92`.
    let acme = sign_up_with_database("hooked-p92-final", "p92_data").await?;
    let _other = sign_up_with_database("p92-other", "p92_other").await?;
    work(&app).await;
    acme.run(async { create!(Project { name: "Secret" }).await })
        .await?;
    tenancy::central(async {
        db::table("tenants")
            .filter(col("id").eq(acme.id))
            .delete()
            .await?;
        db::table("tenants")
            .insert([values! {
                id: acme.id,
                slug: "p92-globex",
                name: "Globex",
                database: "p92_data",
                created_at: laravel::time::Timestamp::now(),
                updated_at: laravel::time::Timestamp::now(),
            }])
            .await
    })
    .await?;
    let mut globex = tenant_named("p92-globex").await?.expect("globex");

    assert!(globex.rename("hooked-p92").await.is_err());
    let (ran, again_refused) =
        std::mem::take(&mut *SEEN_NESTED.lock().unwrap_or_else(PoisonError::into_inner));
    let ran = ran.expect("the nested rename's listener ran");
    assert!(ran.is_err(), "the listener ran as the tenant: {ran:?}");
    assert_eq!(again_refused, Some(true));
    assert!(tenant_named("hooked-p92-final").await?.is_none());
    assert!(globex.try_run(names()).await.is_err());

    Ok(())
}

/// Whether the next query on a tenant's migrations first lets another process rename
/// `p93-acme`, once.
static RENAME_WHILE_ADOPTING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[laravel::test]
async fn a_tenant_renamed_while_it_is_adopted_has_nothing_recorded_under_its_old_key()
-> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    let shared = Shared::new();
    let database = format!("{}p93_data", shared.prefix);
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // As a tenant made before provisioning was turned on: built, with no provisioning. Its
        // database is named in a column, so a new key leaves it where it is.
        sign_up_with_database("p93-acme", &database).await?;
        work(&app).await;
        tenancy::central(async { db::table("tenant_provisions").delete().await }).await?;

        let encoded = shared.encode();
        // The check has found the tenant and is looking at its database. Another process
        // renames it before anything is recorded.
        db::manager().before_executing(move |query| {
            if !(query.sql.contains("migrations")
                && RENAME_WHILE_ADOPTING.swap(false, Ordering::SeqCst))
            {
                return Ok(());
            }
            let other = encoded.clone();
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            let mut acme = tenant_named("p93-acme").await?.expect("acme");
                            acme.rename("p93-renamed").await
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")
            .map_err(|error| laravel::Error::msg(format!("the rename failed: {error:#}")))
        });
        RENAME_WHILE_ADOPTING.store(true, Ordering::SeqCst);
        app.command("provisioning:adopt --tenant p93-acme")
            .await
            .assert_exit_code(1);
        assert!(
            !RENAME_WHILE_ADOPTING.load(Ordering::SeqCst),
            "the race was run"
        );

        // Nothing was recorded under the old key, so it's adopted under its new one.
        assert_eq!(provisions().await?, 0);
        app.command("provisioning:adopt --tenant p93-renamed")
            .await
            .assert_successful();
        let renamed = tenant_named("p93-renamed").await?.expect("renamed");
        assert_eq!(
            recorded_key(&renamed).await?.as_deref(),
            Some("p93-renamed")
        );
        assert_eq!(status(&renamed).await?, Some(Status::Ready));
        assert!(renamed.try_run(names()).await.is_ok());

        Ok(())
    })
    .await
}

#[laravel::test(app = app)]
async fn changes_to_a_tenants_synced_records_dont_put_off_its_on_ready(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING_READY, "p94-acme", true);
    let acme = sign_up("p94-acme").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    // Its job's other two tries, ten seconds and a minute later, fail too.
    app.travel(15.seconds());
    work(&app).await;
    app.travel(2.minutes());
    work(&app).await;
    assert!(!acme.run(names()).await?.contains(&"ready".to_owned()));

    // Its `on_ready` gave up. A record is attached and detached six minutes after it was
    // dispatched.
    app.travel(4.minutes());
    let ada = ada().await?;
    ada.attach(&acme).await?;
    ada.detach(&acme).await?;
    work(&app).await;
    set(&FAILING_READY, "p94-acme", false);

    // Nothing is left to try it again until it's dispatched again, ten minutes after it was last
    // dispatched, however recently its records changed.
    app.travel(4.minutes());
    work(&app).await;
    assert!(!acme.run(names()).await?.contains(&"ready".to_owned()));
    app.command("provisioning:dispatch")
        .await
        .assert_successful();
    work(&app).await;
    assert!(acme.run(names()).await?.contains(&"ready".to_owned()));

    Ok(())
}

#[laravel::test(app = app)]
async fn a_tenant_isnt_renamed_while_it_is_set_up_and_its_setup_carries_on(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING, "p95-acme", true);
    let acme = sign_up_with_database("p95-acme", "p95_acme").await?;
    work(&app).await;
    let provisioning = acme.provisioning().await?.expect("a provisioning");
    assert_eq!(provisioning.status(), Status::Failed);

    // Its run can be retried under the key it started with, so the rename is refused.
    let mut renaming = tenant_named("p95-acme").await?.expect("acme");
    assert!(renaming.rename("p95-renamed").await.is_err());
    assert_eq!(renaming.slug, "p95-acme");
    assert!(tenant_named("p95-renamed").await?.is_none());
    assert_eq!(recorded_key(&acme).await?.as_deref(), Some("p95-acme"));

    set(&FAILING, "p95-acme", false);
    assert!(provisioning.retry().await?);
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));

    // Ready, it's renamed.
    renaming.rename("p95-renamed").await?;
    assert_eq!(status(&renaming).await?, Some(Status::Ready));
    assert!(renaming.run(names()).await?.contains(&"ready".to_owned()));

    Ok(())
}

#[laravel::test]
async fn provisioning_a_tenant_another_process_just_provisioned_returns_that_provisioning()
-> laravel::Result<()> {
    // MySQL's repeatable read is what's checked: a transaction's ordinary reads answer from the
    // snapshot its first read took.
    if std::env::var("TENANCY_TEST_SERVER").is_err() {
        return Ok(());
    }
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = sign_up("p96-acme").await?;
        work(&app).await;
        tenancy::central(async { db::table("tenant_provisions").delete().await }).await?;

        let other = shared.encode();
        let provisioning = tenancy::central(async {
            db::transaction(async |_| {
                // The transaction's snapshot is taken here, before the other process provisions
                // the tenant.
                assert_eq!(provisions().await?, 0);
                std::thread::spawn(move || {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("a runtime")
                        .block_on(async {
                            let app = Shared::decode(&other).app();
                            app.scope(async || {
                                let acme = tenant_named("p96-acme").await?.expect("acme");
                                acme.provision().await.map(drop)
                            })
                            .await
                        })
                })
                .join()
                .expect("the other process finished")?;

                acme.provision().await
            })
            .await
        })
        .await?;

        assert_eq!(
            Some(provisioning.id().to_owned()),
            acme.provisioning()
                .await?
                .map(|found| found.id().to_owned())
        );

        Ok(())
    })
    .await
}

/// The tenant keys whose first try of `Versioned`'s second step has failed.
static SECOND_TRIED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// A recipe whose first step saves text, and whose second fails its first try, so its run waits
/// to try again.
struct Versioned;

impl tenancy::provisioning::Provision for Versioned {
    const NAME: &'static str = "versioned";

    async fn setup(setup: &Setup<'_>) -> laravel::Result<()> {
        let saved: String = setup
            .step("first", || async { Ok("saved".to_owned()) })
            .await?;
        assert_eq!(saved, "saved");
        let key = setup.tenant_key().to_owned();
        setup
            .step("second", move || async move {
                if !is_set(&SECOND_TRIED, &key) {
                    set(&SECOND_TRIED, &key, true);
                    return Err(laravel::Error::msg("not yet"));
                }

                Ok(())
            })
            .tries(2)
            .backoff([1.minutes()])
            .await
    }
}

/// The next version of [`Versioned`], whose first step saves a number, which can't be read from
/// the text the first version saved.
struct VersionedAgain;

impl tenancy::provisioning::Provision for VersionedAgain {
    const NAME: &'static str = "versioned";
    const VERSION: u32 = 2;

    async fn setup(setup: &Setup<'_>) -> laravel::Result<()> {
        let _: i64 = setup.step("first", || async { Ok(1_i64) }).await?;

        Ok(())
    }
}

#[laravel::test]
async fn a_run_resumed_by_a_new_version_of_its_recipe_stops_before_its_steps_replay()
-> laravel::Result<()> {
    let shared = Shared::new();
    let first = shared
        .builder_providing(common::provisioning_provider().provision_with::<Versioned>())
        .create();
    let acme = first
        .scope(async || {
            first.command("migrate --force").await.assert_successful();
            let acme = sign_up("p97-acme").await?;
            work(&first).await;
            // Its second step waits a minute to try again.
            assert_eq!(status(&acme).await?, Some(Status::Building));

            Ok::<_, laravel::Error>(acme)
        })
        .await?;

    // Deployed with the next version of the recipe, whose worker resumes the run.
    let next = shared
        .builder_providing(common::provisioning_provider().provision_with::<VersionedAgain>())
        .create();
    next.scope(async || {
        next.travel(2.minutes());
        work(&next).await;
        assert_eq!(status(&acme).await?, Some(Status::Stopped));
        assert!(acme.try_run(names()).await.is_err());

        Ok(())
    })
    .await
}

fn versioned_app() -> Application {
    common::create_from(
        common::configure_providing(common::provisioning_provider().provision_with::<Versioned>())
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
            ]),
    )
}

#[laravel::test(app = versioned_app)]
async fn a_provisioning_whose_run_is_cancelled_with_workflow_cancel_is_cancelled(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p98-acme").await?;
    work(&app).await;
    // Its second step waits a minute to try again.
    assert_eq!(status(&acme).await?, Some(Status::Building));

    app.command(&format!("workflow:cancel {}", run_of("p98-acme").await?))
        .await
        .assert_successful();

    // Recorded as cancelled, so its database can be dropped, as cancelling it would allow.
    assert_eq!(status(&acme).await?, Some(Status::Cancelled));
    let recorded: String = tenancy::central(async {
        db::table("tenant_provisions")
            .filter(col("tenant_key").eq("p98-acme"))
            .value::<String>("state")
            .await
    })
    .await?
    .expect("a provisioning");
    assert_eq!(recorded, "cancelled");
    acme.drop_database().await?;
    assert!(acme.try_run(names()).await.is_err());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_dispatch_command_fails_without_provisioning(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    app.command("provisioning:dispatch")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("provision_with");

    Ok(())
}

#[laravel::test(app = app)]
async fn the_retry_command_retries_every_failed_provisioning_it_is_given_and_says_which_it_couldnt(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING, "p99-acme", true);
    set(&FAILING, "p99-globex", true);
    let acme = sign_up("p99-acme").await?;
    let globex = sign_up("p99-globex").await?;
    work(&app).await;
    let first = acme.provisioning().await?.expect("a provisioning");
    let second = globex.provisioning().await?.expect("a provisioning");
    assert_eq!(first.status(), Status::Failed);
    assert_eq!(second.status(), Status::Failed);

    set(&FAILING, "p99-acme", false);
    set(&FAILING, "p99-globex", false);
    let result = app
        .command(&format!(
            "provisioning:retry {} missing {}",
            first.id(),
            second.id()
        ))
        .await;
    result.assert_exit_code(1);
    assert!(result.error_output().contains("`missing` wasn't retried"));
    work(&app).await;

    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert_eq!(status(&globex).await?, Some(Status::Ready));

    Ok(())
}

#[laravel::test]
async fn a_record_attached_to_a_tenant_given_a_removed_tenants_primary_key_mid_setup_isnt_copied_into_its_database()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.app();
    let database = format!("{}p100_data", shared.prefix);
    let globex = app
        .scope(async || {
            app.command("migrate --force").await.assert_successful();
            // Its database is made and named in a column, which the next tenant is given too,
            // and its setup fails partway, so its provisioning is still under way.
            set(&FAILING, "p100-acme", true);
            let acme = sign_up_with_database("p100-acme", &database).await?;
            work(&app).await;
            assert_eq!(status(&acme).await?, Some(Status::Failed));

            // Replaced by queries, without the model's events: its provisioning stays behind
            // under its primary key, recorded under its key.
            tenancy::central(async {
                db::table("tenants")
                    .filter(col("id").eq(acme.id))
                    .delete()
                    .await?;
                db::table("tenants")
                    .insert([values! {
                        id: acme.id,
                        slug: "p100-globex",
                        name: "Globex",
                        database: database.as_str(),
                        created_at: laravel::time::Timestamp::now(),
                        updated_at: laravel::time::Timestamp::now(),
                    }])
                    .await
            })
            .await?;
            let globex = tenant_named("p100-globex").await?.expect("globex");

            // Acme's provisioning is under way at that database, but under Acme's key, so the
            // package doesn't copy Globex's record in as if Globex were the tenant it builds.
            ada().await?.attach(&globex).await?;
            work(&app).await;

            Ok::<_, laravel::Error>(globex)
        })
        .await?;

    // Read by a release without provisioning: nothing was written into the database.
    let without = shared
        .builder_providing(common::provisioning_provider())
        .create();
    without
        .scope(async || {
            assert!(members(&globex).await?.is_empty());
            Ok(())
        })
        .await
}

#[laravel::test(app = app)]
async fn a_tenant_isnt_renamed_before_its_setup_starts_and_its_setup_carries_on(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // Its database is named from its key, which its provisioning was recorded with.
    let mut acme = sign_up("p101-acme").await?;
    assert_eq!(status(&acme).await?, Some(Status::Pending));

    assert!(acme.rename("p101-renamed").await.is_err());
    assert!(tenant_named("p101-renamed").await?.is_none());
    work(&app).await;

    assert_eq!(status(&acme).await?, Some(Status::Ready));
    acme.rename("p101-renamed").await?;

    Ok(())
}

/// The run started for the tenant `key`'s provisioning, found by the tag the package gives it.
async fn started_for(key: &str) -> laravel::Result<String> {
    let runs = tenancy::central(
        laravel::workflow::runs()
            .attribute("tenant", key)
            .into_future(),
    )
    .await?;
    let [run] = runs.as_slice() else {
        panic!("one run for `{key}`, not {}", runs.len());
    };

    Ok(run.id.to_string())
}

#[laravel::test(app = app)]
async fn a_provisioning_whose_run_is_cancelled_before_a_worker_picks_it_up_stays_cancelled(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p102-acme").await?;
    fail_recording_cancellations();
    app.command(&format!(
        "workflow:cancel {}",
        started_for("p102-acme").await?
    ))
    .await
    .assert_successful();

    // The cancellation wasn't recorded as it happened, and nothing reads the provisioning before
    // the dispatch. The run gave up its unique key, but no new one is started.
    app.travel(2.minutes());
    app.command("provisioning:dispatch")
        .await
        .assert_successful();
    assert_eq!(runs_for("p102-acme").await?.len(), 1);
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Cancelled));
    assert!(acme.try_run(names()).await.is_err());
    acme.drop_database().await?;

    Ok(())
}

#[laravel::test(app = app)]
async fn a_lost_start_is_started_again_however_often_its_synced_records_change(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p103-acme").await?;
    // Lost, as when the process stops before the run is saved.
    tenancy::central(async {
        db::table("workflow_runs").delete().await?;
        db::table("jobs").delete().await
    })
    .await?;
    let ada = ada().await?;

    // A record attached and detached every minute, just before each dispatch.
    app.travel(50.seconds());
    ada.attach(&acme).await?;
    app.travel(15.seconds());
    app.command("provisioning:dispatch")
        .await
        .assert_successful();
    work(&app).await;
    ada.detach(&acme).await?;

    assert_eq!(status(&acme).await?, Some(Status::Ready));

    Ok(())
}

#[laravel::test(app = versioned_app)]
async fn a_tenant_whose_run_was_cancelled_with_workflow_cancel_can_be_renamed_at_once(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let mut acme = sign_up_with_database("p104-acme", "p104_data").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Building));
    fail_recording_cancellations();
    app.command(&format!("workflow:cancel {}", run_of("p104-acme").await?))
        .await
        .assert_successful();

    // Nothing read the provisioning since its run was cancelled.
    acme.rename("p104-renamed").await?;
    assert_eq!(acme.slug, "p104-renamed");
    assert_eq!(status(&acme).await?, Some(Status::Cancelled));

    Ok(())
}

#[laravel::test(app = versioned_app)]
async fn a_provisioning_recorded_as_cancelled_on_reading_says_when(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p105-acme").await?;
    work(&app).await;
    app.travel(3.minutes());
    fail_recording_cancellations();
    app.command(&format!("workflow:cancel {}", run_of("p105-acme").await?))
        .await
        .assert_successful();

    let first = acme.provisioning().await?.expect("a provisioning");
    let next = acme.provisioning().await?.expect("a provisioning");
    assert_eq!(first.status(), Status::Cancelled);
    assert_eq!(first.updated_at(), next.updated_at());

    Ok(())
}

#[laravel::test(app = app)]
async fn an_on_ready_dispatched_again_moves_its_provisionings_updated_at_on(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING_READY, "p106-acme", true);
    let acme = sign_up("p106-acme").await?;
    work(&app).await;
    let first = acme.provisioning().await?.expect("a provisioning");

    app.travel(11.minutes());
    app.command("provisioning:dispatch")
        .await
        .assert_successful();
    let next = acme.provisioning().await?.expect("a provisioning");
    assert!(first.updated_at() < next.updated_at());

    Ok(())
}

#[laravel::test]
async fn retrying_a_run_still_waiting_under_an_old_recipe_version_retries_nothing()
-> laravel::Result<()> {
    let shared = Shared::new();
    let first = shared
        .builder_providing(common::provisioning_provider().provision_with::<Versioned>())
        .create();
    let acme = first
        .scope(async || {
            first.command("migrate --force").await.assert_successful();
            let acme = sign_up("p107-acme").await?;
            work(&first).await;
            assert_eq!(status(&acme).await?, Some(Status::Building));

            Ok::<_, laravel::Error>(acme)
        })
        .await?;

    // Its run hasn't failed: it waits to try its second step again.
    let next = shared
        .builder_providing(common::provisioning_provider().provision_with::<VersionedAgain>())
        .create();
    next.scope(async || {
        let provisioning = acme.provisioning().await?.expect("a provisioning");
        assert!(!provisioning.retry().await?);
        let result = next
            .command(&format!("provisioning:retry {}", provisioning.id()))
            .await;
        result.assert_exit_code(1);
        assert!(
            result
                .error_output()
                .contains("there's no failed provisioning")
        );

        Ok(())
    })
    .await
}

#[laravel::test(app = app)]
async fn a_provisioning_whose_run_is_cancelled_before_a_worker_picks_it_up_reads_as_cancelled(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p108-acme").await?;
    fail_recording_cancellations();
    app.command(&format!(
        "workflow:cancel {}",
        started_for("p108-acme").await?
    ))
    .await
    .assert_successful();

    assert_eq!(status(&acme).await?, Some(Status::Cancelled));
    acme.drop_database().await?;

    Ok(())
}

/// Makes the package's own record of a cancelled run fail, as a lost write would: Laravel
/// reports the listener's error and moves on, so the provisioning is left as it was and the
/// package's other checks have to find the cancellation.
fn fail_recording_cancellations() {
    db::manager().before_executing(|query| {
        let sql = query.sql.replace(['`', '"'], "");
        if !query.read
            && sql.starts_with("update tenant_provisions set state")
            && sql.contains("(run_id is null or run_id =")
        {
            return Err(laravel::Error::msg("the cancellation wasn't recorded"));
        }

        Ok(())
    });
}

/// The runs started for the tenant whose key is `key`.
async fn runs_for(key: &str) -> laravel::Result<Vec<laravel::workflow::RunSummary>> {
    tenancy::central(
        laravel::workflow::runs()
            .attribute("tenant", key)
            .into_future(),
    )
    .await
}

#[laravel::test(app = app)]
async fn a_provisioning_cancelled_before_a_worker_picks_it_up_stays_cancelled_once_its_run_is_pruned(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p109-acme").await?;
    app.command(&format!(
        "workflow:cancel {}",
        started_for("p109-acme").await?
    ))
    .await
    .assert_successful();

    // Nothing reads the provisioning before its run is pruned, which leaves nothing to say it
    // was cancelled but the provisioning's own record.
    app.command("workflow:prune --hours 0")
        .await
        .assert_successful();
    assert!(runs_for("p109-acme").await?.is_empty());
    app.travel(2.minutes());
    app.command("provisioning:dispatch")
        .await
        .assert_successful();
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Cancelled));
    assert!(runs_for("p109-acme").await?.is_empty());
    assert!(acme.try_run(names()).await.is_err());

    Ok(())
}

#[laravel::test(app = app)]
async fn provisioning_a_tenant_again_doesnt_start_what_was_cancelled_before_a_worker_picked_it_up(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p110-acme").await?;
    fail_recording_cancellations();
    app.command(&format!(
        "workflow:cancel {}",
        started_for("p110-acme").await?
    ))
    .await
    .assert_successful();

    let again = acme.provision().await?;
    assert_eq!(again.status(), Status::Cancelled);
    assert_eq!(runs_for("p110-acme").await?.len(), 1);
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Cancelled));
    assert!(acme.try_run(names()).await.is_err());

    Ok(())
}

/// Whether the next move of a provisioning's dispatch time first lets another process cancel
/// the run of `p111-acme`, once.
static CANCEL_WHILE_DISPATCHING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[laravel::test]
async fn a_run_started_as_the_one_before_it_is_cancelled_doesnt_set_the_tenant_up()
-> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = sign_up("p111-acme").await?;
        let other = Mutex::new(Some(shared.encode()));
        // The dispatch finds the provisioning's run under way. Before it starts one, another
        // process cancels that run, which gives up its unique key, and the cancellation isn't
        // recorded as it happens.
        db::manager().before_executing(move |query| {
            let sql = query.sql.replace(['`', '"'], "");
            if !(sql.starts_with("update tenant_provisions set dispatched_at")
                && CANCEL_WHILE_DISPATCHING.swap(false, Ordering::SeqCst))
            {
                return Ok(());
            }
            let other = other
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("one cancel");
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other).app();
                        app.scope(async || {
                            fail_recording_cancellations();
                            let runs = runs_for("p111-acme").await?;
                            let [run] = runs.as_slice() else {
                                panic!("one run, not {}", runs.len());
                            };
                            tenancy::central(
                                laravel::workflow::cancel(run.id)
                                    .reason("cancelled by hand")
                                    .into_future(),
                            )
                            .await
                            .map(drop)
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")
            .map_err(|error| laravel::Error::msg(format!("the cancel failed: {error:#}")))
        });
        CANCEL_WHILE_DISPATCHING.store(true, Ordering::SeqCst);
        app.command("provisioning:dispatch --after=0")
            .await
            .assert_successful();
        assert!(
            !CANCEL_WHILE_DISPATCHING.load(Ordering::SeqCst),
            "the race was run"
        );
        work(&app).await;

        // The run the dispatch started finds the one before it cancelled, and ends there.
        assert_eq!(status(&acme).await?, Some(Status::Cancelled));
        let runs = runs_for("p111-acme").await?;
        assert_eq!(runs.len(), 2);
        let ended = |wanted| runs.iter().filter(|run| run.status == wanted).count();
        assert_eq!(ended(laravel::workflow::Status::Cancelled), 1);
        assert_eq!(ended(laravel::workflow::Status::Completed), 1);
        assert!(acme.try_run(names()).await.is_err());

        Ok(())
    })
    .await
}

#[laravel::test(app = versioned_app)]
async fn a_tenant_whose_setup_reads_as_cancelled_in_a_transaction_can_be_renamed_in_it(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let mut acme = sign_up_with_database("p112-acme", "p112_data").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Building));
    fail_recording_cancellations();
    app.command(&format!("workflow:cancel {}", run_of("p112-acme").await?))
        .await
        .assert_successful();

    // Inside a transaction a run that's missing may only be missing from its snapshot, but one
    // that reads as cancelled was cancelled.
    db::transaction(async |_| acme.rename("p112-renamed").await).await?;
    assert_eq!(acme.slug, "p112-renamed");
    assert_eq!(status(&acme).await?, Some(Status::Cancelled));

    Ok(())
}

#[laravel::test(app = app)]
async fn cancelling_a_provisioning_before_a_worker_picks_it_up_cancels_its_run(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p113-acme").await?;

    let provisioning = acme.provisioning().await?.expect("a provisioning");
    assert!(provisioning.cancel().await?);
    let runs = runs_for("p113-acme").await?;
    let [run] = runs.as_slice() else {
        panic!("one run, not {}", runs.len());
    };
    assert_eq!(run.status, laravel::workflow::Status::Cancelled);

    Ok(())
}

#[laravel::test(app = app)]
async fn a_provisioning_found_cancelled_before_a_worker_picked_it_up_says_when(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p114-acme").await?;
    app.travel(3.minutes());
    fail_recording_cancellations();
    app.command(&format!(
        "workflow:cancel {}",
        started_for("p114-acme").await?
    ))
    .await
    .assert_successful();

    let first = acme.provisioning().await?.expect("a provisioning");
    let next = acme.provisioning().await?.expect("a provisioning");
    assert_eq!(first.status(), Status::Cancelled);
    assert_eq!(first.updated_at(), next.updated_at());

    Ok(())
}

/// Whether the next read of `p115-acme`'s migrations first lets another process cancel its run,
/// once.
static CANCEL_WHILE_PUBLISHING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[laravel::test]
async fn a_tenant_isnt_made_ready_by_a_run_cancelled_as_it_is_made_ready() -> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    let shared = Shared::new();
    let versioned = || common::provisioning_provider().provision_with::<Versioned>();
    let app = shared.builder_providing(versioned()).create();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = sign_up("p115-acme").await?;
        work(&app).await;
        // Its second step waits a minute to try again.
        assert_eq!(status(&acme).await?, Some(Status::Building));
        let other = Mutex::new(Some(shared.encode()));
        // As the last step brings the tenant's migrations up to date, before it makes the tenant
        // ready, another process cancels the run, and the cancellation isn't recorded as it
        // happens.
        db::manager().before_executing(move |query| {
            let migrations = query.sql.contains("migrations")
                || format!("{:?}", query.bindings).contains("\"migrations\"");
            if !(query.connection.starts_with("tenant_p115-acme")
                && migrations
                && CANCEL_WHILE_PUBLISHING.swap(false, Ordering::SeqCst))
            {
                return Ok(());
            }
            let other = other
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("one cancel");
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let app = Shared::decode(&other)
                            .builder_providing(versioned())
                            .create();
                        app.scope(async || {
                            fail_recording_cancellations();
                            let runs = runs_for("p115-acme").await?;
                            let [run] = runs.as_slice() else {
                                panic!("one run, not {}", runs.len());
                            };
                            tenancy::central(
                                laravel::workflow::cancel(run.id)
                                    .reason("cancelled by hand")
                                    .into_future(),
                            )
                            .await
                            .map(drop)
                        })
                        .await
                    })
            })
            .join()
            .expect("the other process finished")
            .map_err(|error| laravel::Error::msg(format!("the cancel failed: {error:#}")))
        });
        app.travel(2.minutes());
        CANCEL_WHILE_PUBLISHING.store(true, Ordering::SeqCst);
        work(&app).await;
        assert!(
            !CANCEL_WHILE_PUBLISHING.load(Ordering::SeqCst),
            "the race was run"
        );

        assert_eq!(status(&acme).await?, Some(Status::Cancelled));
        assert!(acme.try_run(names()).await.is_err());

        Ok(())
    })
    .await
}

/// Whether the next write to a workflow run fails, once.
static FAIL_RUN_WRITE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[laravel::test(app = app)]
async fn cancelling_a_provisioning_again_cancels_the_run_it_couldnt_cancel_before(
    app: Application,
) -> laravel::Result<()> {
    use std::sync::atomic::Ordering;

    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p116-acme").await?;
    db::manager().before_executing(|query| {
        let sql = query.sql.replace(['`', '"'], "");
        if !query.read
            && sql.starts_with("update workflow_runs")
            && FAIL_RUN_WRITE.swap(false, Ordering::SeqCst)
        {
            return Err(laravel::Error::msg("the database went away"));
        }

        Ok(())
    });
    let status_of_run = || async {
        let runs = runs_for("p116-acme").await?;
        let [run] = runs.as_slice() else {
            panic!("one run, not {}", runs.len());
        };
        Ok::<_, laravel::Error>(run.status)
    };

    let provisioning = acme.provisioning().await?.expect("a provisioning");
    FAIL_RUN_WRITE.store(true, Ordering::SeqCst);
    assert!(provisioning.cancel().await.is_err());
    assert_eq!(status(&acme).await?, Some(Status::Cancelled));
    assert_eq!(status_of_run().await?, laravel::workflow::Status::Pending);

    assert!(provisioning.cancel().await?);
    assert_eq!(status_of_run().await?, laravel::workflow::Status::Cancelled);
    assert!(!provisioning.cancel().await?);

    Ok(())
}

/// The application, with its workflow runs on a connection of their own, `wf`, to the same
/// central database.
fn with_workflows_apart(shared: &Shared) -> Application {
    let url = shared.url.clone();
    shared
        .builder()
        .with_config(move |config, _| {
            config
                .database
                .add_connection("wf", laravel::config::database::ConnectionConfig::new(url));
            config.workflow.add_store(
                "database",
                laravel::config::workflow::DatabaseStore::new().connection("wf"),
            );
        })
        .create()
}

#[laravel::test]
async fn a_tenant_is_set_up_with_its_workflow_runs_on_another_connection_to_the_central_database()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = with_workflows_apart(&shared);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = sign_up("p117-acme").await?;
        work(&app).await;

        assert_eq!(status(&acme).await?, Some(Status::Ready));
        assert!(acme.try_run(names()).await.is_ok());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn cancelling_a_provisioning_in_a_transaction_that_rolls_back_leaves_its_run_going()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = with_workflows_apart(&shared);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = sign_up("p118-acme").await?;
        let provisioning = acme.provisioning().await?.expect("a provisioning");

        let rolled_back = tenancy::central(db::transaction(async |_| {
            let cancelled = provisioning.cancel().await?;
            Err::<(), _>(laravel::Error::msg(format!(
                "rolled back once cancel returned {cancelled}"
            )))
        }))
        .await;
        assert!(
            format!("{:#}", rolled_back.expect_err("rolled back"))
                .contains("rolled back once cancel returned true")
        );
        assert_eq!(status(&acme).await?, Some(Status::Pending));
        let runs = runs_for("p118-acme").await?;
        let [run] = runs.as_slice() else {
            panic!("one run, not {}", runs.len());
        };
        assert_eq!(run.status, laravel::workflow::Status::Pending);

        work(&app).await;
        assert_eq!(status(&acme).await?, Some(Status::Ready));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn retrying_a_provisioning_in_a_transaction_that_rolls_back_leaves_it_failed()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = with_workflows_apart(&shared);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        set(&FAILING, "p119-acme", true);
        let acme = sign_up("p119-acme").await?;
        work(&app).await;
        assert_eq!(status(&acme).await?, Some(Status::Failed));
        set(&FAILING, "p119-acme", false);
        let provisioning = acme.provisioning().await?.expect("a provisioning");

        let rolled_back = tenancy::central(db::transaction(async |_| {
            let retried = provisioning.retry().await?;
            Err::<(), _>(laravel::Error::msg(format!(
                "rolled back once retry returned {retried}"
            )))
        }))
        .await;
        assert!(
            format!("{:#}", rolled_back.expect_err("rolled back"))
                .contains("rolled back once retry returned true")
        );
        work(&app).await;
        assert_eq!(status(&acme).await?, Some(Status::Failed));

        // Retried once it commits.
        assert!(tenancy::central(db::transaction(async |_| provisioning.retry().await)).await?);
        work(&app).await;
        assert_eq!(status(&acme).await?, Some(Status::Ready));

        Ok(())
    })
    .await
}

/// Runs on PostgreSQL and MySQL. On SQLite, the workflow connection's transaction would wait for
/// the central one's, which holds the file.
#[laravel::test]
async fn cancelling_a_provisioning_in_a_workflow_transaction_inside_a_central_one_that_rolls_back_cancels_nothing()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_err() {
        return Ok(());
    }
    let shared = Shared::new();
    let app = with_workflows_apart(&shared);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = sign_up("p120-acme").await?;
        let provisioning = acme.provisioning().await?.expect("a provisioning");

        // The workflow connection's transaction commits; the central one rolls back.
        let rolled_back = tenancy::central(db::transaction(async |_| {
            let cancelled = db::connection("wf")?
                .transaction(async |_| provisioning.cancel().await)
                .await?;
            Err::<(), _>(laravel::Error::msg(format!(
                "rolled back once cancel returned {cancelled}"
            )))
        }))
        .await;
        assert!(
            format!("{:#}", rolled_back.expect_err("rolled back"))
                .contains("rolled back once cancel returned true")
        );
        assert_eq!(status(&acme).await?, Some(Status::Pending));
        let runs = runs_for("p120-acme").await?;
        let [run] = runs.as_slice() else {
            panic!("one run, not {}", runs.len());
        };
        assert_eq!(run.status, laravel::workflow::Status::Pending);

        Ok(())
    })
    .await
}

/// The `DatabaseCreated` events of the app below, kept after their listener returned.
static KEPT: Mutex<Vec<laravel::event::Event<tenancy::events::DatabaseCreated>>> =
    Mutex::new(Vec::new());

async fn keep(event: laravel::event::Event<tenancy::events::DatabaseCreated>) {
    KEPT.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(event);
}

/// As [`app`], keeping each `DatabaseCreated` event, with a second connection to the central
/// database.
fn keeping() -> Application {
    common::create_from(
        common::configure_providing(common::provisioning_provider().provision_with::<Onboard>())
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
            ])
            .with_events(|events, _| {
                events.listen(keep);
            })
            .with_config(|config, _| {
                let central = config
                    .database
                    .connections
                    .get("central")
                    .expect("the central connection")
                    .clone();
                config.database.add_connection("other", central);
            }),
    )
}

#[laravel::test(app = keeping)]
async fn an_event_never_enters_a_tenant_its_callers_transaction_closed(
    app: Application,
) -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_err() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p200-acme").await?;
    let ada = ada().await?;
    ada.attach(&acme).await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    let event = KEPT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|event| event.tenant_key() == "p200-acme")
        .cloned()
        .expect("the event");
    let started = std::sync::atomic::AtomicBool::new(false);

    // The caller's transaction moves the tenant away, detaches Ada there, which closes it until
    // it's checked, and moves it back home, where Ada's copy is still in place. The event, run
    // with another connection selected, reads outside the transaction unless told otherwise.
    let entered = tenancy::central(db::transaction(async |_| {
        let move_to = async |database: Option<&str>| {
            db::table("tenants")
                .filter(col("slug").eq("p200-acme"))
                .update(values! { database: database })
                .await
        };
        move_to(Some("p200_elsewhere")).await?;
        let away = tenant_named("p200-acme").await?.expect("acme");
        ada.detach(&away).await?;
        move_to(None).await?;
        let entered = db::using_connection(
            "other",
            event.run(async {
                started.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }),
        )
        .await;

        Err::<(), _>(laravel::Error::msg(format!(
            "rolled back after {entered:?}"
        )))
    }))
    .await
    .expect_err("rolled back");
    assert!(
        !started.load(std::sync::atomic::Ordering::SeqCst),
        "entered a tenant with a copy that should be gone: {entered:#}"
    );

    Ok(())
}

/// As [`keeping`], with one connection to the central database.
fn keeping_on_one_central_connection() -> Application {
    common::create_from(
        common::configure_providing(common::provisioning_provider().provision_with::<Onboard>())
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
                ("DB_MAX_CONNECTIONS", "1"),
            ])
            .with_events(|events, _| {
                events.listen(keep);
            }),
    )
}

#[laravel::test(app = keeping_on_one_central_connection)]
async fn a_ready_tenants_event_runs_in_a_central_transaction_opened_in_tenant_work_on_one_connection(
    app: Application,
) -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_err() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p201-acme").await?;
    let globex = sign_up("p201-globex").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert_eq!(status(&globex).await?, Some(Status::Ready));
    let event = KEPT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|event| event.tenant_key() == "p201-acme")
        .cloned()
        .expect("the event");

    // Globex's work opens a central transaction, which holds the only central connection, and
    // runs acme's event in it. Its provisioning is checked in that transaction.
    let ran = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        Box::pin(globex.run(async {
            db::connection("central")?
                .transaction(async |_| Box::pin(event.run(async { Ok(tenancy::key()) })).await)
                .await
        })),
    )
    .await
    .expect("the event must not wait for the transaction's own connection");
    assert_eq!(ran?.as_deref(), Some("p201-acme"));

    Ok(())
}

#[laravel::test(app = keeping_on_one_central_connection)]
async fn a_ready_tenant_is_built_in_a_central_transaction_opened_in_tenant_work_on_one_connection(
    app: Application,
) -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_err() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p202-acme").await?;
    let globex = sign_up("p202-globex").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert_eq!(status(&globex).await?, Some(Status::Ready));

    // Globex's work opens a central transaction, which holds the only central connection, and
    // builds acme's database again in it. Acme's provisioning is checked in that transaction,
    // before and after the database is made.
    let built = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        Box::pin(globex.run(async {
            db::connection("central")?
                .transaction(async |_| Box::pin(acme.create_database()).await)
                .await
        })),
    )
    .await
    .expect("building must not wait for the transaction's own connection");
    built?;

    Ok(())
}

#[laravel::test(app = keeping_on_one_central_connection)]
async fn a_ready_tenant_is_dropped_in_a_central_transaction_opened_in_tenant_work_on_one_connection(
    app: Application,
) -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_err() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("p203-acme").await?;
    let globex = sign_up("p203-globex").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert_eq!(status(&globex).await?, Some(Status::Ready));

    // Globex's work opens a central transaction, which holds the only central connection, and
    // drops acme's database in it. Acme's provisioning is checked in that transaction.
    let dropped = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        Box::pin(globex.run(async {
            db::connection("central")?
                .transaction(async |_| Box::pin(acme.drop_database()).await)
                .await
        })),
    )
    .await
    .expect("dropping must not wait for the transaction's own connection");
    dropped?;

    Ok(())
}

fn short_of_room() -> Application {
    common::create_from(
        common::configure_providing(common::provisioning_provider().provision_with::<Onboard>())
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
                ("TENANCY_MAX_OPEN_TENANTS", "1"),
                ("TENANCY_OPEN_TENANT_WAIT", "30"),
            ]),
    )
}

#[laravel::test(app = short_of_room)]
async fn an_on_ready_whose_tenant_is_deleted_while_it_waits_for_room_never_runs(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    set(&FAILING_READY, "p-room-acme", true);
    let acme = sign_up("p-room-acme").await?;
    let globex = sign_up("p-room-globex").await?;
    work(&app).await;
    assert_eq!(status(&acme).await?, Some(Status::Ready));
    assert_eq!(status(&globex).await?, Some(Status::Ready));
    set(&FAILING_READY, "p-room-acme", false);
    app.command("provisioning:dispatch --after=0 --notify-after=0")
        .await
        .assert_successful();
    let before = ran("p-room-acme", "on_ready");

    // Globex holds the only pool while acme's `on_ready` waits for room, and acme is deleted
    // through its model, its database left behind, before the pool comes free.
    let (held, holding) = tokio::sync::oneshot::channel();
    let busy = laravel::task::spawn(async move {
        globex
            .run(async move {
                let _ = held.send(());
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                tenancy::central(async { acme.delete().await }).await?;
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                Ok::<_, laravel::Error>(())
            })
            .await
    });
    holding.await.expect("globex is at work");
    work(&app).await;
    busy.await.expect("no panic")?;

    assert_eq!(ran("p-room-acme", "on_ready"), before);

    Ok(())
}

#[laravel::test]
async fn work_waiting_for_room_as_another_process_tears_its_tenant_down_never_runs()
-> laravel::Result<()> {
    let shared = Shared::new();
    // This process has room for one tenant's pool, and waits for room for another.
    let app = shared
        .builder_providing(common::provider())
        .with_envs([
            ("TENANCY_MAX_OPEN_TENANTS", "1"),
            ("TENANCY_OPEN_TENANT_WAIT", "30"),
        ])
        .create();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = common::tenant("p210-acme").await?;
        let globex = common::tenant("p210-globex").await?;

        // `globex` holds the only pool. Meanwhile, with work as acme waiting for room, another
        // process claims acme's teardown, whose drain it can't finish there yet: acme's database
        // is still there, and acme is closed.
        let other = shared.encode();
        let acme_id = acme.id;
        let (held, holding) = tokio::sync::oneshot::channel();
        let busy = {
            let globex = globex.clone();
            laravel::task::spawn(async move {
                globex
                    .run(async move {
                        let _ = held.send(());
                        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                        let claimed = std::thread::spawn(move || {
                            tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .expect("a runtime")
                                .block_on(claim_held_open(&other, acme_id))
                        });
                        tokio::task::spawn_blocking(move || claimed.join())
                            .await
                            .expect("joined")
                            .expect("no panic")?;
                        Ok::<_, laravel::Error>(())
                    })
                    .await
            })
        };
        holding.await.expect("globex is at work");
        // Acme's database isn't open in this process yet, so this waits for room.
        let ran = acme
            .try_run(async { create!(Project { name: "late" }).await.map(drop) })
            .await;
        busy.await.expect("no panic")?;

        // It woke to room, and found acme closed.
        assert!(ran.is_err(), "{ran:?}");
        assert!(names().await?.is_empty());
        let teardown = acme.deprovisioning().await?.expect("claimed");
        assert_eq!(teardown.status(), tenancy::lifecycle::Status::Failed);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn work_checking_a_cold_pool_as_another_process_tears_its_tenant_down_never_runs()
-> laravel::Result<()> {
    let shared = Shared::new();
    let app = shared.builder_providing(common::provider()).create();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = common::tenant("p211-acme").await?;
        // A process that hasn't opened acme's pool yet: the work below checks acme's database
        // before it uses it.
        let fresh = shared.builder_providing(common::provider()).create();
        let other = shared.encode();
        let acme_id = acme.id;
        fresh
            .scope(async || {
                // As the check reads the database's mark, another process claims acme's
                // teardown, whose drain gives up there: acme's database is still there.
                let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let once = std::sync::Arc::clone(&fired);
                db::manager().before_executing(move |query| {
                    if query.sql.contains("tenancy_identity")
                        && !once.swap(true, std::sync::atomic::Ordering::SeqCst)
                    {
                        let other = other.clone();
                        std::thread::spawn(move || {
                            tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .expect("a runtime")
                                .block_on(claim_held_open(&other, acme_id))
                        })
                        .join()
                        .expect("no panic")?;
                    }
                    Ok(())
                });
                let acme = Tenant::query()
                    .filter(Tenant::id.eq(acme_id))
                    .first()
                    .await?
                    .expect("acme");
                let ran = acme
                    .try_run(async { create!(Project { name: "late" }).await.map(drop) })
                    .await;

                assert!(
                    fired.load(std::sync::atomic::Ordering::SeqCst),
                    "the check ran"
                );
                assert!(ran.is_err(), "{ran:?}");
                let teardown = acme.deprovisioning().await?.expect("claimed");
                assert_eq!(teardown.status(), tenancy::lifecycle::Status::Failed);

                Ok::<_, laravel::Error>(())
            })
            .await?;
        assert!(
            acme.try_run(names()).await.is_err(),
            "closed in the first process too"
        );

        Ok(())
    })
    .await
}

/// Runs on PostgreSQL, where a repeatable-read transaction reads from a snapshot.
#[laravel::test]
async fn a_snapshot_transaction_never_lets_work_in_after_another_process_tears_the_tenant_down()
-> laravel::Result<()> {
    if !std::env::var("TENANCY_TEST_SERVER").is_ok_and(|server| server.starts_with("postgres")) {
        return Ok(());
    }
    let shared = Shared::new();
    // Writes, and reads that must see what's committed, go to `DB_WRITE_URL`, and the source
    // names a database there isn't. Tenants' schemas are in the source's database, so with a
    // schema each the source is the real one.
    let mut builder = shared.builder_providing(common::provider());
    if shared.isolation == "database" {
        builder = builder
            .with_env("DATABASE_URL", format!("{}_missing", shared.url))
            .with_env("DB_WRITE_URL", shared.url.as_str());
    }
    let app = builder.create();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = common::tenant("p212-acme").await?;
        // Its pool is open and checked, so the work below is let in without another check.
        acme.run(names()).await?;
        let other = shared.encode();
        let acme_id = acme.id;
        let ran = db::transaction(async |_| {
            db::manager()
                .default_connection()?
                .query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
                .statement()
                .await?;
            // The snapshot is taken by the first read.
            Tenant::query().count().await?;
            let claimed = std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(claim_held_open(&other, acme_id))
            });
            tokio::task::spawn_blocking(move || claimed.join())
                .await
                .expect("joined")
                .expect("no panic")?;

            let ran = acme.try_run(names()).await;
            let created = acme.create_database().await;

            Ok((ran, created))
        })
        .await?;

        let (ran, created) = ran;
        let error = created.expect_err("closed for good");
        assert!(error.to_string().contains("closed for good"), "{error}");
        assert!(ran.is_err(), "{ran:?}");

        Ok(())
    })
    .await
}

/// In another process, claims the teardown of the tenant whose primary key is `id` while work
/// there holds the tenant's database, so the claim commits and its drain gives up.
async fn claim_held_open(shared: &str, id: i64) -> laravel::Result<()> {
    let app = Shared::decode(shared)
        .builder_providing(common::provider())
        .with_env("TENANCY_DROP_WAIT", "1")
        .create();
    app.scope(async || {
        let acme = Tenant::query()
            .filter(Tenant::id.eq(id))
            .first()
            .await?
            .expect("acme");
        let (started, begun) = tokio::sync::oneshot::channel::<()>();
        let (finish, finished) = tokio::sync::oneshot::channel::<()>();
        let holder = acme.clone();
        let hold = laravel::task::spawn(async move {
            holder
                .run(async {
                    db::transaction(async |_| {
                        let _ = started.send(());
                        let _ = finished.await;
                        Ok(())
                    })
                    .await
                })
                .await
        });
        let _ = begun.await;
        let refused = acme.deprovision().await;
        let _ = finish.send(());
        hold.await.expect("no panic")?;
        assert!(refused.is_err(), "the drain gave up");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_pool_cannot_reconnect_after_another_process_reuses_its_database() -> laravel::Result<()>
{
    let shared = Shared::new();
    let app = shared.pool_app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        create!(Project { name: "Central" }).await?;
        let first = common::tenant("acme").await?;
        first
            .run(async {
                create!(Project { name: "Old" }).await?;
                assert_eq!(names().await?, ["Old"]);
                let connection = db::manager().default_connection()?;
                assert!(shared.process("pool-replace", None).await);
                // PostgreSQL has already ended this session with DROP DATABASE ... WITH
                // (FORCE). Other backends may still have the original socket or file open.
                if connection.driver() != db::Driver::Postgres || shared.isolation == "schema" {
                    connection.disconnect();
                }
                assert!(names().await.is_err());
                assert!(
                    connection
                        .query("UPDATE projects SET name = 'Late'")
                        .statement()
                        .await
                        .is_err()
                );
                Ok::<_, laravel::Error>(())
            })
            .await?;
        let next = Tenant::query()
            .filter(Tenant::slug.eq("acme"))
            .first_or_fail()
            .await?;
        assert_ne!(first.id, next.id);
        assert_eq!(next.run(names()).await?, ["New"]);
        assert_eq!(names().await?, ["Central"]);
        Ok(())
    })
    .await
}

#[laravel::test(app = app)]
async fn ordinary_admission_reads_the_tenant_and_provisioning_together(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = sign_up("joined-acme").await?;
    work(&app).await;
    acme.try_run(async {}).await?;
    let queries = std::sync::Arc::new(Mutex::new(Vec::new()));
    let log = queries.clone();
    db::listen(move |query| {
        let sql = query.sql.to_ascii_lowercase();
        if sql.contains("tenants") || sql.contains("tenant_provisions") {
            log.lock().unwrap().push(sql);
        }
    });
    let started = std::time::Instant::now();
    for _ in 0..20 {
        acme.try_run(async {
            assert_eq!(tenancy::id(), Some(acme.id.to_string()));
        })
        .await?;
    }
    let queries = queries.lock().unwrap();
    eprintln!(
        "20 warm bindings: {:?}, {} tenant reads",
        started.elapsed(),
        queries.len()
    );
    assert_eq!(queries.len(), 20, "{:?}", queries.first());
    assert!(
        queries
            .iter()
            .all(|query| query.contains("tenant_provisions") && query.contains("tenants"))
    );
    Ok(())
}

#[laravel::test(app = app)]
async fn an_open_sweep_does_not_open_an_unprovisioned_tenants_database(
    app: Application,
) -> laravel::Result<()> {
    use tenancy::console::{Outcome, Tenants};
    app.command("migrate --force").await.assert_successful();
    sign_up("notready").await?;
    let report = Tenants::default()
        .only_open()
        .for_each(
            |_: &Tenant| true,
            |_| async { Err(laravel::Error::msg("the callback ran before provisioning")) },
        )
        .await?;
    assert!(
        matches!(&report.outcomes[..],[Outcome::Skipped(key)] if key=="notready"),
        "{report:?}"
    );
    assert!(places_named("notready").await?.is_empty());
    Ok(())
}

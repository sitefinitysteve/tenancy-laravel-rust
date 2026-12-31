//! Tearing a tenant down for good: `tenant.deprovision()`, which keeps the tenant's row, and
//! `tenants:prune`, which deletes a closed tenant's, and finishes any teardown that stopped
//! partway.

mod common;

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use common::{Project, Tenant, names, tenant};
use laravel::db;
use laravel::event::Event;
use laravel::model::create;
use laravel::queue::{Queueable, job};
use laravel::time::ToSpan;
use tenancy::TenantOperations as _;
use tenancy::events::TenantDeprovisioned;
use tenancy::lifecycle::Status;
use tenancy::queue::TenantAware;
use tenancy::testing::prelude::*;

/// The teardown IDs the `TenantDeprovisioned` listener saw, by tenant key. Tests in this file run
/// at once, so each uses keys of its own.
static FINISHED: Mutex<Option<HashMap<String, Vec<String>>>> = Mutex::new(None);

async fn deprovisioned(event: Event<TenantDeprovisioned>) -> laravel::Result<()> {
    FINISHED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .entry(event.tenant_key().to_owned())
        .or_default()
        .push(event.id().to_owned());

    Ok(())
}

/// The teardowns announced for `key`, once `tenants:dispatch-events` has delivered what's due:
/// on the `sync` queue, the scheduled command delivers lifecycle events.
async fn announced(app: &Application, key: &str) -> Vec<String> {
    app.command("tenants:dispatch-events")
        .await
        .assert_successful();

    finished(key)
}

fn finished(key: &str) -> Vec<String> {
    FINISHED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .get(key)
        .cloned()
        .unwrap_or_default()
}

/// The test application, with closing tenants and the `sync` queue, listening for
/// `TenantDeprovisioned`.
fn create() -> Application {
    common::create_from(common::configure().with_events(|events, _| {
        events.listen(deprovisioned);
    }))
}

/// As [`create`], with a one-second `TENANCY_DROP_WAIT`.
fn impatient() -> Application {
    common::create_from(
        common::configure()
            .with_env("TENANCY_DROP_WAIT", "1")
            .with_events(|events, _| {
                events.listen(deprovisioned);
            }),
    )
}

async fn find(slug: &str) -> laravel::Result<Option<Tenant>> {
    Tenant::query().filter(Tenant::slug.eq(slug)).first().await
}

/// Whether the tenant's data is gone: once its kept row is deleted, a new tenant given its key
/// starts empty. A database left behind would be refused to it, as another tenant's.
async fn data_is_gone(slug: &str) -> laravel::Result<bool> {
    Tenant::query()
        .filter(Tenant::slug.eq(slug))
        .delete()
        .await?;
    let next = tenant(slug).await?;

    Ok(next.run(names()).await?.is_empty())
}

async fn central_projects() -> laravel::Result<usize> {
    let projects = tenancy::central(Project::query().get()).await?;

    Ok(projects.len())
}

/// Runs `work` as `tenant` with a transaction open until `hold` resolves, and returns once the
/// transaction has begun.
async fn holding(
    tenant: &Tenant,
    hold: tokio::sync::oneshot::Receiver<()>,
) -> tokio::task::JoinHandle<laravel::Result<()>> {
    let (started, begun) = tokio::sync::oneshot::channel::<()>();
    let tenant = tenant.clone();
    let busy = laravel::task::spawn(async move {
        tenant
            .run(async {
                db::transaction(async |_| {
                    create!(Project { name: "Busy" }).await?;
                    let _ = started.send(());
                    let _ = hold.await;

                    Ok(())
                })
                .await
            })
            .await
    });
    let _ = begun.await;

    busy
}

#[laravel::test(app = create)]
async fn a_deprovisioned_tenant_loses_its_data_and_keeps_its_row(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("d1-acme").await?;
    let globex = tenant("d1-globex").await?;
    acme.run(async {
        create!(Project {
            name: "Acme's secret"
        })
        .await
    })
    .await?;
    globex
        .run(async {
            create!(Project {
                name: "Globex's plan"
            })
            .await
        })
        .await?;
    let central = central_projects().await?;

    let teardown = acme.deprovision().await?;
    assert!(teardown.is_complete());
    assert_eq!(teardown.status(), Status::Completed);

    // The row stays, for billing or audit. Nothing runs as the tenant again.
    assert!(find("d1-acme").await?.is_some(), "its row is kept");
    assert!(acme.try_run(names()).await.is_err(), "it can't run");
    app.get("/projects")
        .for_tenant(&acme)
        .await
        .assert_not_found();
    // Put down for maintenance afterwards, it's still gone, not down.
    Tenant::query()
        .filter(Tenant::slug.eq("d1-acme"))
        .update()
        .name("Down")
        .await?;
    let down = find("d1-acme").await?.expect("its row is kept");
    app.get("/projects")
        .for_tenant(&down)
        .await
        .assert_not_found();
    // Its database is gone, and the other tenant and central keep theirs.
    assert_eq!(globex.run(names()).await?, ["Globex's plan"]);
    assert_eq!(central_projects().await?, central);

    // The completion was announced once.
    assert_eq!(announced(&app, "d1-acme").await, [teardown.id().to_owned()]);
    assert_eq!(announced(&app, "d1-acme").await, [teardown.id().to_owned()]);

    // Its database was dropped.
    assert!(data_is_gone("d1-acme").await?);

    Ok(())
}

#[laravel::test(app = create)]
async fn an_app_without_provisioning_needs_no_provisions_table(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // An app that never turned provisioning on has no `tenant_provisions` table.
    db::manager()
        .default_connection()?
        .query(db::AssertSqlSafe("DROP TABLE tenant_provisions"))
        .statement()
        .await?;
    let acme = tenant("d15-acme").await?;

    let teardown = acme.deprovision().await?;
    assert_eq!(teardown.status(), Status::Completed);
    assert!(acme.try_run(names()).await.is_err(), "it can't run");

    Ok(())
}

#[laravel::test(app = create)]
async fn a_value_loaded_while_pending_never_tears_down_the_customer_given_it(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let kept = Tenant::query()
        .filter(Tenant::name.eq("Pending"))
        .first()
        .await?
        .expect("a pending tenant");
    let error = kept.deprovision().await.expect_err("a pending tenant");
    assert!(error.to_string().contains("pending tenant"), "{error}");

    // A sign-up is handed it, and the value loaded before that is used afterwards.
    let customer = Tenant::pull_pending().await?.expect("handed out");
    assert_eq!(customer.id, kept.id);
    let error = kept
        .deprovision()
        .await
        .expect_err("loaded while it was pending");
    assert!(error.to_string().contains("pending tenant"), "{error}");
    assert!(
        customer.deprovisioning().await?.is_none(),
        "nothing claimed"
    );
    assert!(customer.run(names()).await.is_ok(), "the customer runs");

    Ok(())
}

#[laravel::test(app = create)]
async fn a_pending_tenant_never_closes_and_its_customer_never_inherits_a_closing_date(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let mut pending = Tenant::query()
        .filter(Tenant::name.eq("Pending"))
        .first()
        .await?
        .expect("a pending tenant");
    let error = pending.close_in(1.day()).await.expect_err("pending");
    assert!(error.to_string().contains("pending tenant"), "{error}");

    // A closing date set another way, as before this release: past it, the pending tenant isn't
    // torn down, since a sign-up could be handed it at any moment.
    Tenant::query()
        .filter(Tenant::id.eq(pending.id))
        .update()
        .closes_at(Some(laravel::now().timestamp()))
        .await?;
    app.travel(1.day());
    app.command("tenants:prune")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("is a pending tenant");
    assert!(pending.deprovisioning().await?.is_none());

    // Handed out, the customer doesn't inherit the date, and nothing tears them down.
    let mut customer = Tenant::pull_pending().await?.expect("handed out");
    assert_eq!(customer.id, pending.id);
    assert!(customer.closes_at.is_none(), "the closing date is cleared");
    app.command("tenants:prune").await.assert_successful();
    assert!(customer.deprovisioning().await?.is_none());
    assert!(customer.run(names()).await.is_ok());

    // The value loaded while it was pending can't close the customer either.
    let error = pending
        .close_in(1.day())
        .await
        .expect_err("loaded while pending");
    assert!(error.to_string().contains("pending tenant"), "{error}");
    assert!(
        find(&customer.slug)
            .await?
            .expect("kept")
            .closes_at
            .is_none()
    );
    // Nor rename it, which would hand back the customer's model in its place.
    let error = pending
        .rename("d29-renamed")
        .await
        .expect_err("loaded while pending");
    assert!(
        format!("{error:#}").contains("handed to a sign-up"),
        "{error:#}"
    );
    assert!(find(&customer.slug).await?.is_some(), "its key is kept");
    // Nor reopen it once the customer has chosen to close.
    customer.close_in(1.day()).await?;
    let error = pending.reopen().await.expect_err("loaded while pending");
    assert!(
        format!("{error:#}").contains("handed to a sign-up"),
        "{error:#}"
    );
    assert!(
        find(&customer.slug)
            .await?
            .expect("kept")
            .closes_at
            .is_some(),
        "the customer still closes"
    );
    assert!(pending.deprovision().await.is_err());
    assert!(customer.deprovisioning().await?.is_none());

    Ok(())
}

#[laravel::test(app = create)]
async fn deprovisioning_again_returns_the_same_teardown(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("d2-acme").await?;

    let first = acme.deprovision().await?;
    let again = acme.deprovision().await?;
    assert_eq!(again.id(), first.id());
    let found = acme.deprovisioning().await?.expect("a teardown");
    assert_eq!(found.id(), first.id());
    assert!(
        !found.retry().await?,
        "it's complete, so there's nothing to take up"
    );
    assert_eq!(announced(&app, "d2-acme").await, [first.id().to_owned()]);

    // A tenant with none has none.
    let globex = tenant("d2-globex").await?;
    assert!(globex.deprovisioning().await?.is_none());

    Ok(())
}

#[laravel::test(app = create)]
async fn a_deprovisioned_tenant_cant_be_built_renamed_or_reopened(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let mut acme = tenant("d3-acme").await?;
    acme.close_in(10.days()).await?;

    acme.deprovision().await?;

    // Retiring a tenant supersedes its closing date: it's kept, not deleted when the date comes.
    let mut acme = find("d3-acme").await?.expect("kept");
    assert_eq!(acme.closes_at, None);
    assert!(!acme.reopen().await?, "a torn-down tenant can't reopen");
    assert!(acme.close_in(1.day()).await.is_err());
    app.travel(20.days());
    app.command("tenants:prune").await.assert_successful();
    assert!(
        find("d3-acme").await?.is_some(),
        "a retained tenant is never pruned"
    );

    // Nothing gives it a database or a key again.
    let error = acme.create_database().await.expect_err("closed for good");
    assert!(error.to_string().contains("closed for good"), "{error}");
    assert!(acme.migrate().await.is_err());
    let error = acme
        .rename("d3-renamed")
        .await
        .expect_err("closed for good");
    assert!(format!("{error:#}").contains("torn down"), "{error:#}");
    assert!(find("d3-acme").await?.is_some());

    Ok(())
}

#[laravel::test(app = create)]
async fn a_stale_handle_cant_tear_down_a_renamed_tenant(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let stale = tenant("d4-acme").await?;
    let mut current = find("d4-acme").await?.expect("acme");
    current.rename("d4-renamed").await?;

    assert!(
        stale.deprovision().await.is_err(),
        "it changed since it was loaded"
    );
    assert!(
        current.deprovisioning().await?.is_none(),
        "nothing was claimed"
    );

    Ok(())
}

#[laravel::test(app = impatient)]
async fn work_begun_before_a_rename_holds_up_the_teardown(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("d14-acme").await?;

    // Work as the tenant, begun under its old key, is still running when it's renamed.
    let (finish, hold) = tokio::sync::oneshot::channel();
    let busy = holding(&acme, hold).await;
    let mut current = find("d14-acme").await?.expect("acme");
    current.rename("d14-renamed").await?;
    let error = current
        .deprovision()
        .await
        .expect_err("the drain waits for the work begun under the old key");
    let _ = finish.send(());
    busy.await.expect("the work finished")?;
    assert!(
        format!("{error:#}").contains("TENANCY_DROP_WAIT"),
        "{error:#}"
    );

    let teardown = current.deprovisioning().await?.expect("claimed");
    assert_eq!(teardown.status(), Status::Failed);
    assert!(teardown.retry().await?);
    let teardown = current.deprovisioning().await?.expect("claimed");
    assert_eq!(teardown.status(), Status::Completed);

    Ok(())
}

#[laravel::test(app = impatient)]
async fn work_an_earlier_drop_gave_up_on_holds_up_the_teardown_after_a_rename(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("d23-acme").await?;

    // An ordinary drop gives up on work that's still running, which stays waited on.
    let (finish, hold) = tokio::sync::oneshot::channel();
    let busy = holding(&acme, hold).await;
    let error = acme.drop_database().await.expect_err("the drain gives up");
    assert!(
        format!("{error:#}").contains("TENANCY_DROP_WAIT"),
        "{error:#}"
    );

    // Renamed meanwhile, the tenant's teardown still waits for that work.
    let mut current = find("d23-acme").await?.expect("acme");
    current.rename("d23-renamed").await?;
    let error = current
        .deprovision()
        .await
        .expect_err("the drain waits for the work the first drop gave up on");
    let _ = finish.send(());
    busy.await.expect("the work finished")?;
    assert!(
        format!("{error:#}").contains("TENANCY_DROP_WAIT"),
        "{error:#}"
    );

    let teardown = current.deprovisioning().await?.expect("claimed");
    assert!(teardown.retry().await?);

    Ok(())
}

#[laravel::test(app = create)]
async fn a_tenant_cant_be_deprovisioned_from_its_own_work(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("d5-acme").await?;

    let inside = acme.clone();
    let error = acme
        .run(async move { inside.deprovision().await.map(drop) })
        .await
        .expect_err("it runs centrally");
    assert!(error.to_string().contains("runs centrally"), "{error}");
    // Nor from a central transaction, whose rollback couldn't bring a database back.
    let error = db::transaction(async |_| acme.deprovision().await.map(drop))
        .await
        .expect_err("not in a transaction");
    assert!(error.to_string().contains("central transaction"), "{error}");
    assert!(acme.deprovisioning().await?.is_none());
    assert!(acme.run(names()).await.is_ok());

    Ok(())
}

#[laravel::test(app = queued)]
async fn a_job_a_tenant_dispatched_cant_tear_it_down_from_central_work(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("d28-acme").await?;
    acme.run(async {
        DeprovisionCentrally {
            slug: "d28-acme".to_owned(),
        }
        .dispatch()
        .await
        .map(drop)
    })
    .await?;

    app.command("queue:work --stop-when-empty").await;

    let told = TOLD.lock().unwrap_or_else(PoisonError::into_inner).take();
    assert!(
        told.as_deref()
            .is_some_and(|told| told.contains("runs centrally")),
        "{told:?}"
    );
    assert!(acme.deprovisioning().await?.is_none());
    assert!(acme.run(names()).await.is_ok());

    Ok(())
}

#[laravel::test(app = create)]
async fn a_tenant_deleted_while_its_teardown_waits_has_nothing_dropped(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("d30-acme").await?;
    // Work as the tenant holds the teardown's drain open, and the tenant's row is deleted
    // meanwhile, as another process might through the model.
    let (finish, hold) = tokio::sync::oneshot::channel();
    let busy = holding(&acme, hold).await;
    let tearing = acme.clone();
    let teardown = laravel::task::spawn(async move { tearing.deprovision().await.map(drop) });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    Tenant::query()
        .filter(Tenant::slug.eq("d30-acme"))
        .delete()
        .await?;
    let _ = finish.send(());
    busy.await.expect("the work finished")?;
    let error = teardown
        .await
        .expect("no panic")
        .expect_err("deleted meanwhile");
    assert!(format!("{error:#}").contains("was deleted"), "{error:#}");

    // Its database is left for someone to check, not dropped for a tenant no one can find.
    let left = places_named("d30-acme").await?;
    assert!(
        left.iter()
            .any(|name| !name.ends_with("-wal") && !name.ends_with("-shm")),
        "{left:?}"
    );

    Ok(())
}

#[laravel::test(app = impatient)]
async fn a_teardown_that_times_out_stays_closed_and_is_retried(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("d6-acme").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;

    // Work as the tenant holds a transaction open past `TENANCY_DROP_WAIT`.
    let (finish, hold) = tokio::sync::oneshot::channel();
    let busy = holding(&acme, hold).await;
    let error = acme.deprovision().await.expect_err("the drain gives up");
    let _ = finish.send(());
    busy.await.expect("the work finished")?;
    assert!(
        format!("{error:#}").contains("TENANCY_DROP_WAIT"),
        "{error:#}"
    );

    // It's claimed and failed, closed to new work, and nothing was dropped.
    let teardown = acme.deprovisioning().await?.expect("claimed");
    assert_eq!(teardown.status(), Status::Failed);
    assert!(acme.try_run(names()).await.is_err(), "closed to new work");
    let (ok, found) = check(&app).await;
    assert!(!ok);
    assert!(
        found.contains(&("deprovision-failed".to_owned(), "d6-acme".to_owned())),
        "{found:?}"
    );
    assert!(announced(&app, "d6-acme").await.is_empty());

    // Not retried from a central transaction, whose rollback couldn't bring a database back.
    let error = db::transaction(async |_| teardown.retry().await)
        .await
        .expect_err("not in a transaction");
    assert!(error.to_string().contains("central transaction"), "{error}");
    assert_eq!(
        acme.deprovisioning().await?.expect("claimed").status(),
        Status::Failed
    );

    // With the work done, the retry finishes it.
    assert!(teardown.retry().await?);
    let teardown = acme.deprovisioning().await?.expect("claimed");
    assert_eq!(teardown.status(), Status::Completed);
    assert_eq!(announced(&app, "d6-acme").await, [teardown.id().to_owned()]);
    let (ok, found) = check(&app).await;
    assert!(ok, "{found:?}");
    assert!(data_is_gone("d6-acme").await?);

    Ok(())
}

#[laravel::test(app = impatient)]
async fn a_torn_down_tenant_is_left_out_of_runs_for_every_tenant_and_never_adopted(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("d19-acme").await?;
    let globex = tenant("d19-globex").await?;
    // Acme's teardown is claimed and stops before anything is dropped, so its database is there.
    let (finish, hold) = tokio::sync::oneshot::channel();
    let busy = holding(&acme, hold).await;
    let _ = acme.deprovision().await.expect_err("the drain gives up");
    let _ = finish.send(());
    busy.await.expect("the work finished")?;

    // A run for every tenant leaves it out; one that names it is refused.
    let migrated = app.command("tenants:migrate").await;
    migrated.assert_successful();
    assert!(
        !migrated.error_output().contains("d19-acme"),
        "{}",
        migrated.error_output()
    );
    assert!(globex.run(names()).await.is_ok());
    app.command("tenants:migrate --tenant d19-acme")
        .await
        .assert_exit_code(1);

    // Its database is never marked as its own again.
    app.command("tenants:adopt --tenant d19-acme --force")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("closed for good");

    // Dropping every tenant's database, as before `migrate:fresh`, leaves its database to its
    // teardown, and says so: `migrate:fresh` would otherwise leave it with nothing to find it.
    let id = acme
        .deprovisioning()
        .await?
        .expect("claimed")
        .id()
        .to_owned();
    let dropped = app.command("tenants:drop --force").await;
    dropped
        .assert_exit_code(1)
        .assert_error_output_contains("d19-globex: dropped.")
        .assert_error_output_contains(&format!("d19-acme: its teardown `{id}` is unfinished"));
    let left = places_named("d19-acme").await?;
    assert!(
        left.iter().any(|name| !name.contains("globex")),
        "left to its teardown"
    );
    // Leaving the tenant out leaves its teardown out of the run too.
    app.command("tenants:drop --force --skip-tenant d19-acme")
        .await
        .assert_successful();

    Ok(())
}

#[laravel::test(app = impatient)]
async fn prune_finishes_a_failed_teardown_without_a_due_tenant(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("d7-acme").await?;
    let globex = tenant("d7-globex").await?;
    let (finish, hold) = tokio::sync::oneshot::channel();
    let busy = holding(&acme, hold).await;
    let _ = acme.deprovision().await.expect_err("the drain gives up");
    let _ = finish.send(());
    busy.await.expect("the work finished")?;
    let id = acme
        .deprovisioning()
        .await?
        .expect("claimed")
        .id()
        .to_owned();

    // A dry run lists it and changes nothing.
    app.command("tenants:prune --dry-run")
        .await
        .assert_successful()
        .assert_output_contains(&format!(
            "d7-acme: its teardown `{id}` would be taken up again: failed, at its drain stage, \
             and its row then kept."
        ));
    assert_eq!(
        acme.deprovisioning().await?.expect("claimed").status(),
        Status::Failed
    );

    // An unknown teardown isn't one to take up.
    app.command("tenants:prune --operation 01ARZ3NDEKTSV4RRFFQ69G5FAV")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("there's no tenant teardown");

    app.command("tenants:prune")
        .await
        .assert_successful()
        .assert_error_output_contains("d7-acme: torn down, and its row kept.");
    assert_eq!(
        acme.deprovisioning().await?.expect("claimed").status(),
        Status::Completed
    );
    assert!(find("d7-acme").await?.is_some());
    assert_eq!(announced(&app, "d7-acme").await, std::slice::from_ref(&id));
    assert!(
        globex.run(names()).await.is_ok(),
        "another tenant is untouched"
    );

    // Taken up again by its ID, it's complete already.
    app.command(&format!("tenants:prune --operation {id}"))
        .await
        .assert_successful()
        .assert_error_output_contains("is complete already");
    assert_eq!(announced(&app, "d7-acme").await, [id]);
    assert!(data_is_gone("d7-acme").await?);

    Ok(())
}

#[laravel::test(app = impatient)]
async fn a_dry_run_lists_a_stopped_closing_teardown_once(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let mut acme = tenant("d17-acme").await?;
    acme.close_in(1.day()).await?;
    app.travel(2.days());
    let (finish, hold) = tokio::sync::oneshot::channel();
    let busy = holding(&acme, hold).await;
    app.command("tenants:prune").await.assert_exit_code(1);
    let _ = finish.send(());
    busy.await.expect("the work finished")?;
    let id = acme
        .deprovisioning()
        .await?
        .expect("claimed")
        .id()
        .to_owned();

    // Still due, and stopped partway: listed once, as the teardown it has.
    let listed = app.command("tenants:prune --dry-run").await;
    listed.assert_successful();
    let output = listed.output();
    assert_eq!(output.matches("d17-acme").count(), 1, "{output}");
    assert!(
        output.contains(&format!(
            "d17-acme: its teardown `{id}` would be taken up again: failed, at its drain stage, \
             and its row then deleted."
        )),
        "{output}"
    );

    app.command("tenants:prune")
        .await
        .assert_successful()
        .assert_error_output_contains("d17-acme: deleted.");
    assert!(find("d17-acme").await?.is_none());

    Ok(())
}

#[laravel::test(app = create)]
async fn a_pruned_tenant_announces_its_teardown_once(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let mut acme = tenant("d8-acme").await?;
    acme.close_in(1.day()).await?;
    app.travel(2.days());

    app.command("tenants:prune")
        .await
        .assert_successful()
        .assert_error_output_contains("d8-acme: deleted.");
    assert!(find("d8-acme").await?.is_none());
    let ids = announced(&app, "d8-acme").await;
    assert_eq!(ids.len(), 1, "{ids:?}");

    // The record outlives the row, and a later run neither repeats it nor announces it again.
    app.command("tenants:prune")
        .await
        .assert_successful()
        .assert_error_output_contains("No tenant is due to close.");
    assert_eq!(announced(&app, "d8-acme").await, ids);

    // A new tenant given the key is a new tenant: open, and empty.
    let next = tenant("d8-acme").await?;
    assert!(next.run(names()).await?.is_empty());
    assert!(next.deprovisioning().await?.is_none());

    Ok(())
}

/// The findings of `tenants:check --json`, as `(code, tenant)`, and whether it passed.
async fn check(app: &Application) -> (bool, Vec<(String, String)>) {
    let output = app.command("tenants:check --json").await;
    let json: serde_json::Value =
        serde_json::from_str(output.output()).expect("tenants:check prints JSON");
    let found = json["findings"]
        .as_array()
        .expect("a list of findings")
        .iter()
        .map(|finding| {
            (
                finding["code"].as_str().unwrap_or_default().to_owned(),
                finding["tenant"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();

    (json["ok"].as_bool().expect("ok"), found)
}

/// As [`create`], with jobs and workflow runs kept in the database for a worker.
fn queued() -> Application {
    common::create_from(
        common::configure()
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
            ])
            .with_events(|events, _| {
                events.listen(deprovisioned);
            }),
    )
}

/// Writes a project as the tenant that dispatched it.
#[derive(Queueable)]
struct Note;

#[job]
impl Note {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let tenant = tenancy::key().unwrap_or_else(|| "central".to_owned());
        create!(Project {
            name: format!("noted as {tenant}")
        })
        .await
        .map(drop)
    }
}

/// Records which tenant its step ran as.
#[derive(Queueable)]
struct NoteStep;

#[laravel::workflow::workflow(name = "tests.deprovisioning.note-step")]
impl NoteStep {
    async fn handle(self, run: &laravel::workflow::Run) -> laravel::Result<()> {
        run.step(
            "note",
            tenancy::queue::as_tenant(async {
                let tenant = tenancy::key().unwrap_or_else(|| "central".to_owned());
                create!(Project {
                    name: format!("step ran as {tenant}")
                })
                .await
                .map(drop)
            }),
        )
        .await
    }
}

/// Starts a [`NoteStep`] run, without `TenantAware`: the run's owner is only carried.
#[derive(Queueable)]
struct StartNote;

#[job]
impl StartNote {
    async fn handle(self) -> laravel::Result<()> {
        tenancy::workflow::start(NoteStep).await.map(drop)
    }
}

/// What [`DeprovisionCentrally`] was told.
static TOLD: Mutex<Option<String>> = Mutex::new(None);

/// Without `TenantAware`, so it carries the tenant that dispatched it, and tears that tenant down
/// from `tenancy::central`.
#[derive(Queueable, serde::Serialize, serde::Deserialize)]
struct DeprovisionCentrally {
    slug: String,
}

#[job]
impl DeprovisionCentrally {
    async fn handle(self) -> laravel::Result<()> {
        let slug = self.slug;
        let told = tenancy::central(async move {
            let tenant = find(&slug).await?.expect("the tenant");
            tenant.deprovision().await.map(drop)
        })
        .await;
        *TOLD.lock().unwrap_or_else(PoisonError::into_inner) = Some(
            told.err()
                .map_or_else(|| "torn down".to_owned(), |error| error.to_string()),
        );

        Ok(())
    }
}

async fn central_names() -> laravel::Result<Vec<String>> {
    tenancy::central(names()).await
}

#[laravel::test(app = queued)]
async fn work_queued_before_a_teardown_never_runs_as_the_tenant(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("d9-acme").await?;
    let globex = tenant("d9-globex").await?;
    // A job, a workflow run, and a job that starts one, all queued by `acme` before it's torn
    // down. `globex` queues a job too.
    acme.run(async {
        Note.dispatch().await?;
        tenancy::workflow::start(NoteStep).await?;
        StartNote.dispatch().await.map(drop)
    })
    .await?;
    globex
        .run(async { Note.dispatch().await.map(drop) })
        .await?;

    acme.deprovision().await?;
    app.command("queue:work --stop-when-empty").await;

    // Nothing ran as `acme`, and nothing strayed to central. `globex`'s job ran as `globex`.
    assert!(central_names().await?.is_empty());
    assert_eq!(globex.run(names()).await?, ["noted as d9-globex"]);
    // The job that would start a run for `acme` started none.
    let runs = tenancy::central(laravel::db::table("workflow_runs").count()).await?;
    assert_eq!(runs, 1, "only the run started before the teardown");
    assert!(data_is_gone("d9-acme").await?);

    Ok(())
}

/// A recipe with one step, which writes a project into the tenant.
struct Welcome;

impl tenancy::provisioning::Provision for Welcome {
    const NAME: &'static str = "welcome";

    async fn setup(setup: &tenancy::provisioning::Setup<'_>) -> laravel::Result<()> {
        setup
            .step("defaults", || async {
                create!(Project { name: "defaults" }).await.map(drop)
            })
            .await
    }
}

/// The test application with provisioning, and a worker's queue and workflow store.
fn provisioning() -> Application {
    common::create_from(
        common::configure_providing(common::provisioning_provider().provision_with::<Welcome>())
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
            ]),
    )
}

#[laravel::test(app = provisioning)]
async fn a_torn_down_tenant_cant_be_provisioned_or_adopted(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = db::transaction(async |_| {
        let acme = create!(Tenant {
            slug: "d10-acme",
            name: "Acme"
        })
        .await?;
        let _ = acme.provision().await?;

        Ok(acme)
    })
    .await?;
    app.command("queue:work --stop-when-empty").await;
    assert_eq!(acme.run(names()).await?, ["defaults"]);

    acme.deprovision().await?;

    let error = acme.provision().await.expect_err("closed for good");
    assert!(error.to_string().contains("closed for good"), "{error}");
    assert!(acme.provisioning().await?.is_none());
    app.command("provisioning:adopt --tenant d10-acme --force")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("closed for good");
    assert!(acme.provisioning().await?.is_none());
    app.command("queue:work --stop-when-empty").await;
    assert!(central_names().await?.is_empty());

    Ok(())
}

/// The databases, schemas, or SQLite files this process's tests made whose names end with `key`.
/// Each test's names hold its process's ID.
async fn places_named(key: &str) -> laravel::Result<Vec<String>> {
    let mine = format!("test_{}_", std::process::id());
    let pattern = format!("%{mine}%{key}");
    tenancy::central(async {
        let connection = db::manager().default_connection()?;
        let sql = match connection.driver() {
            db::Driver::Sqlite => {
                let directory = sqlite_directory(&connection).await?;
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

/// The directory of the central SQLite database, where tenants' files are made.
async fn sqlite_directory(connection: &db::Connection) -> laravel::Result<std::path::PathBuf> {
    let rows = connection.query("PRAGMA database_list").select().await?;
    let file: String = rows
        .first()
        .expect("the central database")
        .try_get("file")?;

    Ok(std::path::Path::new(&file)
        .parent()
        .expect("a directory")
        .to_owned())
}

/// Makes an empty database, schema or SQLite file named `name` by hand, as restoring a backup
/// would.
async fn make_by_hand(name: &str) -> laravel::Result<()> {
    tenancy::central(async {
        let connection = db::manager().default_connection()?;
        let schema = std::env::var("TENANCY_TEST_ISOLATION").as_deref() == Ok("schema");
        let sql = match connection.driver() {
            db::Driver::Sqlite => {
                std::fs::write(sqlite_directory(&connection).await?.join(name), b"")?;
                return Ok(());
            }
            db::Driver::Postgres if schema => format!("CREATE SCHEMA \"{name}\""),
            db::Driver::Postgres => format!("CREATE DATABASE \"{name}\""),
            _ => format!("CREATE DATABASE `{name}`"),
        };
        connection
            .query(db::AssertSqlSafe(sql))
            .statement()
            .await
            .map(drop)
    })
    .await
}

#[laravel::test(app = create)]
async fn check_reports_a_database_that_comes_back_after_its_teardown(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("d11-acme").await?;
    // On SQLite, the file and its write-ahead log files.
    let places = places_named("d11-acme").await?;
    let database = places
        .iter()
        .find(|name| !name.ends_with("-wal") && !name.ends_with("-shm"))
        .expect("its database")
        .clone();

    acme.deprovision().await?;
    assert!(places_named("d11-acme").await?.is_empty(), "it was dropped");
    let (ok, found) = check(&app).await;
    assert!(ok, "a finished teardown passes: {found:?}");

    // Restored by hand, it's reported, and left where it is.
    make_by_hand(&database).await?;
    let (ok, found) = check(&app).await;
    assert!(!ok);
    assert!(
        found.contains(&("deprovision-leftover".to_owned(), "d11-acme".to_owned())),
        "{found:?}"
    );
    assert_eq!(places_named("d11-acme").await?, [database]);

    Ok(())
}

#[laravel::test(app = create)]
async fn check_reports_a_database_that_comes_back_after_a_tenant_is_pruned(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let mut acme = tenant("d18-acme").await?;
    let places = places_named("d18-acme").await?;
    let database = places
        .iter()
        .find(|name| !name.ends_with("-wal") && !name.ends_with("-shm"))
        .expect("its database")
        .clone();
    acme.close_in(1.day()).await?;
    app.travel(2.days());
    app.command("tenants:prune")
        .await
        .assert_successful()
        .assert_error_output_contains("d18-acme: deleted.");
    assert!(find("d18-acme").await?.is_none());

    // Its row is gone, and the database it had is restored by hand: reported as what's left of
    // its teardown.
    make_by_hand(&database).await?;
    let (ok, found) = check(&app).await;
    assert!(!ok);
    assert!(
        found.contains(&("deprovision-leftover".to_owned(), "d18-acme".to_owned())),
        "{found:?}"
    );

    Ok(())
}

#[laravel::test(app = create)]
async fn check_says_it_cant_see_a_pruned_tenants_server_no_tenant_uses(
    app: Application,
) -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|isolation| isolation != "database") {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    // The tenant named `remote` has a server of its own, which no other tenant uses.
    let mut remote = tenant("remote").await?;
    remote.close_in(1.day()).await?;
    app.travel(2.days());
    app.command("tenants:prune")
        .await
        .assert_successful()
        .assert_error_output_contains("remote: deleted.");

    let (_, found) = check(&app).await;
    assert!(
        found.contains(&("deprovision-unverified".to_owned(), "remote".to_owned())),
        "{found:?}"
    );

    Ok(())
}

async fn account(name: &str) -> laravel::Result<common::Account> {
    create!(common::Account {
        name: name,
        email: format!("{}@example.com", name.to_lowercase()),
        plan: "free",
    })
    .await
}

async fn member_names(tenant: &Tenant) -> laravel::Result<Vec<String>> {
    let members = tenant
        .run(async { common::Member::query().get().await })
        .await?;

    Ok(members.into_iter().map(|member| member.name).collect())
}

async fn attachments() -> laravel::Result<u64> {
    tenancy::central(async { db::table("tenant_resources").count().await }).await
}

#[laravel::test(app = impatient)]
async fn a_torn_down_tenant_holds_up_no_other_tenants_copies(
    app: Application,
) -> laravel::Result<()> {
    use tenancy::Synced as _;

    app.command("migrate --force").await.assert_successful();
    let acme = tenant("d12-acme").await?;
    let globex = tenant("d12-globex").await?;
    let mut ada = account("Ada").await?;
    ada.attach(&acme).await?;
    ada.attach(&globex).await?;

    // Acme's teardown is claimed, and stops before anything is dropped.
    let (finish, hold) = tokio::sync::oneshot::channel();
    let busy = holding(&acme, hold).await;
    let _ = acme.deprovision().await.expect_err("the drain gives up");
    let _ = finish.send(());
    busy.await.expect("the work finished")?;

    // A change to the record still reaches globex, and nothing new is attached to acme.
    laravel::model::update!(ada {
        name: "Ada Lovelace"
    })
    .await?;
    assert_eq!(member_names(&globex).await?, ["Ada Lovelace"]);
    // A resync brings globex's copy up to date, and skips acme rather than failing on it.
    tenancy::sync::resync(&ada).await?;
    assert_eq!(member_names(&globex).await?, ["Ada Lovelace"]);
    let grace = account("Grace").await?;
    let error = grace.attach(&acme).await.expect_err("closed for good");
    assert!(error.to_string().contains("closed for good"), "{error}");
    assert_eq!(attachments().await?, 2);

    // Once the teardown finishes, acme's attachment goes with it, and globex's stays.
    assert!(
        acme.deprovisioning()
            .await?
            .expect("claimed")
            .retry()
            .await?
    );
    assert_eq!(attachments().await?, 1);
    laravel::model::update!(ada { name: "Ada King" }).await?;
    assert_eq!(member_names(&globex).await?, ["Ada King"]);
    assert!(central_names().await?.is_empty());

    Ok(())
}

/// The central database and tenant database prefix the crash tests share with the worker process
/// they start, which isn't a testing application, so both see the same tenants.
const SHARED: &str = "TENANCY_TEST_TEARDOWN_SHARED";
/// Which update of its teardown record the worker process stops before, counting from 1.
const CRASH: &str = "TENANCY_TEST_TEARDOWN_CRASH";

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
                    "{}/tenancy_central_{process}_d{test}",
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
            prefix: format!("tenant_test_{process}_d{test}_"),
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

    fn app(&self) -> Application {
        common::configure_providing(common::provider())
            .with_envs([("APP_ENV", "local"), ("QUEUE_CONNECTION", "sync")])
            .with_env("DATABASE_URL", self.url.as_str())
            .with_env("TENANCY_DATABASE_PREFIX", self.prefix.as_str())
            .with_env("TENANCY_ISOLATION", self.isolation.as_str())
            .with_events(|events, _| {
                events.listen(deprovisioned);
            })
            .create()
    }

    /// Runs [`a_teardown_worker_process`], which tears down `slug` and is killed before the
    /// update of its record that `point` names. Returns the process's exit code.
    async fn crash(&self, slug: &str, point: &str) -> Option<i32> {
        let mut command =
            std::process::Command::new(std::env::current_exe().expect("the test binary"));
        command
            .args([
                "a_worker_killed_right_after_claiming_leaves_a_teardown_to_resume",
                "--exact",
                "--nocapture",
            ])
            .env(SHARED, self.encode())
            .env(CRASH, format!("{slug}:{point}"))
            .stdout(std::process::Stdio::null());

        tokio::task::spawn_blocking(move || command.status().expect("the worker process ran"))
            .await
            .expect("the worker process was waited for")
            .code()
    }
}

async fn a_teardown_worker_process() -> laravel::Result<()> {
    let shared = std::env::var(SHARED)?;
    let crash = std::env::var(CRASH).expect("a crash point");
    let (slug, point) = crash.split_once(':').expect("slug:point");
    let point = point.to_owned();
    let app = Shared::decode(&shared).app();

    app.scope(async || {
        let updates = std::sync::atomic::AtomicU32::new(0);
        let advances = std::sync::atomic::AtomicU32::new(0);
        db::manager().before_executing(move |query| {
            let sql = query.sql.to_lowercase();
            if sql.starts_with("update") && sql.contains("tenant_deprovisions") {
                // Which update it is, from the columns it sets: the values aren't shown.
                let set = sql.split(" where ").next().unwrap_or_default();
                let (status, stage) = (set.contains("status"), set.contains("stage"));
                let first = updates.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
                let advance = stage && !status;
                let advanced = if advance {
                    advances.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
                } else {
                    0
                };
                let at = match point.as_str() {
                    // The first update takes the claimed teardown up.
                    "take" => first,
                    // Completing it sets both.
                    "complete" => status && stage,
                    // The nth time it's moved on to another stage.
                    advance_at => advance_at
                        .strip_prefix("advance-")
                        .and_then(|n| n.parse::<u32>().ok())
                        .is_some_and(|n| n == advanced),
                };
                if at {
                    // As a worker killed here would: no unwinding, no cleanup.
                    std::process::exit(3);
                }
            }
            Ok(())
        });
        let acme = find(slug).await?.expect("the tenant");
        let _ = acme.deprovision().await;

        Ok(())
    })
    .await
}

/// The stage and progress recorded for the teardown `id`.
async fn recorded(id: &str) -> laravel::Result<(String, i64)> {
    let rows = tenancy::central(async {
        db::table("tenant_deprovisions")
            .filter(laravel::db::col("id").eq(id))
            .into_query()
            .select()
            .await
    })
    .await?;
    let row = rows.first().expect("the teardown's record");

    Ok((row.try_get("stage")?, row.try_get("progress")?))
}

/// Tears down a tenant in a worker process killed before the update of its teardown record that
/// `crash` names, then lets its lease run out and resumes it from this one with `tenants:prune`.
/// `stage` and `progress` are what the killed worker left recorded.
async fn crash_and_resume(
    slug: &str,
    crash: &str,
    stage: &str,
    progress: i64,
) -> laravel::Result<()> {
    // Each killed worker that had seen the database was the tenant's had dropped it too. Killed
    // between the two, SQLite's side files are left: only the drop's count is checked then.
    let dropped = progress != 0;
    let whole = progress != 1;
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant(slug).await?;
        let other = format!("{slug}-globex");
        let globex = tenant(&other).await?;
        acme.run(async {
            create!(Project {
                name: "Acme's secret"
            })
            .await
        })
        .await?;
        globex
            .run(async {
                create!(Project {
                    name: "Globex's plan"
                })
                .await
            })
            .await?;

        assert_eq!(
            shared.crash(slug, crash).await,
            Some(3),
            "the worker was killed at the update named"
        );

        // Claimed, closed, and not finished.
        let teardown = acme.deprovisioning().await?.expect("claimed");
        let id = teardown.id().to_owned();
        assert_ne!(teardown.status(), Status::Completed);
        assert_eq!(recorded(&id).await?, (stage.to_owned(), progress));
        assert!(acme.try_run(names()).await.is_err(), "closed");
        let left = places_named(slug).await?;
        let gone = left.iter().all(|name| name.contains("globex"));
        if whole {
            assert_eq!(gone, dropped, "{left:?}");
        }
        // A worker that had taken it up holds it until its lease runs out.
        if teardown.status() == Status::Running {
            app.command(&format!("tenants:prune --operation {id}"))
                .await
                .assert_successful()
                .assert_error_output_contains("is held by another worker now");
            assert_ne!(
                acme.deprovisioning().await?.expect("claimed").status(),
                Status::Completed
            );
        }
        // Its lease runs out, as a dead worker's does.
        tenancy::central(async {
            db::table("tenant_deprovisions")
                .filter(laravel::db::col("id").eq(id.as_str()))
                .update(laravel::db::values! { lease_until: 0_i64 })
                .await
        })
        .await?;

        // What the resumed teardown drops, on PostgreSQL and MySQL. SQLite's files aren't
        // dropped by a statement.
        let drops = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counted = std::sync::Arc::clone(&drops);
        db::manager().before_executing(move |query| {
            let sql = query.sql.to_lowercase();
            if sql.starts_with("drop database") || sql.starts_with("drop schema") {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            Ok(())
        });
        app.command("tenants:prune")
            .await
            .assert_successful()
            .assert_error_output_contains(&format!("{slug}: torn down, and its row kept."));
        if dropped {
            assert_eq!(
                drops.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "what the killed worker dropped isn't dropped again"
            );
        }
        let teardown = acme.deprovisioning().await?.expect("claimed");
        assert_eq!(teardown.id(), id, "the same teardown");
        assert_eq!(teardown.status(), Status::Completed);
        assert_eq!(announced(&app, slug).await, std::slice::from_ref(&id));
        let events = tenancy::central(async {
            db::table("tenant_lifecycle_events")
                .filter(laravel::db::col("operation_id").eq(id.as_str()))
                .count()
                .await
        })
        .await?;
        assert_eq!(events, 1, "one completion");
        assert!(
            places_named(slug)
                .await?
                .iter()
                .all(|name| name.contains("globex"))
        );
        assert_eq!(globex.run(names()).await?, ["Globex's plan"]);
        assert!(central_names().await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_worker_killed_right_after_claiming_leaves_a_teardown_to_resume() -> laravel::Result<()> {
    // The child runs only the worker half against the parent's disposable installation.
    if std::env::var_os(SHARED).is_some() {
        return a_teardown_worker_process().await;
    }
    // Killed before it takes the claimed teardown up.
    crash_and_resume("d20-acme", "take", "drain", 0).await
}

#[laravel::test]
async fn a_worker_killed_after_the_drop_resumes_without_dropping_again() -> laravel::Result<()> {
    // Taken up and drained (the first move), the database seen to be the tenant's (the second),
    // then dropped, and that recorded (the third): killed before the fourth moves it on.
    crash_and_resume("d21-acme", "advance-4", "drop", 5).await
}

#[laravel::test]
async fn a_worker_killed_right_as_it_drops_resumes_without_dropping_again() -> laravel::Result<()> {
    // Dropped, and killed before the third move records that it's gone.
    crash_and_resume("d24-acme", "advance-3", "drop", 1).await
}

#[laravel::test]
async fn a_worker_killed_while_finishing_resumes_with_one_completion() -> laravel::Result<()> {
    // Killed before it completes it, in the transaction that keeps the tenant and records the
    // event: the transaction never commits.
    crash_and_resume("d22-acme", "complete", "finalize", 7).await
}

/// Runs on SQLite, where a database is a file that can be copied aside and put back.
#[laravel::test]
async fn a_restored_backup_is_never_dropped_by_the_teardown_that_dropped_the_original()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        return Ok(());
    }
    let slug = "d25-acme";
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant(slug).await?;
        acme.run(async {
            create!(Project {
                name: "Acme's secret"
            })
            .await
        })
        .await?;
        let directory = tenancy::central(async {
            sqlite_directory(&db::manager().default_connection()?).await
        })
        .await?;
        let backup = tempfile::tempdir()?;
        let files = places_named(slug).await?;
        for name in &files {
            std::fs::copy(directory.join(name), backup.path().join(name))?;
        }

        // Dropped, and recorded gone, then the worker is killed: the backup is put back.
        assert_eq!(shared.crash(slug, "advance-4").await, Some(3));
        assert!(places_named(slug).await?.is_empty(), "dropped");
        for name in &files {
            std::fs::copy(backup.path().join(name), directory.join(name))?;
        }
        let id = acme
            .deprovisioning()
            .await?
            .expect("claimed")
            .id()
            .to_owned();
        tenancy::central(async {
            db::table("tenant_deprovisions")
                .filter(laravel::db::col("id").eq(id.as_str()))
                .update(laravel::db::values! { lease_until: 0_i64 })
                .await
        })
        .await?;

        app.command("tenants:prune")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("came back");
        assert_eq!(
            acme.deprovisioning().await?.expect("claimed").status(),
            Status::Failed
        );
        assert!(
            !places_named(slug).await?.is_empty(),
            "the restored copy is left"
        );

        Ok(())
    })
    .await
}

/// Runs on SQLite, where a database is a file that can be copied aside and put back.
#[laravel::test]
async fn a_backup_restored_while_a_resumed_teardown_cleans_up_is_never_dropped()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        return Ok(());
    }
    let slug = "d26-acme";
    let shared = Shared::new();
    let app = shared.app();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant(slug).await?;
        acme.run(async {
            create!(Project {
                name: "Acme's secret"
            })
            .await
        })
        .await?;
        let directory = tenancy::central(async {
            sqlite_directory(&db::manager().default_connection()?).await
        })
        .await?;
        let backup = tempfile::tempdir()?;
        let files = places_named(slug).await?;
        for name in &files {
            std::fs::copy(directory.join(name), backup.path().join(name))?;
        }
        let expire = async |id: &str| {
            tenancy::central(async {
                db::table("tenant_deprovisions")
                    .filter(laravel::db::col("id").eq(id))
                    .update(laravel::db::values! { lease_until: 0_i64 })
                    .await
            })
            .await
        };

        // Dropped, and killed before it recorded that.
        assert_eq!(shared.crash(slug, "advance-3").await, Some(3));
        let id = acme
            .deprovisioning()
            .await?
            .expect("claimed")
            .id()
            .to_owned();
        assert_eq!(recorded(&id).await?, ("drop".to_owned(), 1));
        expire(&id).await?;
        // Resumed, it finds the database gone and cleans up what's beside it, and its worker is
        // killed before it finishes. The backup is put back meanwhile.
        assert_eq!(shared.crash(slug, "advance-2").await, Some(3));
        assert_eq!(recorded(&id).await?, ("drop".to_owned(), 5));
        for name in &files {
            std::fs::copy(backup.path().join(name), directory.join(name))?;
        }
        expire(&id).await?;

        app.command("tenants:prune")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("came back");
        assert!(
            !places_named(slug).await?.is_empty(),
            "the restored copy is left"
        );

        Ok(())
    })
    .await
}

/// The test application on SQLite, with its central database in a directory whose name has a
/// space, which its URL spells `%20`.
fn in_a_spaced_directory() -> Application {
    let directory = tempfile::tempdir().expect("a temporary directory").keep();
    std::fs::create_dir(directory.join("customer data")).expect("the directory");
    let url = format!(
        "sqlite://{}/customer%20data/central.sqlite?mode=rwc",
        directory.display()
    );

    common::configure()
        .with_env("DATABASE_URL", url)
        .with_events(|events, _| {
            events.listen(deprovisioned);
        })
        .create()
}

/// Runs on SQLite, where a database is a file named by the URL's path.
#[laravel::test(app = in_a_spaced_directory)]
async fn a_teardown_removes_the_file_the_database_is_in_however_its_url_spells_the_path(
    app: Application,
) -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("d27-acme").await?;
    acme.run(async {
        create!(Project {
            name: "Acme's secret"
        })
        .await
    })
    .await?;
    let directory =
        tenancy::central(async { sqlite_directory(&db::manager().default_connection()?).await })
            .await?;
    assert!(directory.ends_with("customer data"), "{directory:?}");
    let files = places_named("d27-acme").await?;
    assert!(!files.is_empty());
    // A directory named as the URL spells it, holding files of the same names.
    let literal = directory.with_file_name("customer%20data");
    std::fs::create_dir(&literal)?;
    for name in &files {
        std::fs::copy(directory.join(name), literal.join(name))?;
    }

    acme.deprovision().await?;

    assert!(
        places_named("d27-acme").await?.is_empty(),
        "the database is gone"
    );
    for name in &files {
        assert!(literal.join(name).exists(), "{name} is another directory's");
    }

    Ok(())
}

/// One text value from `sql`, run on the current connection.
async fn text(sql: String) -> laravel::Result<String> {
    let rows = db::manager()
        .default_connection()?
        .query(db::AssertSqlSafe(sql))
        .select()
        .await?;

    rows.first().expect("a row").try_get(0)
}

/// Runs on PostgreSQL and MySQL, with an account for each tenant.
#[laravel::test]
async fn a_teardown_drops_the_tenants_own_account_too() -> laravel::Result<()> {
    let server = std::env::var("TENANCY_TEST_SERVER").unwrap_or_default();
    let schema = std::env::var("TENANCY_TEST_ISOLATION").as_deref() == Ok("schema");
    let setting = match (server.split(':').next().unwrap_or_default(), schema) {
        ("postgres", true) => "TENANCY_SCHEMA_ROLES",
        ("postgres" | "mysql", false) => "TENANCY_DATABASE_USERS",
        _ => return Ok(()),
    };
    let mysql = server.starts_with("mysql");
    let app = common::configure_with([(setting, "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("d13-acme").await?;
        let globex = tenant("d13-globex").await?;
        let account = |tenant: &Tenant| {
            let tenant = tenant.clone();
            async move {
                let user = tenant.run(text("SELECT CURRENT_USER".to_owned())).await?;
                // MySQL names the account with its host, `name@%`.
                Ok::<_, laravel::Error>(user.split('@').next().unwrap_or_default().to_owned())
            }
        };
        let (ours, theirs) = (account(&acme).await?, account(&globex).await?);
        assert_ne!(ours, theirs);
        let count = |name: String| async move {
            let sql = if mysql {
                format!("SELECT CAST(count(*) AS CHAR) FROM mysql.user WHERE user = '{name}'")
            } else {
                format!("SELECT count(*)::text FROM pg_roles WHERE rolname = '{name}'")
            };
            tenancy::central(text(sql)).await
        };
        assert_eq!(count(ours.clone()).await?, "1");

        acme.deprovision().await?;

        assert_eq!(count(ours).await?, "0", "its account went with it");
        assert_eq!(count(theirs).await?, "1");
        assert!(globex.run(names()).await?.is_empty());
        assert!(acme.try_run(names()).await.is_err());

        Ok(())
    })
    .await
}

/// Runs on MySQL, with a user for each tenant.
#[laravel::test]
async fn a_teardown_leaves_a_mysql_user_granted_more_than_its_database() -> laravel::Result<()> {
    let server = std::env::var("TENANCY_TEST_SERVER").unwrap_or_default();
    if !server.starts_with("mysql") {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_DATABASE_USERS", "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("d31-acme").await?;
        let user = acme.run(text("SELECT CURRENT_USER".to_owned())).await?;
        let user = user.split('@').next().unwrap_or_default().to_owned();
        let users = || {
            let sql =
                format!("SELECT CAST(count(*) AS CHAR) FROM mysql.user WHERE user = '{user}'");
            tenancy::central(text(sql))
        };
        let statement = |sql: String| {
            tenancy::central(async move {
                db::manager()
                    .default_connection()?
                    .query(db::AssertSqlSafe(sql))
                    .statement()
                    .await
            })
        };
        // Someone also gave the user another database.
        let extra = format!("tenancy_d31_{}", std::process::id());
        statement(format!("CREATE DATABASE `{extra}`")).await?;
        statement(format!("GRANT SELECT ON `{extra}`.* TO '{user}'@'%'")).await?;

        let error = acme.deprovision().await.expect_err("the user has more");
        assert!(
            format!("{error:#}").contains("granted more than its database"),
            "{error:#}"
        );
        assert_eq!(users().await?, "1", "the user is left");
        assert!(acme.try_run(names()).await.is_err(), "closed");
        let left = places_named("d31-acme").await?;
        assert!(!left.is_empty(), "its database is left too");

        // Once the grant is dealt with, the teardown finishes.
        statement(format!("DROP DATABASE `{extra}`")).await?;
        statement(format!(
            "REVOKE ALL PRIVILEGES ON `{extra}`.* FROM '{user}'@'%'"
        ))
        .await?;
        let teardown = acme.deprovisioning().await?.expect("claimed");
        assert!(teardown.retry().await?);
        assert_eq!(users().await?, "0");

        Ok(())
    })
    .await
}

/// Runs on MySQL, with a user for each tenant.
#[laravel::test]
async fn a_teardown_leaves_a_mysql_user_granted_a_pattern_wider_than_its_database()
-> laravel::Result<()> {
    let server = std::env::var("TENANCY_TEST_SERVER").unwrap_or_default();
    if !server.starts_with("mysql") {
        return Ok(());
    }
    let app = common::configure_with([("TENANCY_DATABASE_USERS", "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("d32-acme").await?;
        let user = acme.run(text("SELECT CURRENT_USER".to_owned())).await?;
        let user = user.split('@').next().unwrap_or_default().to_owned();
        let database = acme.run(text("SELECT DATABASE()".to_owned())).await?;
        assert!(database.contains('_'), "{database}");
        // The spelling the package doesn't grant with: where `_` is a wildcard, the name as it
        // is, which also covers databases named with any character in place of each `_`.
        let literal = tenancy::central(text(
            "SELECT CAST(@@GLOBAL.partial_revokes AS CHAR)".to_owned(),
        ))
        .await?
            == "1";
        let other = if literal {
            database.replace('_', "\\_")
        } else {
            database.clone()
        };
        let statement = |sql: String| {
            tenancy::central(async move {
                db::manager()
                    .default_connection()?
                    .query(db::AssertSqlSafe(sql))
                    .statement()
                    .await
            })
        };
        statement(format!("GRANT SELECT ON `{other}`.* TO '{user}'@'%'")).await?;

        let error = acme
            .deprovision()
            .await
            .expect_err("the grant reaches further");
        assert!(
            format!("{error:#}").contains("granted more than its database"),
            "{error:#}"
        );
        let users = tenancy::central(text(format!(
            "SELECT CAST(count(*) AS CHAR) FROM mysql.user WHERE user = '{user}'"
        )))
        .await?;
        assert_eq!(users, "1", "the user is left");

        statement(format!("REVOKE SELECT ON `{other}`.* FROM '{user}'@'%'")).await?;
        let teardown = acme.deprovisioning().await?.expect("claimed");
        assert!(teardown.retry().await?);

        Ok(())
    })
    .await
}

/// Runs on PostgreSQL, with a role for each tenant.
#[laravel::test]
async fn a_tenant_deleted_while_its_teardown_waits_for_its_roles_lock_has_nothing_dropped()
-> laravel::Result<()> {
    let server = std::env::var("TENANCY_TEST_SERVER").unwrap_or_default();
    if !server.starts_with("postgres") {
        return Ok(());
    }
    let schema = std::env::var("TENANCY_TEST_ISOLATION").as_deref() == Ok("schema");
    let setting = if schema {
        "TENANCY_SCHEMA_ROLES"
    } else {
        "TENANCY_DATABASE_USERS"
    };
    let app = common::configure_with([(setting, "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("d33-acme").await?;
        let role = acme.run(text("SELECT CURRENT_USER".to_owned())).await?;
        // Another process holds the role's lock, as one creating or dropping the role does.
        let (release, holder) = hold_roles_lock(&role, schema, &server).await;
        let tearing = acme.clone();
        let teardown = laravel::task::spawn(async move { tearing.deprovision().await.map(drop) });
        // The teardown drains and checks the tenant, then waits for the lock; meanwhile the
        // tenant is deleted.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        Tenant::query()
            .filter(Tenant::slug.eq("d33-acme"))
            .delete()
            .await?;
        let _ = release.send(());
        holder.await.expect("no panic")?;
        let error = teardown
            .await
            .expect("no panic")
            .expect_err("deleted meanwhile");
        assert!(format!("{error:#}").contains("was deleted"), "{error:#}");

        let left = places_named("d33-acme").await?;
        assert!(!left.is_empty(), "its database or schema is left");

        Ok(())
    })
    .await
}

/// Holds the lock a teardown takes on the PostgreSQL role `role`, on the database it takes it
/// on, until the returned sender is used or dropped.
async fn hold_roles_lock(
    role: &str,
    schema: bool,
    server: &str,
) -> (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<laravel::Result<()>>,
) {
    let (locked, is_locked) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    // The lock is taken on the server's `postgres` database for a database's role, and on the
    // central database for a schema's.
    let on = (!schema).then(|| format!("{server}/postgres"));
    let sql = format!("SELECT pg_advisory_xact_lock(hashtext('tenancy: the role {role}'))::text");
    let holder = laravel::task::spawn(async move {
        tenancy::central(async move {
            let connection = match on {
                Some(url) => {
                    db::manager().connect(laravel::config::database::ConnectionConfig::new(url))?
                }
                None => db::manager().default_connection()?,
            };
            connection
                .transaction(async |tx| {
                    tx.query(db::AssertSqlSafe(sql)).select().await?;
                    let _ = locked.send(());
                    let _ = released.await;
                    Ok::<_, laravel::Error>(())
                })
                .await
        })
        .await
    });
    is_locked.await.expect("locked");

    (release, holder)
}

/// Runs on PostgreSQL, with a role for each tenant.
#[laravel::test]
async fn a_role_unmarked_while_its_teardown_waits_for_its_lock_is_left_with_its_data()
-> laravel::Result<()> {
    let server = std::env::var("TENANCY_TEST_SERVER").unwrap_or_default();
    if !server.starts_with("postgres") {
        return Ok(());
    }
    let schema = std::env::var("TENANCY_TEST_ISOLATION").as_deref() == Ok("schema");
    let setting = if schema {
        "TENANCY_SCHEMA_ROLES"
    } else {
        "TENANCY_DATABASE_USERS"
    };
    let app = common::configure_with([(setting, "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("d34-acme").await?;
        let role = acme.run(text("SELECT CURRENT_USER".to_owned())).await?;
        let (release, holder) = hold_roles_lock(&role, schema, &server).await;
        let tearing = acme.clone();
        let teardown = laravel::task::spawn(async move { tearing.deprovision().await.map(drop) });
        // Meanwhile the role stops being marked as the tenant's.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        tenancy::central(async {
            db::manager()
                .default_connection()?
                .query(db::AssertSqlSafe(format!(
                    "COMMENT ON ROLE \"{role}\" IS NULL"
                )))
                .statement()
                .await
        })
        .await?;
        let _ = release.send(());
        holder.await.expect("no panic")?;
        let error = teardown
            .await
            .expect("no panic")
            .expect_err("unmarked meanwhile");
        assert!(format!("{error:#}").contains("isn't marked"), "{error:#}");

        assert!(
            !places_named("d34-acme").await?.is_empty(),
            "its data is left"
        );
        let roles = tenancy::central(text(format!(
            "SELECT count(*)::text FROM pg_roles WHERE rolname = '{role}'"
        )))
        .await?;
        assert_eq!(roles, "1", "the role is left");

        Ok(())
    })
    .await
}

/// SQLite only: another process reads the central database through a read-only connection,
/// whose transactions keep the snapshot of their first read.
#[laravel::test]
async fn a_read_only_sqlite_transaction_never_lets_work_in_after_another_process_tears_down()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        return Ok(());
    }
    let directory = tempfile::tempdir()?.keep();
    let url = |mode: &str| {
        format!(
            "sqlite://{}/central.sqlite?mode={mode}",
            directory.display()
        )
    };
    let writer = common::create_from_url(url("rwc"));
    writer
        .scope(async || {
            writer.command("migrate --force").await.assert_successful();
            Ok::<_, laravel::Error>(())
        })
        .await?;
    // Read-only however it's said: plainly, percent-encoded, or for writes only.
    let readers = [
        ("d35-plain", common::create_from_url(url("ro"))),
        ("d35-encoded", common::create_from_url(url("%72o"))),
        (
            "d35-writes",
            common::create_from_urls(url("rwc"), url("ro")),
        ),
    ];
    for (slug, reader) in readers {
        writer.scope(async || tenant(slug).await.map(drop)).await?;
        reader
            .scope(async || {
                let acme = find(slug).await?.expect("the tenant");
                db::manager()
                    .default_connection()?
                    .transaction(async |_| {
                        // The transaction's snapshot starts with its first read.
                        Tenant::query().count().await?;
                        writer
                            .scope(async || {
                                let acme = find(slug).await?.expect("the tenant");
                                acme.deprovision().await.map(drop)
                            })
                            .await?;

                        let error = acme.try_run(names()).await.expect_err("torn down");
                        assert!(
                            error
                                .downcast_ref::<tenancy::http::TenantNotFound>()
                                .is_some(),
                            "{slug}: refused as closed, not by the database being gone: {error:#}"
                        );
                        Ok::<_, laravel::Error>(())
                    })
                    .await
            })
            .await?;
    }

    Ok(())
}

/// Runs on PostgreSQL, with a role for each tenant.
#[laravel::test]
async fn a_teardown_leaves_a_role_that_owns_what_it_didnt_make() -> laravel::Result<()> {
    let server = std::env::var("TENANCY_TEST_SERVER").unwrap_or_default();
    if !server.starts_with("postgres") {
        return Ok(());
    }
    let schema = std::env::var("TENANCY_TEST_ISOLATION").as_deref() == Ok("schema");
    let setting = if schema {
        "TENANCY_SCHEMA_ROLES"
    } else {
        "TENANCY_DATABASE_USERS"
    };
    let app = common::configure_with([(setting, "true")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("d16-acme").await?;
        let role = acme.run(text("SELECT CURRENT_USER".to_owned())).await?;
        let roles = || {
            let sql = format!("SELECT count(*)::text FROM pg_roles WHERE rolname = '{role}'");
            tenancy::central(text(sql))
        };
        // Something the role owns that the tenant's teardown didn't make.
        let extra = format!("tenancy_d16_{}", std::process::id());
        let statement = |sql: String| {
            tenancy::central(async move {
                db::manager()
                    .default_connection()?
                    .query(db::AssertSqlSafe(sql))
                    .statement()
                    .await
            })
        };
        statement(format!("CREATE DATABASE \"{extra}\" OWNER \"{role}\"")).await?;

        let error = acme.deprovision().await.expect_err("the role owns more");
        assert!(
            format!("{error:#}").contains("owns something its teardown didn't make"),
            "{error:#}"
        );
        assert_eq!(roles().await?, "1", "the role is left");
        let databases = tenancy::central(text(format!(
            "SELECT count(*)::text FROM pg_database WHERE datname = '{extra}'"
        )))
        .await?;
        assert_eq!(databases, "1", "what it owns is left");
        assert!(acme.try_run(names()).await.is_err(), "closed");

        // Once what it owns is dealt with, the teardown finishes.
        statement(format!("DROP DATABASE \"{extra}\"")).await?;
        let teardown = acme.deprovisioning().await?.expect("claimed");
        assert!(teardown.retry().await?);
        assert_eq!(roles().await?, "0");

        Ok(())
    })
    .await
}

#[laravel::test(app = create)]
async fn teardowns_of_several_tenants_claimed_at_once_all_finish(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let mut tenants = Vec::new();
    for n in 0..6 {
        tenants.push(tenant(&format!("d-many-{n}")).await?);
    }

    // On MySQL each claim's check for an existing record locks the gap where the new one goes, so
    // claims made at once can deadlock each other. Each is tried again, so all of them finish.
    let teardowns: Vec<_> = tenants
        .iter()
        .cloned()
        .map(|tenant| laravel::task::spawn(async move { tenant.deprovision().await }))
        .collect();
    for teardown in teardowns {
        let teardown = teardown.await.expect("the teardown ran")?;
        assert!(teardown.is_complete());
    }
    for tenant in &tenants {
        assert!(tenant.try_run(names()).await.is_err(), "it can't run");
    }

    Ok(())
}

#[laravel::test]
async fn a_hold_closes_warm_work_until_resumed_or_explicitly_finalized() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let app = common::create_from(common::configure_providing(
        common::provider().coordinate_migrations(directory.path()),
    ));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        acme.run(async { create!(Project { name: "Private" }).await })
            .await?;
        let hold = acme.hold("export").await?;
        let again = acme.hold("export").await?;
        app.command("tenants:check --require-migrated --json")
            .await
            .assert_output_contains("held");
        assert!(acme.try_run(names()).await.is_err());
        app.get("/whoami")
            .for_tenant(&acme)
            .await
            .assert_not_found();
        assert!(acme.create_database().await.is_err());
        assert!(acme.drop_database().await.is_err());
        assert!(acme.migrate().await.is_err());
        app.command("tenants:prune").await.assert_successful();
        assert_eq!(hold.export(names).await?, ["Private"]);
        assert!(globex.run(names()).await?.is_empty());
        hold.resume().await?;
        assert!(again.finalize().await.is_err());
        assert_eq!(acme.run(names()).await?, ["Private"]);
        let hold = acme.hold("retire").await?;
        let stale = acme.hold("retire").await?;
        assert!(hold.finalize().await?.is_complete());
        assert!(stale.resume().await.is_err());
        assert!(acme.try_run(names()).await.is_err());
        assert!(acme.create_database().await.is_err());
        assert!(names().await?.is_empty());
        Ok(())
    })
    .await
}

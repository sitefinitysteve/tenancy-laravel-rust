//! The events the package dispatches about tenants' databases and maintenance.

mod common;

use std::sync::Mutex;

use common::{Project, RecordTenant, Tenant, names, tenant};
use laravel::event::Event;
use laravel::foundation::ApplicationBuilder;
use laravel::model::{create, update};
use laravel::queue::Attempt;
use tenancy::events::{
    DatabaseCreated, DatabaseDropped, DatabaseMigrated, MaintenanceModeDisabled,
    MaintenanceModeEnabled, StaleTenantEvent,
};
use tenancy::testing::prelude::*;
use tenancy::{HasPending as _, MaintenanceMode as _};

/// What the listeners saw, as `what:key:id:tenant-the-listener-ran-as`. Tests in this file run at
/// once, so each uses keys of its own and reads only its own lines.
static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn saw(what: &str, key: &str, id: &str) {
    SEEN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(format!("{what}:{key}:{id}:{:?}", tenancy::key()));
}

/// The lines about the tenant `key`, in the order they were seen.
fn seen(key: &str) -> Vec<String> {
    SEEN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|line| line.split(':').nth(1) == Some(key))
        .cloned()
        .collect()
}

async fn created(event: Event<DatabaseCreated>) -> laravel::Result<()> {
    saw("created", event.tenant_key(), event.tenant_id());
    if event.tenant_key().starts_with("events-refused") {
        return Err(laravel::Error::msg("the listener refused"));
    }
    // A new database is migrated by now, so a listener can seed it.
    event
        .run(async { create!(Project { name: "Seeded" }).await })
        .await?;

    Ok(())
}

async fn migrated(event: Event<DatabaseMigrated>) {
    saw(
        &format!("migrated{}", event.migrations()),
        event.tenant_key(),
        event.tenant_id(),
    );
}

async fn dropped(event: Event<DatabaseDropped>) {
    saw("dropped", event.tenant_key(), event.tenant_id());
}

// Each runs as the tenant where it's dispatched, which a listener that repairs a tenant while
// it's down needs, and says whether the tenant was down as it ran.
async fn down(event: Event<MaintenanceModeEnabled>) -> laravel::Result<()> {
    let down = event.run(down_now()).await?;
    saw(
        if down { "down" } else { "up?" },
        event.tenant_key(),
        event.tenant_id(),
    );

    Ok(())
}

async fn up(event: Event<MaintenanceModeDisabled>) -> laravel::Result<()> {
    let down = event.run(down_now()).await?;
    saw(
        if down { "down?" } else { "up" },
        event.tenant_key(),
        event.tenant_id(),
    );

    Ok(())
}

/// Whether the tenant the work runs as is down, read from the central database's writer.
async fn down_now() -> laravel::Result<bool> {
    let key = tenancy::key().expect("runs as a tenant");
    let tenant = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::slug.eq(key))
            .use_write_connection()
            .first()
            .await
    })
    .await?
    .expect("the tenant");

    Ok(tenant.is_down_for_maintenance())
}

fn listening() -> ApplicationBuilder {
    common::configure().with_events(|events, _| {
        events
            .listen(created)
            .listen(migrated)
            .listen(dropped)
            .listen(down)
            .listen(up);
    })
}

fn create() -> Application {
    common::create_from(listening())
}

/// `builder` with `other`, a second connection to the central database.
fn with_another_connection(builder: ApplicationBuilder) -> ApplicationBuilder {
    builder.with_config(|config, _| {
        let central = config
            .database
            .connections
            .get("central")
            .expect("the central connection")
            .clone();
        config.database.add_connection("other", central);
    })
}

/// As [`create`], with a second connection to the central database.
fn beside_another() -> Application {
    common::create_from(with_another_connection(listening()))
}

/// What a listener does for a tenant made while a replica is behind: keeps a setting, and
/// dispatches a job that runs as the tenant.
async fn set_up_behind_a_replica(event: Event<DatabaseCreated>) -> laravel::Result<()> {
    if event.tenant_key() != "events-replica" {
        return Ok(());
    }
    // Reloaded by primary key from the writer, which a replica that's behind hasn't caught up
    // with.
    let id: i64 = event.tenant_id().parse()?;
    let tenant = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::id.eq(id))
            .use_write_connection()
            .first()
            .await
    })
    .await?
    .expect("the tenant");
    tenant.settings().put("plan", "basic").await?;
    event
        .run(async { RecordTenant.dispatch().await.map(drop) })
        .await
}

#[laravel::test]
async fn a_database_built_while_a_replica_is_behind_is_still_announced() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        // Shown with two SQLite files. The queries are the same on every server.
        return Ok(());
    }
    let (builder, replica) = common::Replica::of(common::configure().with_events(|events, _| {
        events
            .listen(created)
            .listen(migrated)
            .listen(dropped)
            .listen(set_up_behind_a_replica);
    }));
    let app = common::create_from(builder);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        replica.fall_behind().await?;
        // Saved after the replica fell behind, so only the writer has it.
        let acme = create!(Tenant {
            slug: "events-replica",
            name: "Replica"
        })
        .await?;
        acme.settings().put("currency", "EUR").await?;

        app.command("tenants:migrate --tenant events-replica --force")
            .await
            .assert_successful();
        let lines = seen("events-replica");
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("migrated"), "{lines:?}");
        assert!(lines[1].starts_with("created"), "{lines:?}");
        // The listeners seeded the tenant's database, kept a setting beside the one it had, and
        // ran a job as the tenant.
        let mut projects = acme.run(names()).await?;
        projects.sort();
        assert_eq!(projects, ["Seeded", "ran as events-replica"]);
        // Read from the writer, which the replica hasn't caught up with.
        let mut kept: Vec<String> = tenancy::central(async {
            laravel::db::table("tenant_settings")
                .select(["name"])
                .filter(laravel::db::col("tenant_id").eq(acme.id.to_string()))
                .use_write_connection()
                .get::<(String,)>()
                .await
        })
        .await?
        .into_iter()
        .map(|(name,)| name)
        .collect();
        kept.sort();
        assert_eq!(kept, ["currency", "plan"]);
        // Work bound to the tenant finds it.
        let current = acme.run(async { Tenant::current().await }).await?;
        assert_eq!(current.map(|tenant| tenant.id), Some(acme.id));

        Ok(())
    })
    .await
}

fn rows() -> bool {
    std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|isolation| isolation == "rows")
}

/// Whether the central database is SQLite, which lets one connection write at a time.
fn schema() -> bool {
    std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|mode| mode == "schema")
}

/// The file of the SQLite database the caller's connection uses.
async fn main_file() -> laravel::Result<String> {
    let rows = laravel::db::manager()
        .default_connection()?
        .query(laravel::db::AssertSqlSafe(
            "select file from pragma_database_list where name = 'main'",
        ))
        .select()
        .await?;

    rows.first().expect("a row").try_get(0)
}

fn sqlite() -> bool {
    std::env::var("TENANCY_TEST_SERVER").is_err()
}

#[laravel::test(app = create)]
async fn a_new_tenants_database_is_announced_once_when_its_ready(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-new").await?;

    let lines = seen("events-new");
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].starts_with("migrated"), "{lines:?}");
    // Listeners run in the central context, whatever the caller runs as.
    assert_eq!(lines[1], format!("created:events-new:{}:None", acme.id));
    // The listener seeded the tenant's database, and only it.
    assert_eq!(acme.run(names()).await?, ["Seeded"]);
    assert!(tenancy::central(names()).await?.is_empty());

    // Building it again, or migrating it with nothing to run, announces nothing.
    acme.create_database().await?;
    assert_eq!(acme.migrate().await?, 0);
    app.command("tenants:migrate --tenant events-new")
        .await
        .assert_successful();
    assert_eq!(seen("events-new").len(), 2);

    Ok(())
}

#[laravel::test(app = create)]
async fn a_listeners_error_is_returned_and_the_database_is_announced_at_most_once(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let refused = create!(Tenant {
        slug: "events-refused",
        name: "Refused"
    })
    .await?;

    let error = refused
        .create_database()
        .await
        .expect_err("the listener refused");
    assert!(
        error.to_string().contains("the listener refused"),
        "{error}"
    );
    // The database was built all the same, and building it again doesn't announce it again.
    refused.create_database().await?;
    let created: Vec<_> = seen("events-refused")
        .into_iter()
        .filter(|line| line.starts_with("created"))
        .collect();
    assert_eq!(created.len(), 1, "{created:?}");

    Ok(())
}

#[laravel::test(app = create)]
async fn a_database_event_inside_a_central_transaction_waits_for_the_commit(
    app: Application,
) -> laravel::Result<()> {
    // SQLite doesn't create a tenant's database inside a central transaction: see the test
    // after these.
    if sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();

    // A sign-up that creates its tenant and builds its database in one transaction: the
    // listener runs once the tenant is committed, so it finds it, and seeds it.
    let signed_up = tenancy::central(async {
        laravel::db::transaction(async |_| {
            let tenant = create!(Tenant {
                slug: "events-committed",
                name: "Committed"
            })
            .await?;
            tenant.create_database().await?;
            assert!(seen("events-committed").is_empty());

            Ok(tenant)
        })
        .await
    })
    .await?;
    let lines = seen("events-committed");
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(
        lines[1],
        format!("created:events-committed:{}:None", signed_up.id)
    );
    assert_eq!(signed_up.run(names()).await?, ["Seeded"]);

    // One that rolls back announces nothing.
    let built = create!(Tenant {
        slug: "events-rolled-back",
        name: "Rolled back"
    })
    .await?;
    let rolled_back = tenancy::central(async {
        laravel::db::transaction(async |_| {
            built.create_database().await?;
            Err::<(), _>(laravel::Error::msg("something after it failed"))
        })
        .await
    })
    .await;
    assert!(rolled_back.is_err());
    assert!(seen("events-rolled-back").is_empty());

    Ok(())
}

#[laravel::test(app = create)]
async fn a_listeners_error_inside_a_central_transaction_comes_back_from_the_transaction(
    app: Application,
) -> laravel::Result<()> {
    if sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let refused = create!(Tenant {
        slug: "events-refused-in-transaction",
        name: "Refused"
    })
    .await?;

    let error = tenancy::central(async {
        laravel::db::transaction(async |_| refused.create_database().await).await
    })
    .await
    .expect_err("the listener refused");
    assert!(
        format!("{error:#}").contains("the listener refused"),
        "{error:#}"
    );

    Ok(())
}

#[laravel::test(app = beside_another)]
async fn a_database_event_waits_for_the_central_commit_not_another_connections(
    app: Application,
) -> laravel::Result<()> {
    if sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();

    // A sign-up whose database is built inside a transaction on another connection, within the
    // central one: the inner transaction commits first, and the event still waits for the
    // central commit, when the tenant it names is committed too.
    let signed_up = tenancy::central(async {
        laravel::db::transaction(async |_| {
            let tenant = create!(Tenant {
                slug: "events-beside-committed",
                name: "Committed"
            })
            .await?;
            laravel::db::connection("other")?
                .transaction(async |_| tenant.create_database().await)
                .await?;
            assert!(seen("events-beside-committed").is_empty());

            Ok(tenant)
        })
        .await
    })
    .await?;
    let lines = seen("events-beside-committed");
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(
        lines[1],
        format!("created:events-beside-committed:{}:None", signed_up.id)
    );
    assert_eq!(signed_up.run(names()).await?, ["Seeded"]);

    Ok(())
}

#[laravel::test(app = beside_another)]
async fn a_tenant_built_while_another_connection_is_selected_is_still_announced(
    app: Application,
) -> laravel::Result<()> {
    if sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();

    // The tenant isn't committed yet, so only the central transaction can find it for its
    // events, whatever connection the code that builds it has selected.
    let signed_up = tenancy::central(async {
        laravel::db::transaction(async |_| {
            let tenant = create!(Tenant {
                slug: "events-selected-other",
                name: "Selected"
            })
            .await?;
            laravel::db::using_connection("other", tenant.create_database()).await?;

            Ok(tenant)
        })
        .await
    })
    .await?;
    let lines = seen("events-selected-other");
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(
        lines[1],
        format!("created:events-selected-other:{}:None", signed_up.id)
    );
    assert_eq!(signed_up.run(names()).await?, ["Seeded"]);

    Ok(())
}

#[laravel::test(app = create)]
async fn a_tenant_built_in_a_central_transaction_while_another_tenant_is_held_is_announced(
    app: Application,
) -> laravel::Result<()> {
    if sqlite() || rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-held-acme").await?;
    let central = laravel::config().database.default.clone();

    // From acme's work, a transaction on the central connection creates a tenant and builds its
    // database. Only that transaction can see the tenant, so that's where its events find it.
    let signed_up = acme
        .run(async {
            let signed_up = laravel::db::connection(&central)?
                .transaction(async |_| {
                    let signed_up = laravel::db::using_connection(central.clone(), async {
                        create!(Tenant {
                            slug: "events-held-signup",
                            name: "Signed up"
                        })
                        .await
                    })
                    .await?;
                    signed_up.create_database().await?;
                    assert!(seen("events-held-signup").is_empty());

                    Ok(signed_up)
                })
                .await?;
            // Still acme's work.
            assert_eq!(tenancy::key().as_deref(), Some("events-held-acme"));

            Ok::<_, laravel::Error>(signed_up)
        })
        .await?;
    let lines = seen("events-held-signup");
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].starts_with("migrated"), "{lines:?}");
    assert_eq!(
        lines[1],
        format!("created:events-held-signup:{}:None", signed_up.id)
    );
    assert_eq!(signed_up.run(names()).await?, ["Seeded"]);

    Ok(())
}

fn on_one_central_connection() -> Application {
    common::create_from(listening().with_envs([("DB_MAX_CONNECTIONS", "1")]))
}

#[laravel::test(app = on_one_central_connection)]
async fn a_tenant_built_in_a_central_transaction_while_another_tenant_is_held_on_one_connection(
    app: Application,
) -> laravel::Result<()> {
    if sqlite() || rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-held-one-acme").await?;
    let central = laravel::config().database.default.clone();

    // The transaction holds the only central connection, so every check made while the tenant
    // is built reads in that transaction rather than waiting for a second connection.
    let signed_up = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        Box::pin(acme.run(async {
            laravel::db::connection(&central)?
                .transaction(async |_| {
                    let signed_up = laravel::db::using_connection(central.clone(), async {
                        create!(Tenant {
                            slug: "events-held-one-signup",
                            name: "Signed up"
                        })
                        .await
                    })
                    .await?;
                    Box::pin(signed_up.create_database()).await?;

                    Ok(signed_up)
                })
                .await
        })),
    )
    .await
    .expect("building must not wait for the transaction's own connection")?;
    assert_eq!(signed_up.run(names()).await?, ["Seeded"]);

    Ok(())
}

#[laravel::test(app = create)]
async fn a_drop_in_a_central_transaction_sees_a_tenant_given_the_database_in_it(
    app: Application,
) -> laravel::Result<()> {
    if sqlite() || rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-held-drop-acme").await?;
    let victim = tenant("events-held-drop-victim").await?;
    let central = laravel::config().database.default.clone();

    // From acme's work, a central transaction gives another tenant the victim's database, then
    // drops the victim's database. The drop's check reads in that transaction, sees the database
    // is the other tenant's too, and refuses before anything is dropped.
    let dropped = acme
        .run(async {
            laravel::db::connection(&central)?
                .transaction(async |_| {
                    laravel::db::using_connection(central.clone(), async {
                        create!(Tenant {
                            slug: "events-held-drop-twin",
                            name: "Twin",
                            database: Some("tenant_events-held-drop-victim".to_owned())
                        })
                        .await
                    })
                    .await?;
                    let dropped = Box::pin(victim.drop_database()).await;

                    Err::<(), _>(laravel::Error::msg(format!(
                        "rolled back: {}",
                        match dropped {
                            Ok(()) => "dropped".to_owned(),
                            Err(error) => format!("{error:#}"),
                        }
                    )))
                })
                .await
        })
        .await
        .expect_err("rolled back");
    assert!(
        format!("{dropped:#}").contains("events-held-drop-twin"),
        "{dropped:#}"
    );
    assert_eq!(victim.run(names()).await?, ["Seeded"]);

    Ok(())
}

#[laravel::test(app = create)]
async fn on_sqlite_a_tenants_database_is_never_created_inside_a_central_transaction(
    app: Application,
) -> laravel::Result<()> {
    if !sqlite() || rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();

    // SQLite gives a rolled-back row's primary key to the next row, so a database that outlived
    // the rollback would be the next tenant's, with whatever was written to it.
    let refused = tenancy::central(async {
        laravel::db::transaction(async |_| {
            let tenant = create!(Tenant {
                slug: "events-sqlite-refused",
                name: "Refused"
            })
            .await?;
            Ok(tenant.create_database().await)
        })
        .await
    })
    .await?;
    let error = refused.expect_err("refused");
    assert!(
        error
            .to_string()
            .contains("committed to the central SQLite database"),
        "{error}"
    );
    assert!(seen("events-sqlite-refused").is_empty());

    // Once the transaction has committed, it's built and announced as usual.
    let tenant = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::slug.eq("events-sqlite-refused"))
            .first()
            .await
    })
    .await?
    .expect("the committed tenant");
    tenant.create_database().await?;
    assert_eq!(tenant.run(names()).await?, ["Seeded"]);

    Ok(())
}

#[laravel::test(app = create)]
async fn on_sqlite_an_unmarked_database_is_never_claimed_inside_a_central_transaction(
    app: Application,
) -> laravel::Result<()> {
    if !sqlite() || rows() || schema() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    // An empty database file where a tenant's database will be named, as one left by an
    // earlier run or copied in by hand.
    let probe = create!(Tenant {
        slug: "events-probe",
        name: "Probe",
        database: Some("events_probe".to_owned())
    })
    .await?;
    probe.create_database().await?;
    let file = probe.run(main_file()).await?;
    let unmarked = file.replace("events_probe", "events_unmarked");
    assert_ne!(file, unmarked);
    std::fs::write(&unmarked, b"")?;

    // A sign-up that would claim it in a transaction that then rolls back. SQLite gives the
    // rolled-back row's primary key to the next row, so a claim that outlived the rollback would
    // hand the next tenant the database, and what was written to it.
    let rolled_back = tenancy::central(async {
        laravel::db::transaction(async |_| {
            let tenant = create!(Tenant {
                slug: "events-unmarked",
                name: "Unmarked",
                database: Some("events_unmarked".to_owned())
            })
            .await?;
            let built = tenant.create_database().await;
            if built.is_ok() {
                tenant
                    .run(async {
                        create!(Project {
                            name: "Left behind"
                        })
                        .await
                    })
                    .await?;
            }
            Err::<(), _>(laravel::Error::msg(format!("rolled back after {built:?}")))
        })
        .await
    })
    .await
    .expect_err("rolled back");
    assert!(
        format!("{rolled_back:#}").contains("committed to the central SQLite database"),
        "{rolled_back:#}"
    );

    // The next tenant, given the same primary key, finds nothing of the rolled-back one's.
    let next = create!(Tenant {
        slug: "events-unmarked-next",
        name: "Next",
        database: Some("events_unmarked".to_owned())
    })
    .await?;
    next.create_database().await?;
    assert!(!next.run(names()).await?.contains(&"Left behind".to_owned()));

    Ok(())
}

#[laravel::test(app = create)]
async fn on_sqlite_a_signup_cannot_build_its_uncommitted_database_from_another_tenants_work(
    app: Application,
) -> laravel::Result<()> {
    if !sqlite() || rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-scoped-acme").await?;

    // Another tenant's work doesn't see the sign-up's transaction, so it can't tell the tenant
    // isn't committed. Its database isn't made or claimed there either.
    let rolled_back = tenancy::central(async {
        laravel::db::transaction(async |_| {
            let signed_up = create!(Tenant {
                slug: "events-scoped-signup",
                name: "Signed up"
            })
            .await?;
            let built = acme
                .run(async {
                    let built = signed_up.create_database().await;
                    if built.is_ok() {
                        signed_up
                            .run(async {
                                create!(Project {
                                    name: "Left behind"
                                })
                                .await
                            })
                            .await?;
                    }
                    Ok::<_, laravel::Error>(built)
                })
                .await?;
            Err::<(), _>(laravel::Error::msg(format!("rolled back after {built:?}")))
        })
        .await
    })
    .await
    .expect_err("rolled back");
    assert!(
        format!("{rolled_back:#}").contains("committed to the central SQLite database"),
        "{rolled_back:#}"
    );

    // The next sign-up is given the rolled-back primary key, and finds nothing of the first's.
    let next = create!(Tenant {
        slug: "events-scoped-signup",
        name: "Next"
    })
    .await?;
    next.create_database().await?;
    assert_eq!(next.run(names()).await?, ["Seeded"]);

    Ok(())
}

#[laravel::test(app = create)]
async fn claiming_an_existing_empty_database_announces_it_once(
    app: Application,
) -> laravel::Result<()> {
    if !sqlite() || rows() || schema() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let probe = create!(Tenant {
        slug: "events-claim-probe",
        name: "Probe",
        database: Some("events_claim_probe".to_owned())
    })
    .await?;
    probe.create_database().await?;
    let file = probe.run(main_file()).await?;
    let empty = file.replace("events_claim_probe", "events_claimed_empty");
    assert_ne!(file, empty);
    std::fs::write(&empty, b"")?;

    // An empty database already in place becomes the tenant's, and that's announced like a
    // database made for it. Building it again announces nothing.
    let tenant = create!(Tenant {
        slug: "events-claimed-empty",
        name: "Claimed",
        database: Some("events_claimed_empty".to_owned())
    })
    .await?;
    tenant.create_database().await?;
    tenant.create_database().await?;
    let created: Vec<_> = seen("events-claimed-empty")
        .into_iter()
        .filter(|line| line.starts_with("created"))
        .collect();
    assert_eq!(created.len(), 1, "{created:?}");
    assert_eq!(tenant.run(names()).await?, ["Seeded"]);

    Ok(())
}

#[laravel::test(app = create)]
async fn on_sqlite_a_tenants_own_database_can_be_migrated_inside_a_central_transaction(
    app: Application,
) -> laravel::Result<()> {
    if !sqlite() || rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-owned-in-transaction").await?;

    let ran = tenancy::central(async {
        laravel::db::transaction(async |_| {
            acme.create_database().await?;

            acme.migrate().await
        })
        .await
    })
    .await?;
    assert_eq!(ran, 0);
    assert_eq!(acme.run(names()).await?, ["Seeded"]);

    Ok(())
}

#[laravel::test(app = create)]
async fn a_tenant_is_never_migrated_inside_a_transaction_on_its_own_database(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-migrated-in-transaction").await?;

    // Its migrations would commit or roll back with the transaction, after the event said
    // they ran.
    let error = acme
        .run(async { laravel::db::transaction(async |_| acme.migrate().await).await })
        .await
        .expect_err("refused");
    assert!(
        error
            .to_string()
            .contains("inside a transaction on its own database"),
        "{error}"
    );
    // Even from code in that transaction that has moved to another connection: the migrations
    // would run on the tenant's connection, in its transaction.
    let central = laravel::config().database.default.clone();
    let error = acme
        .run(async {
            laravel::db::transaction(async |_| {
                laravel::db::using_connection(central, acme.migrate()).await
            })
            .await
        })
        .await
        .expect_err("refused");
    assert!(
        error
            .to_string()
            .contains("inside a transaction on its own database"),
        "{error}"
    );
    // Nor built again, which would migrate it there too. It's refused before anything is made.
    for refused in [
        acme.run(async { laravel::db::transaction(async |_| acme.create_database().await).await })
            .await,
        acme.run(async {
            laravel::db::transaction(async |_| {
                laravel::db::using_connection(
                    laravel::config().database.default.clone(),
                    acme.create_database(),
                )
                .await
            })
            .await
        })
        .await,
    ] {
        let error = refused.expect_err("refused");
        assert!(
            error
                .to_string()
                .contains("inside a transaction on its own database"),
            "{error}"
        );
    }
    // Outside one, it's migrated as before.
    assert_eq!(acme.migrate().await?, 0);

    Ok(())
}

#[laravel::test(app = create)]
async fn a_refused_build_never_creates_a_moved_tenants_database(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-moved-refused").await?;

    // Inside a transaction on its own database, the tenant is moved to a database that doesn't
    // exist yet, and built there. That's refused before the new database is made.
    let moved = acme
        .run(async {
            laravel::db::transaction(async |_| {
                let mut moved = acme.clone();
                tenancy::central(async {
                    update!(moved {
                        database: Some("events_moved_refused".to_owned())
                    })
                    .await
                })
                .await?;
                let error = moved.create_database().await.expect_err("refused");
                assert!(
                    error
                        .to_string()
                        .contains("inside a transaction on its own database"),
                    "{error}"
                );

                Ok(moved)
            })
            .await
        })
        .await?;

    // Built once the transaction is over, it's a new database, and announced as one.
    moved.create_database().await?;
    let created: Vec<_> = seen("events-moved-refused")
        .into_iter()
        .filter(|line| line.starts_with("created"))
        .collect();
    assert_eq!(created.len(), 2, "{created:?}");

    Ok(())
}

#[laravel::test(app = create)]
async fn a_maintenance_change_stands_when_the_callers_transaction_rolls_back(
    app: Application,
) -> laravel::Result<()> {
    // SQLite has one writer, so the command would wait for the transaction around it.
    if sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    tenant("events-down-rolled-back").await?;

    // The command runs in a context of its own, and commits its change before it announces it.
    let rolled_back = tenancy::central(async {
        laravel::db::transaction(async |_| {
            app.command("tenants:down --tenant events-down-rolled-back")
                .await
                .assert_successful();
            Err::<(), _>(laravel::Error::msg("something after it failed"))
        })
        .await
    })
    .await;
    assert!(rolled_back.is_err());

    let lines: Vec<_> = seen("events-down-rolled-back")
        .into_iter()
        .filter(|line| line.starts_with("down"))
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let tenant = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::slug.eq("events-down-rolled-back"))
            .use_write_connection()
            .first()
            .await
    })
    .await?
    .expect("the tenant");
    assert!(tenant.is_down_for_maintenance());

    Ok(())
}

#[laravel::test(app = create)]
async fn a_dropped_database_is_announced_with_the_tenant_that_owned_it(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let first = tenant("events-dropped").await?;
    first.drop_database().await?;
    assert_eq!(
        seen("events-dropped").last(),
        Some(&format!("dropped:events-dropped:{}:None", first.id))
    );

    // A later tenant given the key gets its own announcements, never the first owner's.
    tenancy::central(async {
        Tenant::query()
            .filter(Tenant::id.eq(first.id))
            .delete()
            .await
    })
    .await?;
    let second = tenant("events-dropped").await?;
    assert_ne!(first.id, second.id);
    app.command("tenants:migrate-fresh --tenant events-dropped --force")
        .await
        .assert_successful();
    let lines = seen("events-dropped");
    assert!(
        lines.contains(&format!("dropped:events-dropped:{}:None", second.id)),
        "{lines:?}"
    );
    assert_eq!(
        lines.last(),
        Some(&format!("created:events-dropped:{}:None", second.id))
    );

    Ok(())
}

#[laravel::test(app = create)]
async fn a_pending_tenant_cleared_away_is_announced_after_its_row_is_gone(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::name.eq("Pending"))
            .first()
            .await
    })
    .await?
    .expect("a pending tenant");
    // Pending tenants are announced like any other.
    assert!(
        seen(&pending.slug)
            .iter()
            .any(|line| line.starts_with("created")),
    );

    app.command("tenants:pending-clear")
        .await
        .assert_successful();

    assert_eq!(
        seen(&pending.slug).last(),
        Some(&format!("dropped:{}:{}:None", pending.slug, pending.id))
    );

    Ok(())
}

#[laravel::test(app = create)]
async fn putting_a_tenant_down_and_up_is_announced(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-down").await?;

    app.command("tenants:down --tenant events-down")
        .await
        .assert_successful();
    app.command("tenants:up --tenant events-down")
        .await
        .assert_successful();

    let lines = seen("events-down");
    assert_eq!(
        lines[lines.len() - 2..],
        [
            format!("down:events-down:{}:None", acme.id),
            format!("up:events-down:{}:None", acme.id),
        ]
    );

    Ok(())
}

/// The tenants a `#[listener]` function saw created.
static DISCOVERED: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[laravel::event::listener]
async fn discovered(event: Event<DatabaseCreated>) {
    DISCOVERED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(event.tenant_key().to_owned());
}

#[laravel::test]
async fn a_listener_function_is_discovered_like_any_other() -> laravel::Result<()> {
    let app = common::create_from(common::configure().with_events(|events, _| {
        events.discover(env!("CARGO_CRATE_NAME"));
    }));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        tenant("events-discovered").await?;

        assert!(
            DISCOVERED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(&"events-discovered".to_owned())
        );

        Ok(())
    })
    .await
}

/// A listener that fails after a sign-up has been given the tenant it's told about.
async fn signed_up_then_failed(event: Event<DatabaseCreated>) -> laravel::Result<()> {
    let given = Tenant::pull_pending()
        .await?
        .expect("the tenant just built");
    assert_eq!(given.id.to_string(), event.tenant_id());

    Err(laravel::Error::msg("the listener failed"))
}

fn signing_up_during_the_build() -> Application {
    common::create_from(common::configure().with_events(|events, _| {
        events.listen(signed_up_then_failed);
    }))
}

#[laravel::test(app = signing_up_during_the_build)]
async fn a_pending_tenant_given_out_before_its_build_failed_is_kept(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();

    app.command("tenants:pending-create --count 1")
        .await
        .assert_exit_code(1);

    // The customer's tenant, and its database, are still there for them.
    let given = tenancy::central(async { Tenant::query().first().await })
        .await?
        .expect("the tenant the sign-up was given");
    assert!(!given.is_pending());
    given
        .run(async { create!(Project { name: "Mine" }).await })
        .await?;
    assert_eq!(given.run(names()).await?, ["Mine"]);

    Ok(())
}

/// What the queued listeners did, as `what:key:attempt-or-id`.
static QUEUED: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn did(line: String) {
    QUEUED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(line);
}

/// The queued listeners' lines about the tenant `key`, in the order they were written.
fn did_for(key: &str) -> Vec<String> {
    QUEUED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|line| line.split(':').nth(1) == Some(key))
        .cloned()
        .collect()
}

/// Whether `run` ran the work, refused because the event is stale, or refused another way.
fn outcome<T>(ran: &laravel::Result<T>) -> &'static str {
    match ran {
        Ok(_) => "entered",
        Err(error) if error.is::<StaleTenantEvent>() => "stale",
        Err(_) => "refused",
    }
}

/// Seeds a new tenant's database from a queue worker. It fails its first attempt for the tenant
/// `events-retried`, so the worker tries again.
#[laravel::event::listener(queued, tries = 2)]
async fn seed_later(event: Event<DatabaseCreated>, attempt: &Attempt) -> laravel::Result<()> {
    let ran = event
        .run(async {
            create!(Project {
                name: "Seeded later"
            })
            .await
            .map(drop)
        })
        .await;
    did(format!(
        "{}:{}:{}",
        outcome(&ran),
        event.tenant_key(),
        attempt.number()
    ));
    if event.tenant_key() == "events-retried" && attempt.number() == 1 {
        return Err(laravel::Error::msg("try again"));
    }

    Ok(())
}

#[laravel::event::listener(queued)]
async fn drop_later(event: Event<DatabaseDropped>) {
    let ran = event.run(async { Ok(()) }).await;
    did(format!(
        "dropped-{}:{}:{}",
        outcome(&ran),
        event.tenant_key(),
        event.tenant_id()
    ));
}

#[laravel::event::listener(queued)]
async fn down_later(event: Event<MaintenanceModeEnabled>) {
    let ran = event.run(async { Ok(()) }).await;
    did(format!("down-{}:{}", outcome(&ran), event.tenant_key()));
}

#[laravel::event::listener(queued)]
async fn up_later(event: Event<MaintenanceModeDisabled>) {
    let ran = event.run(async { Ok(()) }).await;
    did(format!("up-{}:{}", outcome(&ran), event.tenant_key()));
}

/// An application whose listeners are all queued, on the `database` connection.
fn queued() -> Application {
    common::create_from(
        common::configure()
            .with_envs([("QUEUE_CONNECTION", "database")])
            .with_events(|events, _| {
                events
                    .listen(seed_later)
                    .listen(drop_later)
                    .listen(down_later)
                    .listen(up_later);
            }),
    )
}

async fn work(app: &Application) {
    app.command("queue:work --stop-when-empty").await;
}

async fn delete_row(id: i64) -> laravel::Result<()> {
    tenancy::central(async { Tenant::query().filter(Tenant::id.eq(id)).delete().await })
        .await
        .map(drop)
}

#[laravel::test(app = queued)]
async fn a_listener_reloads_its_tenant_on_every_attempt(app: Application) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-retried").await?;

    app.command("queue:work --max-jobs 1 --stop-when-empty")
        .await;
    assert_eq!(did_for("events-retried"), ["entered:events-retried:1"]);

    // The tenant is deleted before the worker tries again, which then doesn't run as it.
    delete_row(acme.id).await?;
    work(&app).await;

    assert_eq!(
        did_for("events-retried"),
        ["entered:events-retried:1", "stale:events-retried:2"]
    );

    Ok(())
}

#[laravel::test(app = queued)]
async fn a_reassigned_key_never_enters_the_new_tenant(app: Application) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let first = tenant("events-reassigned").await?;
    first.drop_database().await?;
    delete_row(first.id).await?;
    // Given the key before the first tenant's event is handled.
    let second = tenant("events-reassigned").await?;

    work(&app).await;

    let seeded: Vec<_> = did_for("events-reassigned")
        .into_iter()
        .filter(|line| !line.starts_with("dropped"))
        .collect();
    assert_eq!(
        seeded,
        ["stale:events-reassigned:1", "entered:events-reassigned:1"]
    );
    // Only the second tenant's own event seeded its database.
    assert_eq!(second.run(names()).await?, ["Seeded later"]);
    assert!(tenancy::central(names()).await?.is_empty());

    Ok(())
}

#[laravel::test(app = queued)]
async fn a_moved_database_is_refused_even_with_a_warm_pool(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let mut acme = tenant("events-moved").await?;
    // Its pool is open, and was checked a moment ago.
    acme.run(names()).await?;

    // Moved to a database of its own before its first event is handled. Building the new one
    // queues an event of its own.
    update!(acme {
        database: Some("events_moved_elsewhere".to_owned())
    })
    .await?;
    acme.create_database().await?;
    work(&app).await;

    assert_eq!(
        did_for("events-moved"),
        ["stale:events-moved:1", "entered:events-moved:1"]
    );
    assert_eq!(acme.run(names()).await?, ["Seeded later"]);

    Ok(())
}

#[laravel::test(app = queued)]
async fn a_drop_observer_cannot_enter_after_a_rebuild(app: Application) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-rebuilt").await?;
    acme.drop_database().await?;
    acme.create_database().await?;

    work(&app).await;

    assert!(
        did_for("events-rebuilt").contains(&format!("dropped-stale:events-rebuilt:{}", acme.id)),
        "{:?}",
        did_for("events-rebuilt")
    );

    Ok(())
}

#[laravel::test(app = queued)]
async fn a_restored_pending_build_cannot_seed_even_before_handout(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;

    work(&app).await;

    assert_eq!(
        did_for(&pending.slug),
        [format!("stale:{}:1", pending.slug)]
    );
    assert!(pending.run(names()).await?.is_empty());

    Ok(())
}

/// The tenant a sign-up was given while its database was still being built, by its slug.
static CLAIMED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Gives the first pending tenant to a customer as soon as its migrations ran, before its
/// database is announced as created, and writes the customer's first project.
async fn claim_on_migrated(event: Event<DatabaseMigrated>) -> laravel::Result<()> {
    if !CLAIMED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_empty()
    {
        return Ok(());
    }
    let given = Tenant::pull_pending()
        .await?
        .expect("the tenant just migrated");
    assert_eq!(given.id.to_string(), event.tenant_id());
    given
        .run(async { create!(Project { name: "Mine" }).await.map(drop) })
        .await?;
    CLAIMED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(given.slug);

    Ok(())
}

async fn seed_now(event: Event<DatabaseCreated>) {
    let ran = event
        .run(async { create!(Project { name: "Seeded" }).await.map(drop) })
        .await;
    did(format!("now-{}:{}", outcome(&ran), event.tenant_key()));
}

fn claiming_on_migrated() -> Application {
    common::create_from(
        common::configure()
            .with_envs([("QUEUE_CONNECTION", "database")])
            .with_events(|events, _| {
                events
                    .listen(claim_on_migrated)
                    .listen(seed_now)
                    .listen(seed_later);
            }),
    )
}

#[laravel::test(app = claiming_on_migrated)]
async fn a_tenant_claimed_while_its_database_migrates_is_never_seeded(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1").await;
    let slug = CLAIMED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .first()
        .cloned()
        .expect("a tenant given out during its build");

    work(&app).await;

    // The database was built for the pool, so its event is the pool's: once the tenant is a
    // customer's, neither the listener that runs at once nor the queued one can enter it.
    assert_eq!(
        did_for(&slug),
        [format!("now-stale:{slug}"), format!("stale:{slug}:1")]
    );
    let given =
        tenancy::central(async { Tenant::query().filter(Tenant::slug.eq(&slug)).first().await })
            .await?
            .expect("the customer's tenant");
    assert_eq!(given.run(names()).await?, ["Mine"]);

    Ok(())
}

/// Seeds a pool tenant's database where the event is dispatched, inside the caller's transaction.
async fn seed_at_dispatch(event: Event<DatabaseCreated>) {
    let ran = event
        .run(async {
            create!(Project {
                name: "Seeded at dispatch"
            })
            .await
            .map(drop)
        })
        .await;
    did(format!(
        "at-dispatch-{}:{}",
        outcome(&ran),
        event.tenant_key()
    ));
}

fn handing_back_builder() -> ApplicationBuilder {
    common::configure()
        .with_envs([("QUEUE_CONNECTION", "database")])
        .with_events(|events, _| {
            events
                .listen(seed_now)
                .listen_at_dispatch(seed_at_dispatch)
                .listen(seed_later)
                .listen(drop_later);
        })
}

fn handing_back() -> Application {
    common::create_from(handing_back_builder())
}

/// As [`handing_back`], with a second connection to the central database, as an application
/// that keeps its workflow runs, or anything else, on a connection of its own has.
fn handing_back_beside_another() -> Application {
    common::create_from(with_another_connection(handing_back_builder()))
}

#[laravel::test(app = handing_back)]
async fn a_hand_out_that_rolled_back_leaves_no_event_behind(
    app: Application,
) -> laravel::Result<()> {
    // SQLite refuses to build inside the transaction: see the test about it.
    if rows() || sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let pending = create!(Tenant {
        slug: "events-handed-back",
        name: "Pending"
    })
    .await?;
    pending.create_database().await?;
    work(&app).await;

    // A sign-up is given the tenant and builds its database again, then fails, so the tenant
    // goes back to the pool with its new database.
    let rolled_back = tenancy::central(async {
        laravel::db::transaction(async |_| {
            let given = Tenant::pull_pending().await?.expect("the pending tenant");
            given.drop_database().await?;
            given.create_database().await?;
            Err::<(), _>(laravel::Error::msg("the sign-up failed"))
        })
        .await
    })
    .await;
    assert!(rolled_back.is_err());

    let customer = Tenant::pull_pending()
        .await?
        .expect("the tenant, back in the pool");
    assert_eq!(customer.id, pending.id);
    work(&app).await;

    // Only the pool's first build was announced. The sign-up's events went with its
    // transaction, so no listener, at dispatch, at once or queued, wrote into the database the
    // customer was given.
    let mut seeded: Vec<_> = did_for("events-handed-back")
        .into_iter()
        .filter(|line| !line.starts_with("dropped"))
        .collect();
    seeded.sort();
    assert_eq!(
        seeded,
        [
            "at-dispatch-entered:events-handed-back",
            "now-entered:events-handed-back",
            "stale:events-handed-back:1"
        ]
    );
    assert!(customer.run(names()).await?.is_empty());

    Ok(())
}

#[laravel::test(app = handing_back_beside_another)]
async fn a_hand_out_rolled_back_after_another_connection_committed_leaves_no_event_behind(
    app: Application,
) -> laravel::Result<()> {
    if rows() || sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let pending = create!(Tenant {
        slug: "events-handed-back-beside",
        name: "Pending"
    })
    .await?;
    pending.create_database().await?;
    work(&app).await;

    // The sign-up rebuilds the tenant inside a transaction on another connection, which
    // commits, and then the central transaction rolls back and the tenant goes back to the pool.
    let rolled_back = tenancy::central(async {
        laravel::db::transaction(async |_| {
            let given = Tenant::pull_pending().await?.expect("the pending tenant");
            laravel::db::connection("other")?
                .transaction(async |_| {
                    given.drop_database().await?;
                    given.create_database().await
                })
                .await?;
            Err::<(), _>(laravel::Error::msg("the sign-up failed"))
        })
        .await
    })
    .await;
    assert!(rolled_back.is_err());

    let customer = Tenant::pull_pending()
        .await?
        .expect("the tenant, back in the pool");
    assert_eq!(customer.id, pending.id);
    work(&app).await;

    // The sign-up's events went with the central transaction, not the other connection's.
    let mut seeded: Vec<_> = did_for("events-handed-back-beside")
        .into_iter()
        .filter(|line| !line.starts_with("dropped"))
        .collect();
    seeded.sort();
    assert_eq!(
        seeded,
        [
            "at-dispatch-entered:events-handed-back-beside",
            "now-entered:events-handed-back-beside",
            "stale:events-handed-back-beside:1"
        ]
    );
    assert!(customer.run(names()).await?.is_empty());

    Ok(())
}

#[laravel::test(app = queued)]
async fn a_queued_drop_observer_needs_no_tenant_row(app: Application) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;
    app.command("tenants:pending-clear")
        .await
        .assert_successful();

    work(&app).await;

    // The row was gone before the worker ran, and the event still names the tenant.
    assert!(
        did_for(&pending.slug).contains(&format!("dropped-stale:{}:{}", pending.slug, pending.id)),
        "{:?}",
        did_for(&pending.slug)
    );

    Ok(())
}

#[laravel::test(app = queued)]
async fn a_maintenance_event_runs_only_while_its_change_stands(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenant("events-flapped").await?;
    for command in ["down", "up", "down"] {
        app.command(&format!("tenants:{command} --tenant events-flapped"))
            .await
            .assert_successful();
    }

    work(&app).await;

    // A restored event about putting a tenant down is only a record, and one about bringing it
    // up doesn't run while it's down again.
    let maintenance = || {
        did_for("events-flapped")
            .into_iter()
            .filter(|line| line.starts_with("down") || line.starts_with("up"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        maintenance(),
        [
            "down-stale:events-flapped",
            "up-refused:events-flapped",
            "down-stale:events-flapped",
        ]
    );

    app.command("tenants:up --tenant events-flapped")
        .await
        .assert_successful();
    work(&app).await;
    assert_eq!(
        maintenance().last().map(String::as_str),
        Some("up-entered:events-flapped")
    );

    Ok(())
}

/// The jobs on the queue, as their ID and payload.
async fn queued_jobs() -> laravel::Result<Vec<(i64, String)>> {
    tenancy::central(async {
        laravel::db::table("jobs")
            .select(["id", "payload"])
            .get::<(i64, String)>()
            .await
    })
    .await
}

/// Edits the payload of every queued job that holds `from`, as a forged or damaged job would be.
async fn tamper(from: &str, to: &str) -> laravel::Result<()> {
    let mut tampered = 0;
    for (id, payload) in queued_jobs().await? {
        if !payload.contains(from) {
            continue;
        }
        tenancy::central(async {
            laravel::db::table("jobs")
                .filter(laravel::db::col("id").eq(id))
                .update(laravel::db::values! { payload: payload.replace(from, to) })
                .await
        })
        .await?;
        tampered += 1;
    }
    assert!(
        tampered > 0,
        "no job holds {from}: {:?}",
        queued_jobs().await?
    );

    Ok(())
}

/// The errors of the jobs that failed for good.
async fn failures() -> laravel::Result<Vec<String>> {
    tenancy::central(async {
        laravel::db::table("failed_jobs")
            .pluck::<String>("error")
            .await
    })
    .await
}

#[laravel::test(app = queued)]
async fn a_partial_event_identity_never_runs_centrally(app: Application) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-partial").await?;
    tamper(
        &format!(r#""tenant_id":"{}""#, acme.id),
        r#""tenant_id":"""#,
    )
    .await?;

    work(&app).await;

    // The listener never ran, as the tenant or centrally.
    assert!(did_for("events-partial").is_empty());
    assert!(tenancy::central(names()).await?.is_empty());
    assert!(acme.run(names()).await?.is_empty());
    let failures = failures().await?;
    assert!(
        failures
            .iter()
            .any(|error| error.contains("forged or damaged")),
        "{failures:?}"
    );

    Ok(())
}

#[laravel::test(app = queued)]
async fn an_unknown_envelope_version_is_refused(app: Application) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-versioned").await?;
    tamper(
        r#""version":"1","tenant_key":"events-versioned""#,
        r#""version":"2","tenant_key":"events-versioned""#,
    )
    .await?;

    work(&app).await;

    assert!(did_for("events-versioned").is_empty());
    assert!(acme.run(names()).await?.is_empty());
    assert_eq!(failures().await?.len(), 1);

    Ok(())
}

#[laravel::test(app = create)]
async fn two_tenants_down_at_once_announce_the_transition_once(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let racing = tenant("racing-down").await?;

    // Each reaches the model's hook before writing and waits there for the other, so both
    // would read the tenant as up, and both announce it, if nothing kept them apart.
    let (first, second) = tokio::join!(
        app.command("tenants:down --tenant racing-down"),
        app.command("tenants:down --tenant racing-down"),
    );
    drop((first, second));

    let downs: Vec<_> = seen("racing-down")
        .into_iter()
        .filter(|line| line.starts_with("down"))
        .collect();
    assert_eq!(downs, [format!("down:racing-down:{}:None", racing.id)]);

    Ok(())
}

#[laravel::test(app = create)]
async fn repeating_down_does_not_announce_a_second_transition(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-repeated").await?;
    for command in ["down", "down", "up", "up"] {
        app.command(&format!("tenants:{command} --tenant events-repeated"))
            .await
            .assert_successful();
    }

    let lines: Vec<_> = seen("events-repeated")
        .into_iter()
        .filter(|line| line.starts_with("down") || line.starts_with("up"))
        .collect();
    assert_eq!(
        lines,
        [
            format!("down:events-repeated:{}:None", acme.id),
            format!("up:events-repeated:{}:None", acme.id),
        ]
    );

    Ok(())
}

/// Replaces the tenant `events-down-second` with a new one under the same key once
/// `events-down-first` is down, as a deletion and a sign-up between the two would.
async fn replace_on_down(event: Event<MaintenanceModeEnabled>) -> laravel::Result<()> {
    if event.tenant_key() != "events-down-first" {
        return Ok(());
    }
    let second = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::slug.eq("events-down-second"))
            .first()
            .await
    })
    .await?
    .expect("the second tenant");
    second.drop_database().await?;
    delete_row(second.id).await?;
    tenant("events-down-second").await?;

    Ok(())
}

fn replacing_on_down() -> Application {
    common::create_from(common::configure().with_events(|events, _| {
        events.listen(replace_on_down).listen(down);
    }))
}

#[laravel::test(app = replacing_on_down)]
async fn a_tenant_given_a_selected_key_is_never_put_down_in_its_place(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenant("events-down-first").await?;
    let replaced = tenant("events-down-second").await?;

    app.command("tenants:down --tenant events-down-first --tenant events-down-second")
        .await
        .assert_exit_code(1);

    // The tenant the command selected is gone, and the one that has its key now is left up,
    // with nothing announced about it.
    let successor = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::slug.eq("events-down-second"))
            .use_write_connection()
            .first()
            .await
    })
    .await?
    .expect("the new tenant");
    assert_ne!(successor.id, replaced.id);
    assert!(!successor.is_down_for_maintenance());
    assert!(seen("events-down-second").is_empty());
    assert_eq!(seen("events-down-first").len(), 1);

    Ok(())
}

/// The events about new databases, kept after their listener returned.
static RETAINED: Mutex<Vec<Event<DatabaseCreated>>> = Mutex::new(Vec::new());

async fn retain(event: Event<DatabaseCreated>) {
    RETAINED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(event);
}

fn retaining_builder() -> ApplicationBuilder {
    common::configure().with_events(|events, _| {
        events.listen(created).listen(retain);
    })
}

fn retaining() -> Application {
    common::create_from(retaining_builder())
}

fn retaining_beside_another() -> Application {
    common::create_from(with_another_connection(retaining_builder()))
}

fn retained(key: &str) -> Event<DatabaseCreated> {
    RETAINED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|event| event.tenant_key() == key)
        .cloned()
        .expect("the event")
}

async fn only_pending() -> laravel::Result<Tenant> {
    Ok(tenancy::central(async {
        Tenant::query()
            .filter(Tenant::name.eq("Pending"))
            .first()
            .await
    })
    .await?
    .expect("a pending tenant"))
}

#[laravel::test(app = retaining)]
async fn a_synchronous_created_listener_seeds_a_still_pending_database(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;

    // The listener seeded it before it was handed out.
    assert!(pending.is_pending());
    assert_eq!(pending.run(names()).await?, ["Seeded"]);

    Ok(())
}

#[laravel::test(app = retaining)]
async fn an_unclaimed_database_event_cannot_enter_after_handout(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;
    let event = retained(&pending.slug);
    // Kept after its listener returned, it can still set the tenant up while it's pending.
    event.run(async { Ok(()) }).await?;

    let given = Tenant::pull_pending().await?.expect("the pending tenant");
    assert_eq!(given.id, pending.id);

    let error = event
        .run(async {
            create!(Project { name: "Late" }).await?;
            Ok(())
        })
        .await
        .expect_err("handed out");
    assert!(error.is::<StaleTenantEvent>(), "{error:#}");
    assert_eq!(given.run(names()).await?, ["Seeded"]);

    Ok(())
}

#[laravel::test(app = retaining_beside_another)]
async fn a_kept_pool_event_cannot_enter_after_a_handout_its_context_cant_see(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-kept-acme").await?;
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;
    let event = retained(&pending.slug);
    let started = std::sync::atomic::AtomicBool::new(false);
    let late = || async {
        started.store(true, std::sync::atomic::Ordering::SeqCst);
        create!(Project { name: "Late" }).await?;
        Ok(())
    };

    // A sign-up hands the tenant out in a transaction, then the kept event runs from work that
    // has another connection selected, and from another tenant's work, which doesn't see the
    // transaction at all. Neither may enter the tenant, and the sign-up then rolls back.
    let outcomes = std::sync::Mutex::new(Vec::new());
    let rolled_back = tenancy::central(async {
        laravel::db::transaction(async |_| {
            let given = Tenant::pull_pending().await?.expect("the pending tenant");
            assert_eq!(given.id, pending.id);
            let beside = laravel::db::using_connection("other", event.run(late())).await;
            let held = acme.run(event.run(late())).await;
            let mut outcomes = outcomes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            outcomes.extend([beside, held]);

            Err::<(), _>(laravel::Error::msg("the sign-up failed"))
        })
        .await
    })
    .await;
    let rolled_back = rolled_back.expect_err("rolled back");
    assert!(
        format!("{rolled_back:#}").contains("the sign-up failed"),
        "{rolled_back:#}"
    );
    let outcomes = outcomes
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(outcomes.len(), 2);
    for outcome in outcomes {
        let error = outcome.expect_err("handed out");
        assert!(error.is::<StaleTenantEvent>(), "{error:#}");
    }
    // Back in the pool, the tenant still isn't the kept event's to enter.
    let error = event.run(late()).await.expect_err("handed out once");
    assert!(error.is::<StaleTenantEvent>(), "{error:#}");
    assert!(!started.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(pending.run(names()).await?, ["Seeded"]);

    Ok(())
}

#[laravel::test(app = retaining)]
async fn a_pool_event_made_after_an_uncommitted_handout_cannot_enter(
    app: Application,
) -> laravel::Result<()> {
    // SQLite has one writer, so another tenant's work can't build while the hand-out is open.
    if rows() || sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-later-acme").await?;
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;

    // The sign-up is given the tenant, and before it commits, acme's work, which reads the
    // tenant as still pending, builds its database again. That build's events are about a
    // tenant handed out already, so its listener can't seed it, and the sign-up rolls back.
    let rebuilt = tenancy::central(async {
        laravel::db::transaction(async |_| {
            let given = Tenant::pull_pending().await?.expect("the pending tenant");
            assert_eq!(given.id, pending.id);
            let rebuilt = acme
                .run(async {
                    given.drop_database().await?;
                    given.create_database().await
                })
                .await;

            Err::<(), _>(laravel::Error::msg(format!(
                "rolled back after {rebuilt:?}"
            )))
        })
        .await
    })
    .await
    .expect_err("rolled back");
    assert!(
        format!("{rebuilt:#}").contains("handed out since"),
        "{rebuilt:#}"
    );

    // The next customer is given the tenant with nothing the late listener wrote.
    let customer = Tenant::pull_pending()
        .await?
        .expect("the tenant, back in the pool");
    assert_eq!(customer.id, pending.id);
    assert!(customer.run(names()).await?.is_empty());

    Ok(())
}

#[laravel::test(app = retaining_beside_another)]
async fn an_event_sees_a_move_made_in_the_callers_central_transaction(
    app: Application,
) -> laravel::Result<()> {
    if rows() || sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-moved-in-transaction").await?;
    let event = retained("events-moved-in-transaction");

    // Moved in the caller's transaction, the tenant is no longer where the event says, even for
    // work with another connection selected, which reads outside the transaction otherwise.
    let entered = tenancy::central(async {
        laravel::db::transaction(async |_| {
            let mut moved = acme.clone();
            update!(moved {
                database: Some("events_moved_in_transaction".to_owned())
            })
            .await?;
            let entered = laravel::db::using_connection(
                "other",
                event.run(async { create!(Project { name: "Late" }).await.map(drop) }),
            )
            .await;

            Err::<(), _>(laravel::Error::msg(format!("{entered:?}")))
        })
        .await
    })
    .await
    .expect_err("rolled back");
    assert!(
        format!("{entered:#}").contains("its data is at another database now"),
        "{entered:#}"
    );
    assert_eq!(acme.run(names()).await?, ["Seeded"]);

    Ok(())
}

#[laravel::test(app = retaining)]
async fn listeners_entering_tenants_at_once_each_reach_their_own(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-together-acme").await?;
    let globex = tenant("events-together-globex").await?;
    let (for_acme, for_globex) = (
        retained("events-together-acme"),
        retained("events-together-globex"),
    );

    // Each entry checks its tenant's database again. None of them may cast doubt on another's
    // check, or enough at once would fail each other.
    let runs = (0..12).map(|run| {
        let event = if run % 3 == 0 { &for_globex } else { &for_acme };
        event.run(async move {
            create!(Project {
                name: format!("run {run} as {}", tenancy::key().expect("a tenant"))
            })
            .await
            .map(drop)
        })
    });
    for ran in futures_util::future::join_all(runs).await {
        ran?;
    }

    let mine = |names: Vec<String>, key: &str| {
        names
            .iter()
            .filter(|name| name.starts_with("run "))
            .all(|name| name.ends_with(&format!("as {key}")))
            .then_some(names.len())
    };
    // The seeded project and each run's own.
    assert_eq!(
        mine(acme.run(names()).await?, "events-together-acme"),
        Some(9)
    );
    assert_eq!(
        mine(globex.run(names()).await?, "events-together-globex"),
        Some(5)
    );

    Ok(())
}

#[laravel::test(app = retaining)]
async fn a_finished_run_leaves_the_caller_as_it_was(app: Application) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-outer").await?;
    let globex = tenant("events-inner").await?;
    let event = retained("events-inner");

    let (inner, after) = acme
        .run(async {
            let inner = event.run(async { Ok(tenancy::key()) }).await?;
            Ok::<_, laravel::Error>((inner, tenancy::key()))
        })
        .await?;
    assert_eq!(inner.as_deref(), Some("events-inner"));
    assert_eq!(after.as_deref(), Some("events-outer"));
    assert_eq!(globex.run(names()).await?, ["Seeded"]);

    Ok(())
}

/// What a listener for new databases saw while a recipe built one.
static DURING_RECIPE: Mutex<Vec<String>> = Mutex::new(Vec::new());

async fn seed_during_recipe(event: Event<DatabaseCreated>) {
    let ran = event
        .run(async {
            create!(Project { name: "Too soon" }).await?;
            Ok(())
        })
        .await;
    DURING_RECIPE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(format!("{}:{}", outcome(&ran), event.tenant_key()));
}

/// A recipe with nothing to do.
struct Plain;

impl tenancy::provisioning::Provision for Plain {
    const NAME: &'static str = "plain";

    async fn setup(_: &tenancy::provisioning::Setup<'_>) -> laravel::Result<()> {
        Ok(())
    }
}

fn provisioning() -> Application {
    common::create_from(
        common::configure_providing(common::provisioning_provider().provision_with::<Plain>())
            .with_envs([
                ("QUEUE_CONNECTION", "database"),
                ("WORKFLOW_STORE", "database"),
            ])
            .with_events(|events, _| {
                events.listen(seed_during_recipe);
            }),
    )
}

#[laravel::test(app = provisioning)]
async fn a_listener_never_receives_the_recipes_permit(app: Application) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = create!(Tenant {
        slug: "events-recipe",
        name: "Recipe"
    })
    .await?;
    let _ = acme.provision().await?;
    work(&app).await;

    // The recipe's steps run as the tenant before it's ready. A listener told about its database
    // doesn't: setup that must be done before the tenant opens belongs in the recipe.
    let seen = DURING_RECIPE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(seen, ["refused:events-recipe"]);
    assert!(acme.run(names()).await?.is_empty());

    Ok(())
}

/// The pending tenant put in another's place, under its key, by the listener below.
static REPLACEMENT: Mutex<Option<i64>> = Mutex::new(None);

/// When the first pending tenant's database is dropped, deletes another pending tenant and makes
/// a new one under its key, as a sign-up flow cleaning up and restocking might.
async fn replace_another_pending(event: Event<DatabaseDropped>) -> laravel::Result<()> {
    if REPLACEMENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some()
    {
        return Ok(());
    }
    let others = Tenant::query()
        .filter(Tenant::name.eq("Pending"))
        .use_write_connection()
        .get()
        .await?;
    let Some(other) = others
        .into_iter()
        .find(|other| other.slug != event.tenant_key())
    else {
        return Ok(());
    };
    delete_row(other.id).await?;
    let replacement = create!(Tenant {
        slug: other.slug.clone(),
        name: "Pending"
    })
    .await?;
    *REPLACEMENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(replacement.id);

    Ok(())
}

fn replacing_on_drop() -> Application {
    common::create_from(common::configure().with_events(|events, _| {
        events.listen(replace_another_pending);
    }))
}

#[laravel::test(app = replacing_on_drop)]
async fn pending_clear_leaves_a_replacement_under_a_selected_key_alone(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 2")
        .await
        .assert_successful();

    // While the first is cleared away, the second is replaced under its key. The replacement
    // wasn't selected, so it's left alone.
    app.command("tenants:pending-clear --force").await;
    let replacement = REPLACEMENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .expect("a tenant was replaced");
    let kept = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::id.eq(replacement))
            .use_write_connection()
            .first()
            .await
    })
    .await?
    .expect("the replacement is still there");
    assert!(kept.is_pending());

    Ok(())
}

/// Renames the tenant `from`, and gives its old key to the tenant `to`, in one transaction.
async fn hand_key_on(from: i64, key: String, to: i64) -> laravel::Result<()> {
    laravel::db::transaction(async |_| {
        Tenant::query()
            .filter(Tenant::id.eq(from))
            .update()
            .slug(format!("{key}-renamed"))
            .await?;
        Tenant::query()
            .filter(Tenant::id.eq(to))
            .update()
            .slug(key.clone())
            .await?;

        Ok(())
    })
    .await
}

/// A tenant that isn't pending, with a database name of its own so its key can change.
async fn bystander(slug: &str) -> laravel::Result<Tenant> {
    tenancy::central(async {
        create!(Tenant {
            slug: slug,
            name: "Customer",
            database: Some(format!("{}_data", slug.replace('-', "_")))
        })
        .await
    })
    .await
}

async fn by_id(id: i64) -> laravel::Result<Option<Tenant>> {
    tenancy::central(async {
        Tenant::query()
            .filter(Tenant::id.eq(id))
            .use_write_connection()
            .first()
            .await
    })
    .await
}

#[laravel::test(app = create)]
async fn pending_clear_never_deletes_a_tenant_given_the_cleared_tenants_key(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;
    let customer = bystander("events-given-cleared-key").await?;

    // Once the pending tenant is claimed to be cleared, it's renamed and a customer is given
    // its old key.
    let renamed = common::after_claiming(
        &pending.slug,
        hand_key_on(pending.id, pending.slug.clone(), customer.id),
    );
    app.command("tenants:pending-clear").await;
    renamed.await.expect("the rename ran")?;

    // The pending tenant is gone, and the customer who has its key now isn't.
    assert!(by_id(pending.id).await?.is_none());
    let kept = by_id(customer.id)
        .await?
        .expect("the customer is still there");
    assert_eq!(kept.slug, pending.slug);

    Ok(())
}

/// The customer given the key of the pending tenant whose build failed, with the rename's result.
static GIVEN_FAILED_KEY: Mutex<Option<(i64, tokio::sync::oneshot::Receiver<laravel::Result<()>>)>> =
    Mutex::new(None);

/// Fails a pending tenant's build, and has its key given to a customer once it's claimed to be
/// removed.
async fn fail_and_hand_key_on(event: Event<DatabaseCreated>) -> laravel::Result<()> {
    let key = event.tenant_key().to_owned();
    let id: i64 = event
        .tenant_id()
        .parse()
        .map_err(|error: std::num::ParseIntError| laravel::Error::msg(error.to_string()))?;
    let customer = bystander("events-given-failed-key").await?;
    let renamed = common::after_claiming(&key, hand_key_on(id, key.clone(), customer.id));
    *GIVEN_FAILED_KEY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((customer.id, renamed));

    Err(laravel::Error::msg("the listener failed"))
}

fn failing_builds() -> Application {
    common::create_from(common::configure().with_events(|events, _| {
        events.listen(fail_and_hand_key_on);
    }))
}

#[laravel::test(app = failing_builds)]
async fn a_failed_build_never_deletes_a_tenant_given_its_key(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();

    let created = app.command("tenants:pending-create --count 1").await;
    created.assert_exit_code(1);
    // The failed tenant's database is dropped, or, when the customer had its key before the drop
    // checked whose the key is, left as it is: two tenants with one key are never told apart.
    let output = created.error_output();
    assert!(
        output.contains("so it was removed") || output.contains("more than one tenant has the key"),
        "{output}"
    );
    let (customer, renamed) = GIVEN_FAILED_KEY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
        .expect("a build failed");
    renamed.await.expect("the rename ran")?;

    let kept = by_id(customer).await?.expect("the customer is still there");
    assert!(kept.slug.starts_with("pending-"), "{}", kept.slug);
    let pending = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::name.eq("Pending"))
            .use_write_connection()
            .count()
            .await
    })
    .await?;
    assert_eq!(pending, 0);

    Ok(())
}

#[laravel::test(app = create)]
async fn a_pending_tenant_with_a_database_name_that_isnt_valid_can_be_cleared(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let broken = tenancy::central(async {
        create!(Tenant {
            slug: "events-broken-pending",
            name: "Pending",
            database: Some("Not A Name!".to_owned())
        })
        .await
    })
    .await?;

    app.command("tenants:pending-clear")
        .await
        .assert_successful()
        .assert_error_output_contains("nothing was dropped");
    assert!(by_id(broken.id).await?.is_none());
    // The supply fills up again.
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    only_pending().await?;
    // The central database is untouched.
    assert!(names().await?.is_empty());

    Ok(())
}

#[laravel::test(app = retaining)]
async fn a_kept_pool_event_is_refused_at_once_inside_a_central_transaction_of_its_own(
    app: Application,
) -> laravel::Result<()> {
    // SQLite has one writer, so another central transaction can't start while the hand-out is
    // open.
    if rows() || sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-own-transaction-acme").await?;
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;
    let event = retained(&pending.slug);
    let started = std::sync::atomic::AtomicBool::new(false);
    let late = || async {
        started.store(true, std::sync::atomic::Ordering::SeqCst);
        create!(Project { name: "Late" }).await?;
        Ok(())
    };

    // A sign-up hands the tenant out in a transaction. Before it commits, another tenant's work
    // opens a central transaction of its own and runs the kept event there. The event is refused
    // straight away: it doesn't wait for the hand-out it's part of to end.
    let outcome = std::sync::Mutex::new(None);
    let rolled_back = tenancy::central(async {
        laravel::db::transaction(async |_| {
            let given = Tenant::pull_pending().await?.expect("the pending tenant");
            assert_eq!(given.id, pending.id);
            // Boxed, as the nested transactions are deep for a test thread's stack.
            let inner = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                Box::pin(acme.run(async {
                    laravel::db::connection("central")?
                        .transaction(async |_| Box::pin(event.run(late())).await)
                        .await
                })),
            )
            .await;
            *outcome
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(inner);

            Err::<(), _>(laravel::Error::msg("the sign-up failed"))
        })
        .await
    })
    .await;
    let rolled_back = rolled_back.expect_err("rolled back");
    assert!(
        format!("{rolled_back:#}").contains("the sign-up failed"),
        "{rolled_back:#}"
    );
    let inner = outcome
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .expect("the event ran")
        .expect("refused at once, without waiting for the hand-out");
    let error = inner.expect_err("handed out");
    assert!(error.is::<StaleTenantEvent>(), "{error:#}");
    assert!(!started.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(pending.run(names()).await?, ["Seeded"]);

    Ok(())
}

fn retaining_on_one_connection() -> Application {
    common::create_from(retaining_builder().with_envs([
        ("TENANCY_MAX_CONNECTIONS", "1"),
        ("TENANCY_CHECK_INTERVAL", "0"),
    ]))
}

#[laravel::test(app = retaining_on_one_connection)]
async fn a_kept_event_runs_inside_its_tenants_transaction_on_a_one_connection_pool(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-one-connection").await?;
    let event = retained("events-one-connection");

    // The tenant's only pooled connection is held by its own transaction, so the event checks
    // the database is the tenant's on a connection of its own instead of waiting for it.
    let ran = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        // Built inside the tenant's work, as a transaction takes its connection when it's built.
        Box::pin(acme.run(async {
            laravel::db::transaction(async |_| {
                Box::pin(event.run(async { create!(Project { name: "Kept" }).await })).await?;

                Ok(())
            })
            .await
        })),
    )
    .await
    .expect("the event must not wait for its tenant's own transaction");
    ran?;
    assert_eq!(acme.run(names()).await?, ["Seeded", "Kept"]);

    Ok(())
}

#[laravel::test(app = create)]
async fn a_tenant_pulled_in_another_tenants_work_stays_claimed_when_the_callers_transaction_rolls_back(
    app: Application,
) -> laravel::Result<()> {
    // SQLite has one writer, so a claim outside the caller's transaction can't commit while it's
    // open, and nothing is handed out.
    if rows() || sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-pulled-elsewhere").await?;
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;

    // The sign-up runs in acme's work, inside a central transaction that then rolls back. Run as
    // another tenant, the claim isn't part of that transaction: it has committed already.
    let pulled = std::sync::Mutex::new(None);
    let rolled_back = tenancy::central(async {
        laravel::db::transaction(async |_| {
            let given = Box::pin(acme.run(Tenant::pull_pending())).await?;
            *pulled
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = given.map(|given| given.id);

            Err::<(), _>(laravel::Error::msg("the sign-up failed"))
        })
        .await
    })
    .await;
    let rolled_back = rolled_back.expect_err("rolled back");
    assert!(
        format!("{rolled_back:#}").contains("the sign-up failed"),
        "{rolled_back:#}"
    );
    assert_eq!(
        pulled
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        Some(pending.id)
    );
    assert!(
        !by_id(pending.id)
            .await?
            .expect("the claimed tenant")
            .is_pending()
    );
    assert!(Tenant::pull_pending().await?.is_none());

    Ok(())
}

/// Fails once a pending tenant's row is deleted, as an application's own listener might.
async fn refuse_pending_deletion(
    event: Event<laravel::model::Deleted<Tenant>>,
) -> laravel::Result<()> {
    if event.model.slug.starts_with("pending-") {
        return Err(laravel::Error::msg("the deletion listener failed"));
    }

    Ok(())
}

fn failing_deletions() -> Application {
    common::create_from(common::configure().with_events(|events, _| {
        events.listen(dropped).listen(refuse_pending_deletion);
    }))
}

#[laravel::test(app = failing_deletions)]
async fn pending_clear_drops_the_database_even_when_a_deletion_listener_fails(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;

    // The row is deleted and committed before the listener fails, so the database goes too:
    // nothing would find it again to drop it later.
    app.command("tenants:pending-clear")
        .await
        .assert_error_output_contains("a listener of its deletion failed");
    assert!(by_id(pending.id).await?.is_none());
    assert_eq!(
        seen(&pending.slug).last(),
        Some(&format!("dropped:{}:{}:None", pending.slug, pending.id))
    );

    Ok(())
}

/// Fails once a pending tenant's database is dropped, as an application's own listener might.
async fn refuse_pending_drop(event: Event<DatabaseDropped>) -> laravel::Result<()> {
    if event.tenant_key().starts_with("pending-") {
        return Err(laravel::Error::msg("the drop listener failed"));
    }

    Ok(())
}

fn failing_drops() -> Application {
    common::create_from(common::configure().with_events(|events, _| {
        events.listen(dropped).listen(refuse_pending_drop);
    }))
}

#[laravel::test(app = failing_drops)]
async fn pending_clear_says_the_database_went_when_only_a_drop_listener_fails(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;

    // The database is dropped before the listener fails, so the report says so rather than
    // that it's still there.
    app.command("tenants:pending-clear")
        .await
        .assert_error_output_contains(
            "was deleted with its database, but a listener of `DatabaseDropped` failed",
        );
    assert!(by_id(pending.id).await?.is_none());
    assert_eq!(
        seen(&pending.slug).last(),
        Some(&format!("dropped:{}:{}:None", pending.slug, pending.id))
    );

    Ok(())
}

#[laravel::test(app = beside_another)]
async fn a_customer_write_registered_on_the_claiming_transaction_waits_for_its_commit(
    app: Application,
) -> laravel::Result<()> {
    // SQLite has one writer, so the other connection's transaction can't run beside it.
    if rows() || sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;

    // The sign-up claims the tenant, and registers the customer's first write on the claiming
    // central transaction, from inside a transaction on another connection that commits first.
    // The central transaction then rolls back, so the write never happens.
    let rolled_back = tenancy::central(async {
        laravel::db::transaction(async |central| {
            let given = Tenant::pull_pending().await?.expect("the pending tenant");
            laravel::db::connection("other")?
                .transaction(async |_| {
                    let given = given.clone();
                    central
                        .after_commit(move || async move {
                            given
                                .run(async { create!(Project { name: "Mine" }).await })
                                .await
                                .map(drop)
                        })
                        .await
                })
                .await?;

            Err::<(), _>(laravel::Error::msg("the sign-up failed"))
        })
        .await
    })
    .await;
    let rolled_back = rolled_back.expect_err("rolled back");
    assert!(
        format!("{rolled_back:#}").contains("the sign-up failed"),
        "{rolled_back:#}"
    );

    // The next customer is given the tenant with nothing of the first one's.
    let customer = Tenant::pull_pending()
        .await?
        .expect("the tenant, back in the pool");
    assert_eq!(customer.id, pending.id);
    assert_eq!(customer.run(names()).await?, ["Seeded"]);

    Ok(())
}

/// Refuses a pending tenant's deletion where it's dispatched, with the error its own transaction
/// on another connection returns once that one has committed.
async fn veto_pending_deletion(
    event: Event<laravel::model::Deleted<Tenant>>,
) -> laravel::Result<()> {
    if !event.model.slug.starts_with("pending-") {
        return Ok(());
    }
    laravel::db::connection("other")?
        .transaction(async |tx| {
            tx.after_commit(|| async { Err(laravel::Error::msg("the deletion was vetoed")) })
                .await
        })
        .await
}

fn vetoing_deletions() -> Application {
    common::create_from(with_another_connection(common::configure().with_events(
        |events, _| {
            events
                .listen(created)
                .listen(dropped)
                .listen_at_dispatch(veto_pending_deletion);
        },
    )))
}

#[laravel::test(app = vetoing_deletions)]
async fn pending_clear_keeps_the_database_when_the_deletion_rolls_back(
    app: Application,
) -> laravel::Result<()> {
    // SQLite has one writer, so the listener's own transaction can't run beside the cleanup's.
    if rows() || sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;

    // The listener's error rolls the deletion back, though it's an `AfterCommitError` from its
    // own transaction. The tenant is still pending, so its database stays.
    app.command("tenants:pending-clear")
        .await
        .assert_error_output_contains("an after-commit callback failed");
    let kept = by_id(pending.id).await?.expect("the row is still there");
    assert!(kept.is_pending());
    assert_eq!(kept.run(names()).await?, ["Seeded"]);
    assert!(
        !seen(&pending.slug)
            .iter()
            .any(|line| line.starts_with("dropped")),
    );

    Ok(())
}

#[laravel::test(app = create)]
async fn a_pending_tenant_moved_while_a_signup_checks_it_is_not_handed_out(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;

    // Once the sign-up has listed the tenant, its database is moved. The tenant it checked isn't
    // the tenant there now, so the sign-up isn't given it.
    let id = pending.id;
    common::after_listing(&pending.slug, async move {
        Tenant::query()
            .filter(Tenant::id.eq(id))
            .update()
            .database(Some("events_moved_pending".to_owned()))
            .await
            .map(drop)
    });
    assert!(Tenant::pull_pending().await?.is_none());
    assert!(by_id(pending.id).await?.expect("the tenant").is_pending());

    Ok(())
}

#[laravel::test(app = create)]
async fn a_second_signup_in_the_same_work_skips_a_tenant_being_handed_out(
    app: Application,
) -> laravel::Result<()> {
    // SQLite has one writer, so another tenant's work can't claim while the hand-out is open.
    if rows() || sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-second-signup").await?;
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;

    // The sign-up claims the only pending tenant, and before it commits, the same work asks for
    // another from acme's work, which can't see the claim. It's given none, rather than waiting
    // for the claim that holds the tenant's row.
    let given = tenancy::central(async {
        laravel::db::transaction(async |_| {
            let given = Tenant::pull_pending().await?.expect("the pending tenant");
            let second = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                Box::pin(acme.run(Tenant::pull_pending())),
            )
            .await
            .expect("the second sign-up must not wait for the first");
            assert!(second?.is_none());

            Ok(given)
        })
        .await
    })
    .await?;
    assert_eq!(given.id, pending.id);
    assert!(!by_id(pending.id).await?.expect("the tenant").is_pending());

    Ok(())
}

#[laravel::test(app = create)]
async fn a_customer_write_registered_on_the_claiming_savepoint_goes_with_it(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;

    // The sign-up claims the tenant in a savepoint and registers the customer's first write on
    // it. The savepoint rolls back, and the transaction around it carries on and commits: the
    // write goes with the savepoint.
    tenancy::central(async {
        laravel::db::transaction(async |_| {
            let step = laravel::db::transaction(async |claiming| {
                let given = Tenant::pull_pending().await?.expect("the pending tenant");
                claiming
                    .after_commit(move || async move {
                        given
                            .run(async { create!(Project { name: "Mine" }).await })
                            .await
                            .map(drop)
                    })
                    .await?;

                Err::<(), _>(laravel::Error::msg("the sign-up step failed"))
            })
            .await;
            assert!(step.is_err());

            Ok(())
        })
        .await
    })
    .await?;

    let customer = Tenant::pull_pending()
        .await?
        .expect("the tenant, back in the pool");
    assert_eq!(customer.id, pending.id);
    assert_eq!(customer.run(names()).await?, ["Seeded"]);

    Ok(())
}

#[laravel::test(app = retaining)]
async fn a_tenant_given_another_tenants_database_since_a_transaction_began_never_reaches_it(
    app: Application,
) -> laravel::Result<()> {
    // SQLite has one writer, so another connection can't commit while the transaction is open.
    if rows() || sqlite() || schema() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    tenant("events-snapshot").await?;
    let event = retained("events-snapshot");

    // The transaction reads the tenants first, as MySQL's snapshot is taken then. Other work,
    // outside the transaction, then commits a tenant given acme's database. Inside the
    // transaction, the snapshot may leave that tenant out, but the database's record of whose it
    // is still keeps it out. The owner's kept event sees only its own data, if it runs.
    let outside = laravel::context::Context::current().expect("a context");
    let (owner, twin) = tenancy::central(async {
        laravel::db::transaction(async |_| {
            Tenant::query().count().await?;
            let twin = tokio::spawn(outside.clone().scope(tenancy::central(async {
                create!(Tenant {
                    slug: "events-snapshot-twin",
                    name: "Twin",
                    database: Some("tenant_events-snapshot".to_owned())
                })
                .await
            })))
            .await
            .expect("no panic")?;
            let owner = Box::pin(event.run(async { names().await })).await;
            let reached = Box::pin(twin.try_run(names())).await;

            Ok((owner, reached))
        })
        .await
    })
    .await?;
    let refused = twin.expect_err("the database isn't the twin's");
    assert!(
        format!("{refused:#}").contains("events-snapshot"),
        "{refused:#}"
    );
    if let Ok(names) = owner {
        assert_eq!(names, ["Seeded"]);
    }

    Ok(())
}

fn retaining_on_one_central_connection() -> Application {
    common::create_from(retaining_builder().with_envs([("DB_MAX_CONNECTIONS", "1")]))
}

#[laravel::test(app = retaining_on_one_central_connection)]
async fn a_kept_event_runs_inside_a_central_transaction_opened_in_tenant_work_on_one_connection(
    app: Application,
) -> laravel::Result<()> {
    if rows() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-one-central").await?;
    let globex = tenant("events-one-central-globex").await?;
    let event = retained("events-one-central");

    // Globex's work opens a central transaction, which holds the only central connection, and
    // runs acme's kept event in it. The event's checks read in that transaction.
    let ran = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        Box::pin(globex.run(async {
            laravel::db::connection("central")?
                .transaction(async |_| {
                    Box::pin(event.run(async { create!(Project { name: "Kept" }).await })).await
                })
                .await
                .map(drop)
        })),
    )
    .await
    .expect("the event must not wait for the transaction's own connection");
    ran?;
    assert_eq!(acme.run(names()).await?, ["Seeded", "Kept"]);
    assert!(globex.run(names()).await?.iter().all(|name| name != "Kept"));

    Ok(())
}

#[laravel::test(app = retaining)]
async fn a_signup_in_other_work_passes_over_a_pending_tenant_its_caller_checked(
    app: Application,
) -> laravel::Result<()> {
    // SQLite has one writer, so a claim outside the caller's transaction can't start while it's
    // open.
    if rows() || sqlite() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("events-checked-acme").await?;
    app.command("tenants:pending-create --count 1")
        .await
        .assert_successful();
    let pending = only_pending().await?;
    let event = retained(&pending.slug);

    // A central transaction runs the pending tenant's kept event, whose checks read its row in
    // that transaction. A sign-up in acme's work then claims on a connection of its own, while
    // the transaction is still open. It passes the tenant over instead of waiting for the
    // transaction that's waiting for it.
    let pulled = tenancy::central(async {
        laravel::db::transaction(async |_| {
            Box::pin(event.run(async { create!(Project { name: "Kept" }).await })).await?;
            let pulled = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                Box::pin(acme.run(Tenant::pull_pending())),
            )
            .await
            .expect("the sign-up must not wait for its caller's transaction")?;

            Ok(pulled.map(|tenant| tenant.id))
        })
        .await
    })
    .await?;
    assert_eq!(pulled, None);
    assert_eq!(pending.run(names()).await?, ["Seeded", "Kept"]);
    assert_eq!(
        Tenant::pull_pending().await?.map(|tenant| tenant.id),
        Some(pending.id)
    );

    Ok(())
}

#[laravel::test]
async fn a_busy_target_refuses_migration_build_fresh_and_drop_but_other_tenants_progress()
-> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let app = common::create_from(common::configure_providing(
        common::provider().coordinate_migrations(directory.path()),
    ));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "kept" }).await })
            .await?;
        let name = tenancy::testing::storage_name(&acme).await?;
        let lock = std::fs::File::options()
            .append(true)
            .open(directory.path().join(format!("{name}.lock")))?;
        lock.try_lock()?;
        assert!(
            acme.migrate()
                .await
                .unwrap_err()
                .is::<tenancy::MigrationBusy>()
        );
        assert!(
            acme.create_database()
                .await
                .unwrap_err()
                .is::<tenancy::MigrationBusy>()
        );
        assert!(
            acme.drop_database()
                .await
                .unwrap_err()
                .is::<tenancy::MigrationBusy>()
        );
        app.command("tenants:migrate-fresh --tenant acme --force")
            .await
            .assert_failed();
        let globex = tenant("globex").await?;
        globex.migrate().await?;
        drop(lock);
        assert_eq!(acme.migrate().await?, 0);
        assert!(acme.run(names()).await?.contains(&"kept".to_owned()));
        app.command("tenants:migrate-fresh --tenant acme --force")
            .await
            .assert_successful();
        assert!(!acme.run(names()).await?.contains(&"kept".to_owned()));
        Ok(())
    })
    .await
}

laravel::db::migrations!(fn counter = "tests/database/coordinated");

fn coordinated(directory: &std::path::Path, namespace: &str) -> Application {
    let mut migrations = common::test_tenant_migrations();
    migrations.add(counter());
    common::configure_providing(
        common::provider()
            .coordinate_migrations(directory)
            .migrations(migrations),
    )
    .with_env("TENANCY_TEST_NAMESPACE", namespace)
    .with_env(
        "DATABASE_URL",
        format!("sqlite://{}/central.sqlite?mode=rwc", directory.display()),
    )
    .create()
}

async fn migration_worker() -> laravel::Result<()> {
    let directory = std::path::PathBuf::from(std::env::var("TENANCY_COUNTER_BARRIER")?);
    let app = coordinated(&directory, &std::env::var("TENANCY_TEST_NAMESPACE")?);
    app.scope(async || {
        if directory.join("held").exists() {
            let tenant = Tenant::query().first_or_fail().await?;
            assert!(tenant.try_run(names()).await.is_err());
            assert!(tenant.migrate().await.is_err());
            app.command("tenants:prune").await.assert_successful();
            let hold = tenant.hold("export").await?;
            assert!(hold.export(names).await?.is_empty());
            return Ok(());
        }
        app.command("tenants:migrate --force")
            .await
            .assert_successful();
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_cli_migration_excludes_direct_work_in_another_process() -> laravel::Result<()> {
    // The child runs only the worker half against the parent's disposable installation.
    if std::env::var_os("TENANCY_COUNTER_BARRIER").is_some() {
        return migration_worker().await;
    }
    if std::env::var_os("TENANCY_TEST_SERVER").is_some() {
        return Ok(());
    }
    let directory = tempfile::tempdir()?;
    let path = directory.path();
    let owner = common::configure_providing(common::bare_provider().coordinate_migrations(path))
        .with_env(
            "DATABASE_URL",
            format!("sqlite://{}/central.sqlite?mode=rwc", path.display()),
        )
        .create();
    let (namespace, acme) = owner
        .scope(async || {
            owner.command("migrate --force").await.assert_successful();
            Ok::<_, laravel::Error>((tenancy::testing::namespace().await?, tenant("acme").await?))
        })
        .await?;
    let app = coordinated(path, &namespace);
    app.scope(async || {
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args([
                "a_cli_migration_excludes_direct_work_in_another_process",
                "--exact",
                "--nocapture",
            ])
            .env("TENANCY_COUNTER_BARRIER", path)
            .env("TENANCY_TEST_NAMESPACE", &namespace)
            .spawn()?;
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            while !path.join("entered").exists() {
                assert!(child.try_wait().unwrap().is_none());
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await?;
        let result = acme.migrate().await;
        let held = acme.hold("export").await;
        std::fs::write(path.join("release"), "")?;
        assert!(child.wait()?.success());
        assert!(result.unwrap_err().is::<tenancy::MigrationBusy>());
        assert!(held.unwrap_err().is::<tenancy::MigrationBusy>());
        assert_eq!(acme.migrate().await?, 0);
        acme.run(async {
            assert_eq!(laravel::db::table("settings").count().await?, 2);
            assert_eq!(laravel::db::table("migrations").count().await?, 6);
            Ok::<_, laravel::Error>(())
        })
        .await?;
        let hold = acme.hold("export").await?;
        std::fs::write(path.join("held"), "")?;
        assert!(
            std::process::Command::new(std::env::current_exe()?)
                .args([
                    "a_cli_migration_excludes_direct_work_in_another_process",
                    "--exact",
                    "--nocapture"
                ])
                .env("TENANCY_COUNTER_BARRIER", path)
                .env("TENANCY_TEST_NAMESPACE", namespace)
                .status()?
                .success()
        );
        hold.resume().await?;
        assert!(acme.run(names()).await?.is_empty());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn coordinated_work_accepts_a_pending_tenant_only_until_handout() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let app = common::create_from(common::configure_providing(
        common::provider().coordinate_migrations(directory.path()),
    ));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let pending = Tenant::create_pending().await?;
        pending.create_database().await?;
        assert_eq!(pending.migrate().await?, 0);
        let name = tenancy::testing::storage_name(&pending).await?;
        let lock = std::fs::File::open(directory.path().join(format!("{name}.lock")))?;
        lock.try_lock()?;
        assert!(Tenant::pull_pending().await?.is_none());
        app.command("tenants:pending-clear --force")
            .await
            .assert_failed();
        drop(lock);
        let claimed = Tenant::pull_pending().await?.expect("a built tenant");
        assert_eq!(claimed.id, pending.id);
        claimed
            .run(async { create!(Project { name: "kept" }).await })
            .await?;
        assert!(pending.migrate().await.is_err());
        assert!(pending.drop_database().await.is_err());
        assert_eq!(claimed.run(names()).await?, ["kept"]);
        Ok(())
    })
    .await
}

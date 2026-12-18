//! The events the package dispatches about tenants' databases and maintenance.

mod common;

use std::sync::Mutex;

use common::{Project, RecordTenant, Tenant, names, tenant};
use laravel::event::Event;
use laravel::model::create;
use tenancy::events::{
    DatabaseCreated, DatabaseDropped, DatabaseMigrated, MaintenanceModeDisabled,
    MaintenanceModeEnabled,
};
use tenancy::testing::prelude::*;
use tenancy::{HasPending as _, MaintenanceMode as _};

/// What the listeners saw, as `what:slug:id:tenant-the-listener-ran-as`. Tests in this file run at
/// once, so each uses slugs of its own and reads only its own lines.
static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn saw(what: &str, tenant: &Tenant) {
    SEEN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(format!(
            "{what}:{}:{}:{:?}",
            tenant.slug,
            tenant.id,
            tenancy::key()
        ));
}

/// The lines about the tenant `slug`, in the order they were seen.
fn seen(slug: &str) -> Vec<String> {
    SEEN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|line| line.split(':').nth(1) == Some(slug))
        .cloned()
        .collect()
}

async fn created(event: Event<DatabaseCreated<Tenant>>) -> laravel::Result<()> {
    saw("created", &event.tenant);
    if event.tenant.slug == "events-refused" {
        return Err(laravel::Error::msg("the listener refused"));
    }
    // A new database is migrated by now, so a listener can seed it.
    event
        .tenant
        .run(async { create!(Project { name: "Seeded" }).await })
        .await?;

    Ok(())
}

async fn migrated(event: Event<DatabaseMigrated<Tenant>>) {
    saw(&format!("migrated{}", event.migrations), &event.tenant);
}

async fn dropped(event: Event<DatabaseDropped<Tenant>>) {
    saw("dropped", &event.tenant);
}

// Each says whether the tenant it carries is down, which must match the event.
async fn down(event: Event<MaintenanceModeEnabled<Tenant>>) {
    let state = if event.tenant.is_down_for_maintenance() {
        "down"
    } else {
        "up?"
    };
    saw(state, &event.tenant);
}

async fn up(event: Event<MaintenanceModeDisabled<Tenant>>) {
    let state = if event.tenant.is_down_for_maintenance() {
        "down?"
    } else {
        "up"
    };
    saw(state, &event.tenant);
}

fn create() -> Application {
    common::create_from(common::configure().with_events(|events, _| {
        events
            .listen(created)
            .listen(migrated)
            .listen(dropped)
            .listen(down)
            .listen(up);
    }))
}

/// What a listener does for a tenant made while a replica is behind: keeps a setting, and
/// dispatches a job that runs as the tenant.
async fn set_up_behind_a_replica(event: Event<DatabaseCreated<Tenant>>) -> laravel::Result<()> {
    if event.tenant.slug != "events-replica" {
        return Ok(());
    }
    event.tenant.settings().put("plan", "basic").await?;
    event
        .tenant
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
async fn discovered(event: Event<DatabaseCreated<Tenant>>) {
    DISCOVERED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(event.tenant.slug.clone());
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
async fn signed_up_then_failed(event: Event<DatabaseCreated<Tenant>>) -> laravel::Result<()> {
    if event.tenant.is_pending() {
        let given = Tenant::pull_pending()
            .await?
            .expect("the tenant just built");
        assert_eq!(given.id, event.tenant.id);
    }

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

//! Tenants that share the central database's tables, with `TENANCY_ISOLATION=rows`.
//!
//! These need PostgreSQL, and a role that row-level security applies to. They run when
//! `TENANCY_TEST_ROWS_SERVER` holds that server's URL with an ordinary role, such as
//! `postgres://app:password@127.0.0.1:5432`, and do nothing otherwise.

#[path = "common/sweep.rs"]
mod sweep;

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU32, Ordering};

use futures_util::FutureExt;
use laravel::db;
use laravel::model::{create, model};
use laravel::queue::{Queueable, job};
use laravel::routing::{Params, Router};
use laravel::time::Timestamp;
use tenancy::http::{IdentifyTenantByPath, RequireTenant};
use tenancy::queue::TenantAware;
use tenancy::testing::prelude::*;
use tenancy::{TenancyServiceProvider, Tenantable};

laravel::db::migrations!(fn rows_migrations = "tests/database/rows");
laravel::db::migrations!(fn spanning_unique = "tests/database/rows_spanning_unique");
laravel::db::migrations!(fn crossing_key = "tests/database/rows_crossing_key");
laravel::db::migrations!(fn self_key = "tests/database/rows_self_key");
laravel::db::migrations!(fn child_first = "tests/database/rows_child_first");
laravel::db::migrations!(fn natural_key = "tests/database/rows_natural_key");

#[model(connection = "central", route_key = "slug")]
pub struct Tenant {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Tenantable for Tenant {}

/// A tenant named `Down` is down for maintenance.
impl tenancy::MaintenanceMode for Tenant {
    fn is_down_for_maintenance(&self) -> bool {
        self.name == "Down"
    }

    async fn put_down_for_maintenance(&mut self) -> laravel::Result<()> {
        laravel::model::update!(self { name: "Down" }).await
    }

    async fn bring_up_from_maintenance(&mut self) -> laravel::Result<()> {
        let slug = self.slug.clone();
        laravel::model::update!(self { name: slug }).await
    }
}

/// A tenant named `Pending` waits in the pool for a sign-up.
impl tenancy::HasPending for Tenant {
    fn is_pending(&self) -> bool {
        self.name == "Pending"
    }

    async fn claim_pending(&mut self) -> laravel::Result<bool> {
        let claimed = Tenant::query()
            .filter(Tenant::id.eq(self.id))
            .filter(Tenant::name.eq("Pending"))
            .update()
            .name("Claimed")
            .await?;
        self.name = "Claimed".to_owned();

        Ok(claimed == 1)
    }

    async fn only_pending() -> laravel::Result<Vec<Self>> {
        Tenant::query()
            .filter(Tenant::name.eq("Pending"))
            .use_write_connection()
            .get()
            .await
    }

    async fn create_pending() -> laravel::Result<Self> {
        static PENDING: AtomicU32 = AtomicU32::new(0);
        let slug = format!("pending-{}", PENDING.fetch_add(1, Ordering::Relaxed));

        create!(Tenant {
            slug: slug,
            name: "Pending"
        })
        .await
    }
}

/// Writes a project as each tenant handed out from the pool, from its ready event.
async fn welcome(
    event: laravel::event::Event<tenancy::events::TenantReady>,
) -> laravel::Result<()> {
    event
        .run(async { create!(Project { name: "Welcomed" }).await.map(drop) })
        .await
}

#[laravel::test]
async fn a_tenant_handed_out_on_shared_tables_is_welcomed_in_its_own_rows() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = configure_providing(
        &server,
        "sync",
        rows_migrations(),
        TenancyServiceProvider::<Tenant>::new().pending_tenants(),
    )
    .with_events(|events, _| {
        events.listen(welcome);
    })
    .create();

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let globex = tenant("globex").await?;
        app.command("tenants:pending-create --count 1")
            .await
            .assert_successful();

        let given = <Tenant as tenancy::TenantOperations>::pull_pending()
            .await?
            .expect("the pending tenant");
        app.command("tenants:dispatch-events")
            .await
            .assert_successful();

        assert_eq!(given.run(names()).await?, ["Welcomed"]);
        assert!(globex.run(names()).await?.is_empty());

        Ok(())
    })
    .await
}

/// A model with no `tenant_id` field: PostgreSQL fills the column in, and filters by it.
#[model]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Queueable)]
pub struct Record;

#[job]
impl Record {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        create!(Project { name: "From a job" }).await?;

        Ok(())
    }
}

/// An application on `server`, with a central database of its own.
fn application(server: &str, queue: &'static str) -> Application {
    configure(server, queue).create()
}

fn configure(server: &str, queue: &'static str) -> laravel::foundation::ApplicationBuilder {
    configure_with(server, queue, rows_migrations())
}

fn configure_with(
    server: &str,
    queue: &'static str,
    migrations: laravel::db::Migrations,
) -> laravel::foundation::ApplicationBuilder {
    configure_providing(
        server,
        queue,
        migrations,
        TenancyServiceProvider::<Tenant>::new(),
    )
}

/// As [`configure_with`], with the package's provider set up another way.
fn configure_providing<T: Tenantable>(
    server: &str,
    queue: &'static str,
    migrations: laravel::db::Migrations,
    provider: TenancyServiceProvider<T>,
) -> laravel::foundation::ApplicationBuilder {
    static TESTS: AtomicU32 = AtomicU32::new(0);

    sweep::central_databases(server, "tenancy_rows");
    let name = format!(
        "tenancy_rows_{}_{}",
        std::process::id(),
        TESTS.fetch_add(1, Ordering::Relaxed)
    );

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "central"),
            ("QUEUE_CONNECTION", queue),
            ("CACHE_STORE", "memory"),
            ("TENANCY_ISOLATION", "rows"),
        ])
        .with_env(
            "DATABASE_URL",
            format!("{}/{name}", server.trim_end_matches('/')),
        )
        .with_migrations(migrations)
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.middleware(RequireTenant).group(|route| {
                    route.get("/projects", async || -> laravel::Result<String> {
                        Ok(names().await?.join(","))
                    });
                });
            });
        })
        .with_providers(move |providers| {
            providers.add(provider);
        })
}

/// The server to test on, with an ordinary role.
fn server() -> Option<String> {
    std::env::var("TENANCY_TEST_ROWS_SERVER").ok()
}

async fn tenant(slug: &str) -> laravel::Result<Tenant> {
    let tenant = create!(Tenant {
        slug: slug,
        name: slug
    })
    .await?;
    tenant.create_database().await?;

    Ok(tenant)
}

async fn names() -> laravel::Result<Vec<String>> {
    Ok(Project::query()
        .order_by(Project::id)
        .get()
        .await?
        .into_iter()
        .map(|project| project.name)
        .collect())
}

/// Runs `sql` on the caller's connection, and returns how many rows it changed.
async fn execute(sql: &'static str) -> laravel::Result<u64> {
    db::manager()
        .default_connection()?
        .query(sql)
        .statement()
        .await
        .map(|done| done.rows_affected())
}

#[laravel::test]
async fn tenants_share_tables_and_see_only_their_own_rows() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = application(&server, "sync");

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;

        assert_eq!(acme.run(names()).await?, ["Rocket"]);
        assert_eq!(globex.run(names()).await?, ["Reactor"]);
        app.get("/projects")
            .for_tenant(&acme)
            .await
            .assert_ok()
            .assert_see("Rocket")
            .assert_dont_see("Reactor");

        // With no tenant there's nothing to see, and nothing can be added: a query that strays
        // from its tenant finds no rows, instead of every tenant's.
        assert!(names().await?.is_empty());
        assert!(create!(Project { name: "Nobody's" }).await.is_err());
        assert_eq!(execute("delete from projects").await?, 0);

        // Reading across tenants is deliberate: a connection whose role bypasses row-level
        // security, used by name.
        if let Ok(superuser) = std::env::var("TENANCY_TEST_SERVER") {
            let database = db::manager()
                .default_connection()?
                .query("select current_database()")
                .select()
                .await?;
            let database: String = database.first().expect("a row").try_get(0)?;
            db::manager().add_connection(
                "reports",
                laravel::config::database::ConnectionConfig::new(format!(
                    "{}/{database}",
                    superuser.trim_end_matches('/')
                )),
            );

            assert_eq!(
                db::using_connection("reports", names()).await?,
                ["Rocket", "Reactor"]
            );
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn tenants_share_the_tables_of_a_central_schema() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = configure(&server, "sync")
        .with_env("TENANCY_CENTRAL_SCHEMA", "central")
        .create();

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;

        // The shared tables are in the central schema, and so is each tenant's connection.
        let schema = acme
            .run(async {
                let rows = db::manager()
                    .default_connection()?
                    .query("select current_schema()")
                    .select()
                    .await?;

                rows.first().expect("a row").try_get::<String>(0)
            })
            .await?;
        assert_eq!(schema, "central");
        assert_eq!(acme.run(names()).await?, ["Rocket"]);
        assert_eq!(globex.run(names()).await?, ["Reactor"]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenant_cant_touch_or_forge_another_tenants_rows() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = application(&server, "sync");

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;

        let (updated, deleted, forged, moved) = acme
            .run(async {
                create!(Project { name: "Rocket" }).await?;

                Ok::<_, laravel::Error>((
                    execute("update projects set name = 'Stolen'").await?,
                    execute("delete from projects where name = 'Reactor'").await?,
                    execute(
                        "insert into projects (name, tenant_id, created_at, updated_at) \
                         values ('Planted', 'globex', now(), now())",
                    )
                    .await,
                    execute("update projects set tenant_id = 'globex'").await,
                ))
            })
            .await?;

        // Statements with no `where` reached only `acme`'s one row.
        assert_eq!(updated, 1);
        assert_eq!(deleted, 0);
        assert!(forged.is_err());
        assert!(moved.is_err());
        assert_eq!(globex.run(names()).await?, ["Reactor"]);
        assert_eq!(acme.run(names()).await?, ["Stolen"]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn tenants_interleaved_on_one_task_see_their_own_rows() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = application(&server, "sync");

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        async fn work(slug: &str) -> laravel::Result<()> {
            for round in 0..20 {
                create!(Project {
                    name: format!("{slug}-{round}")
                })
                .await?;
                tokio::task::yield_now().await;
                assert!(names().await?.iter().all(|name| name.starts_with(slug)));
            }

            Ok(())
        }

        let (first, second) = tokio::join!(acme.run(work("acme")), globex.run(work("globex")));
        first?;
        second?;

        assert_eq!(acme.run(names()).await?.len(), 20);
        assert_eq!(globex.run(names()).await?.len(), 20);
        // With no tenant, there's nothing to see.
        assert!(names().await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn dropping_a_tenant_deletes_its_rows_and_no_others() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = application(&server, "sync");

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;

        // Rows that refer to each other, in tables that can't be emptied in just any order.
        for tenant in [&acme, &globex] {
            tenant
                .run(async {
                    execute(
                        "insert into assignments (project_id, title) \
                         select id, 'Build' from projects",
                    )
                    .await?;
                    execute("insert into zz_notes (assignment_id) select id from assignments").await
                })
                .await?;
        }

        acme.drop_database().await?;

        // Every one of the dropped tenant's rows is gone, from every table.
        assert!(acme.run(names()).await?.is_empty());
        assert_eq!(acme.run(execute("delete from assignments")).await?, 0);
        assert_eq!(acme.run(execute("delete from zz_notes")).await?, 0);

        assert_eq!(globex.run(names()).await?, ["Reactor"]);
        // `globex` still has its note, and it's the only one left in the table.
        assert_eq!(globex.run(execute("delete from zz_notes")).await?, 1);
        assert_eq!(execute("delete from zz_notes").await?, 0);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_worker_runs_a_job_on_its_tenants_rows() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = application(&server, "database");

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        acme.run(async { Record.dispatch().await.map(drop) })
            .await?;
        app.command("queue:work --stop-when-empty").await;

        assert_eq!(acme.run(names()).await?, ["From a job"]);
        assert!(globex.run(names()).await?.is_empty());

        Ok(())
    })
    .await
}

/// Row-level security doesn't apply to a superuser, so with one, every tenant would see every
/// row. Runs when `TENANCY_TEST_SERVER` also holds the server's URL with a superuser.
#[laravel::test]
async fn a_role_that_bypasses_row_level_security_is_refused() -> laravel::Result<()> {
    let (Some(_), Ok(superuser)) = (server(), std::env::var("TENANCY_TEST_SERVER")) else {
        return Ok(());
    };
    let app = application(&superuser, "sync");

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = create!(Tenant {
            slug: "acme",
            name: "Acme"
        })
        .await?;

        assert!(acme.create_database().await.is_err());
        let ran = AssertUnwindSafe(acme.run(names())).catch_unwind().await;
        assert!(ran.is_err());
        app.get("/projects")
            .for_tenant(&acme)
            .await
            .assert_status(500);

        Ok(())
    })
    .await
}

/// With `refresh_database`, a test runs on a numbered copy of the central database, and tenants
/// that share the central database have to share the copy.
#[laravel::test]
async fn tenants_share_a_refreshed_test_database() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = configure(&server, "sync").refresh_database().create();

    app.scope(async || {
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;

        assert_eq!(acme.run(names()).await?, ["Rocket"]);
        assert_eq!(globex.run(names()).await?, ["Reactor"]);
        app.get("/projects")
            .for_tenant(&acme)
            .await
            .assert_ok()
            .assert_see("Rocket")
            .assert_dont_see("Reactor");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_value_is_unique_within_a_tenant_and_not_across_them() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = application(&server, "sync");

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let add = || execute("insert into users (email) values ('sam@example.com')");

        assert_eq!(acme.run(add()).await?, 1);
        // Another tenant may have the same email, and isn't told that someone else does.
        assert_eq!(globex.run(add()).await?, 1);
        assert!(acme.run(add()).await.is_err());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_row_cant_refer_to_another_tenants_row() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = application(&server, "sync");

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let theirs = globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;
        let ours = acme
            .run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        assert_eq!((theirs.id, ours.id), (1, 2));

        // PostgreSQL checks a foreign key without row-level security, so only the tenant in the
        // key itself keeps `acme` from pointing at `globex`'s project.
        let crossed = acme
            .run(execute(
                "insert into assignments (project_id, title) values (1, 'Theirs')",
            ))
            .await;
        let own = acme
            .run(execute(
                "insert into assignments (project_id, title) values (2, 'Ours')",
            ))
            .await;

        assert!(crossed.is_err());
        assert_eq!(own?, 1);

        // A key that's set to null when its row is deleted keeps the row's tenant.
        let kept = acme
            .run(async {
                execute("insert into comments (assignment_id) select id from assignments").await?;
                execute("delete from assignments").await?;
                execute("update comments set assignment_id = null where assignment_id is null")
                    .await
            })
            .await?;
        assert_eq!(kept, 1);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_unique_index_or_foreign_key_that_spans_tenants_is_refused() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };

    for (migrations, expected) in [
        (spanning_unique(), "tenancy::rows::unique"),
        (crossing_key(), "tenancy::rows::foreign("),
        // A table that refers to itself.
        (self_key(), "tenancy::rows::foreign("),
        // The table that refers, given to tenants before the one it refers to.
        (child_first(), "tenancy::rows::foreign("),
        // A primary key whose values the application chooses.
        (natural_key(), "tenancy::rows::unique"),
    ] {
        let app = configure_with(&server, "sync", migrations).create();

        app.scope(async || {
            app.command("migrate --force")
                .await
                .assert_failed()
                .assert_error_output_contains(expected);
        })
        .await;
    }

    Ok(())
}

/// A central record that would be copied into tenants' shared tables.
#[model(connection = "central", table = "accounts")]
pub struct Account {
    pub id: i64,
    pub name: String,
}

/// A tenant's copy of an account, in a table every tenant shares.
#[model(table = "members")]
pub struct Member {
    pub id: i64,
    pub account_id: i64,
    pub name: String,
}

impl tenancy::Synced for Account {
    type TenantModel = Member;

    fn columns() -> tenancy::sync::Columns<Self, Member> {
        tenancy::sync::Columns::linked_by(Member::account_id).column(Account::name, Member::name)
    }
}

#[laravel::test]
async fn syncing_isnt_offered_for_shared_tables_yet() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    // A copy's link column is unique across the table, which every tenant shares here, so one
    // tenant's copy would stand in the way of another's.
    let app = configure_providing(
        &server,
        "sync",
        laravel::db::Migrations::default(),
        TenancyServiceProvider::<Tenant>::new().sync::<Account>(),
    )
    .create();

    let error = app
        .boot()
        .await
        .expect_err("the application refuses to boot");
    assert!(
        format!("{error:#}").contains("`TENANCY_ISOLATION=rows`"),
        "{error:#}"
    );

    Ok(())
}

/// A tenant whose rows go by a key that never changes, and whose paths go by its slug.
#[model(connection = "central", table = "tenants")]
pub struct SluggedTenant {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Tenantable for SluggedTenant {
    async fn find_by_path(segment: &str) -> laravel::Result<Option<Self>> {
        SluggedTenant::query()
            .filter(SluggedTenant::slug.eq(segment))
            .first()
            .await
    }
}

#[laravel::test]
async fn a_tenant_keeps_its_rows_when_its_path_changes() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = configure_providing(
        &server,
        "sync",
        rows_migrations(),
        TenancyServiceProvider::<SluggedTenant>::new(),
    )
    .with_routing(|routing, _| {
        routing.web(|route: &mut Router| {
            route
                .prefix("/{tenant}")
                .middleware(IdentifyTenantByPath)
                .group(|route| {
                    route.get(
                        "/projects/{prefix}",
                        async |Params((_, prefix)): Params<(String, String)>| -> laravel::Result<String> {
                            let mut names = names().await?;
                            names.retain(|name| name.starts_with(&prefix));

                            Ok(names.join(","))
                        },
                    );
                });
        });
    })
    .create();

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let mut acme = create!(SluggedTenant {
            slug: "acme",
            name: "Acme"
        })
        .await?;
        let mut globex = create!(SluggedTenant {
            slug: "globex",
            name: "Globex"
        })
        .await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;
        assert_eq!(app.get("/acme/projects/R").await.text(), "Rocket");

        laravel::model::update!(acme { slug: "acme-corp" }).await?;
        laravel::model::update!(globex { slug: "acme" }).await?;

        assert_eq!(app.get("/acme-corp/projects/R").await.text(), "Rocket");
        assert_eq!(app.get("/acme/projects/R").await.text(), "Reactor");

        Ok(())
    })
    .await
}

/// A tenant that can be closed, for the refusal below. The application never boots, so its table
/// is never read.
#[model(connection = "central", table = "tenants", route_key = "slug")]
pub struct ClosingTenant {
    pub id: i64,
    pub slug: String,
    pub closes_at: Option<Timestamp>,
}

impl Tenantable for ClosingTenant {}

#[laravel::test]
async fn closing_tenants_isnt_offered_for_shared_tables_yet() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    // Deleting a closed tenant here would free its key before its rows in the shared tables were
    // gone, for a new tenant of that key to see.
    let app = configure_providing(
        &server,
        "sync",
        laravel::db::Migrations::default(),
        TenancyServiceProvider::<ClosingTenant>::new().closing_tenants(ClosingTenant::closes_at),
    )
    .create();

    let error = app
        .boot()
        .await
        .expect_err("the application refuses to boot");
    assert!(
        format!("{error:#}").contains("closing tenants")
            && format!("{error:#}").contains("`TENANCY_ISOLATION=rows`"),
        "{error:#}"
    );

    Ok(())
}

#[laravel::test]
async fn deprovisioning_isnt_offered_for_shared_tables_yet() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    // A teardown here would close a tenant whose rows stay in the shared tables.
    let app = configure_providing(
        &server,
        "sync",
        laravel::db::Migrations::default(),
        TenancyServiceProvider::<Tenant>::new().deprovisioning(),
    )
    .create();

    let error = app
        .boot()
        .await
        .expect_err("the application refuses to boot");
    assert!(
        format!("{error:#}").contains("deprovisioning")
            && format!("{error:#}").contains("`TENANCY_ISOLATION=rows`"),
        "{error:#}"
    );

    Ok(())
}

/// A recipe for the refusal below. The application never boots, so it never runs.
struct Onboard;

impl tenancy::provisioning::Provision for Onboard {
    const NAME: &'static str = "onboard";

    async fn setup(_: &tenancy::provisioning::Setup<'_>) -> laravel::Result<()> {
        Ok(())
    }
}

#[laravel::test]
async fn provisioning_isnt_offered_for_shared_tables_yet() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    // Nothing checks yet that a new tenant's shared tables are ready for it.
    let app = configure_providing(
        &server,
        "database",
        laravel::db::Migrations::default(),
        TenancyServiceProvider::<Tenant>::new().provision_with::<Onboard>(),
    )
    .with_env("WORKFLOW_STORE", "database")
    .create();

    let error = app
        .boot()
        .await
        .expect_err("the application refuses to boot");
    assert!(
        format!("{error:#}").contains("provisioning")
            && format!("{error:#}").contains("`TENANCY_ISOLATION=rows`"),
        "{error:#}"
    );

    Ok(())
}

#[laravel::test]
async fn a_deleted_tenants_late_write_never_reaches_the_next_owner_of_its_key()
-> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = application(&server, "sync");

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let first = tenant("acme").await?;

        // Work of the first `acme`'s, in a transaction, that writes while its tenant is being
        // deleted and commits after.
        let (started, waiting) = tokio::sync::oneshot::channel::<()>();
        let (finish, finished) = tokio::sync::oneshot::channel::<()>();
        let late = first.run(async {
            db::transaction(async |_| {
                create!(Project { name: "Late" }).await?;
                let _ = started.send(());
                let _ = finished.await;

                Ok(())
            })
            .await
        });
        let deleted = async {
            let _ = waiting.await;
            let dropped = first.drop_database();
            let released = async {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                let _ = finish.send(());
            };
            let (dropped, ()) = futures_util::join!(dropped, released);

            dropped
        };
        let (late, deleted) = futures_util::join!(late, deleted);
        deleted?;
        let _ = late;
        Tenant::query().delete().await?;

        // The key is given to a new customer, who starts with nothing.
        let second = tenant("acme").await?;
        assert_ne!(first.id, second.id);
        assert!(second.run(names()).await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenant_isnt_dropped_while_work_bound_to_it_could_still_write() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = configure(&server, "sync")
        .with_env("TENANCY_DROP_WAIT", "1")
        .create();

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        // Work as `acme` that's between queries: it holds no connection, so the pool would let
        // it go, but it could take one again, and its row would outlive the delete.
        let (started, waiting) = tokio::sync::oneshot::channel::<()>();
        let (finish, finished) = tokio::sync::oneshot::channel::<()>();
        let busy = acme.run(async {
            create!(Project { name: "Before" }).await?;
            let _ = started.send(());
            let _ = finished.await;
            create!(Project { name: "After" }).await.map(drop)
        });
        let dropped = async {
            let _ = waiting.await;
            let first = acme.drop_database().await;
            let _ = finish.send(());

            first
        };
        // Work that starts as `acme` while the drop is under way is refused.
        let refused = async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            acme.try_run(names()).await
        };
        let (busy, first, refused) = futures_util::join!(busy, dropped, refused);

        let error = first.expect_err("the drop waits for the work, and gives up");
        assert!(
            format!("{error:#}").contains("TENANCY_DROP_WAIT"),
            "{error:#}"
        );
        let error = refused.expect_err("no work starts as a tenant that's being dropped");
        assert!(format!("{error:#}").contains("being deleted"), "{error:#}");
        // Its pool was withdrawn when the drop began, so its next query failed.
        assert!(busy.is_err());
        assert_eq!(acme.run(names()).await?, ["Rocket", "Before"]);

        acme.drop_database().await?;
        assert!(acme.run(names()).await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenant_cant_be_dropped_from_its_own_work() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = application(&server, "sync");

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;

        let error = acme
            .run(async {
                create!(Project { name: "Rocket" }).await?;
                acme.drop_database().await
            })
            .await
            .expect_err("a tenant's own work can't drop it");

        assert!(format!("{error:#}").contains("its own work"), "{error:#}");
        assert_eq!(acme.run(names()).await?, ["Rocket"]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn the_database_cache_store_is_warned_about_with_shared_tables() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = configure(&server, "sync")
        .with_env("CACHE_STORE", "database")
        .create();

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let output = app.command("tenants:check --json").await;
        let json: serde_json::Value =
            serde_json::from_str(output.output()).expect("tenants:check prints JSON");
        // Every tenant's cache is in the one central table, so the store is shared.
        let shared: Vec<&str> = json["findings"]
            .as_array()
            .expect("a list of findings")
            .iter()
            .filter(|finding| finding["code"] == "cache-shared")
            .filter_map(|finding| finding["message"].as_str())
            .collect();
        assert_eq!(shared.len(), 1, "{json}");
        assert!(shared[0].contains("(database)"), "{}", shared[0]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn the_tenant_memory_store_keeps_tenants_apart_with_shared_tables() -> laravel::Result<()> {
    use laravel::cache;
    use std::time::Duration;

    let Some(server) = server() else {
        return Ok(());
    };
    let app = configure(&server, "sync")
        .with_env("CACHE_STORE", "tenant-memory")
        .create();

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let hour = Duration::from_secs(3600);
        let write = |owner: &'static str| async move {
            cache::put("report", owner, hour).await?;
            cache::lock("import", 1.hours())?.acquire().await
        };
        // Each takes its own lock of the same name.
        assert!(acme.run(write("acme")).await?);
        assert!(globex.run(write("globex")).await?);
        assert!(tenancy::central(write("central")).await?);

        let report = || cache::get::<String>("report");
        assert_eq!(acme.run(report()).await?.as_deref(), Some("acme"));
        assert_eq!(globex.run(report()).await?.as_deref(), Some("globex"));
        assert_eq!(
            tenancy::central(report()).await?.as_deref(),
            Some("central")
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_shared_database_cache_uses_central_tables_even_in_rows_mode() -> laravel::Result<()> {
    use laravel::cache;
    use std::time::Duration;

    let Some(server) = server() else {
        return Ok(());
    };
    let app = configure(&server, "sync")
        .with_env("CACHE_STORE", "tenant-database")
        .create();

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let hour = Duration::from_secs(3600);
        acme.run(cache::put("report", "acme's", hour)).await?;
        globex.run(cache::put("report", "globex's", hour)).await?;
        tenancy::central(cache::put("report", "central's", hour)).await?;

        let report = || cache::get::<String>("report");
        assert_eq!(acme.run(report()).await?.as_deref(), Some("acme's"));
        assert_eq!(globex.run(report()).await?.as_deref(), Some("globex's"));
        assert_eq!(
            tenancy::central(report()).await?.as_deref(),
            Some("central's")
        );
        // All three are rows of the one central table, each under its owner's name.
        let keys: Vec<String> =
            tenancy::central(async { db::table("cache").pluck("key").await }).await?;
        assert_eq!(keys.len(), 3, "{keys:?}");
        for owner in [
            format!("tenant:acme:{}:", acme.id),
            format!("tenant:globex:{}:", globex.id),
        ] {
            assert!(keys.iter().any(|key| key.contains(&owner)), "{keys:?}");
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn requiring_migrations_is_refused_with_shared_tables() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = application(&server, "sync");

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        tenant("acme").await?;
        // Tenants have no database of their own to check, so the option can't pass.
        let output = app.command("tenants:check --require-migrated --json").await;
        output.assert_exit_code(1);
        let json: serde_json::Value =
            serde_json::from_str(output.output()).expect("tenants:check prints JSON");
        assert_eq!(json["ok"], false);
        assert!(
            json["findings"]
                .as_array()
                .expect("a list of findings")
                .iter()
                .any(|finding| finding["code"] == "migrations-unsupported"),
            "{json}"
        );
        // Without the option, the check passes as before.
        app.command("tenants:check").await.assert_successful();

        Ok(())
    })
    .await
}

#[laravel::test]
async fn strict_mode_refuses_overflow_into_a_database_store_on_the_works_connection()
-> laravel::Result<()> {
    use laravel::config::cache::DatabaseStore;
    use laravel::config::queue::{SqsOverflow, SqsQueue};

    let Some(server) = server() else {
        return Ok(());
    };
    let overflow_into = |store: &'static str| {
        move |config: &mut laravel::config::Config, _: &laravel::config::Env| {
            let central = config.database.default.clone();
            config.cache.add_store(
                "payloads",
                DatabaseStore::new()
                    .connection(central)
                    .table("queue_payloads")
                    .lock_table("queue_payload_locks"),
            );
            config.queue.add_connection(
                "sqs",
                SqsQueue::new().overflow(SqsOverflow::new().store(store)),
            );
        }
    };

    // With shared tables, the work's own connection is the central one, until strict mode makes
    // the worker's unscoped reads go nowhere.
    let app = configure(&server, "sync")
        .with_config(overflow_into("database"))
        .create();
    app.boot().await?;

    let app = configure(&server, "sync")
        .with_env("TENANCY_STRICT", "true")
        .with_config(overflow_into("database"))
        .create();
    let error = app
        .boot()
        .await
        .expect_err("the application refuses to boot");
    assert!(
        format!("{error:#}").contains("the work's own connection"),
        "{error:#}"
    );

    // A store on the central connection by name works in strict mode too.
    let app = configure(&server, "sync")
        .with_env("TENANCY_STRICT", "true")
        .with_config(overflow_into("payloads"))
        .create();
    app.boot().await?;

    Ok(())
}

/// Records, in the tenant's own rows, that the maintenance listener ran as it.
async fn repair_while_down(
    event: laravel::event::Event<tenancy::events::MaintenanceModeEnabled>,
) -> laravel::Result<()> {
    event
        .run(async { create!(Project { name: "Repaired" }).await.map(drop) })
        .await
}

#[laravel::test]
async fn a_maintenance_listener_runs_as_its_tenant_on_shared_tables() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = configure_providing(
        &server,
        "sync",
        rows_migrations(),
        TenancyServiceProvider::<Tenant>::new().maintenance_mode(),
    )
    .with_events(|events, _| {
        events.listen(repair_while_down);
    })
    .create();

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        app.command("tenants:down --tenant acme")
            .await
            .assert_successful();

        // Written while acme is down, into acme's rows and no one else's.
        assert_eq!(acme.run(names()).await?, ["Repaired"]);
        assert!(globex.run(names()).await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_reconnecting_pool_never_reads_or_writes_the_next_owners_rows() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = application(&server, "sync");
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let first = tenant("acme").await?;
        first
            .run(async { create!(Project { name: "Old" }).await })
            .await?;
        let config = first
            .run(async {
                db::manager()
                    .default_connection()
                    .map(|c| c.configuration().clone())
            })
            .await?;
        let old = db::manager().connect(config)?;
        let read = async || {
            old.query("SELECT name FROM projects")
                .scalar::<String>()
                .await
        };
        assert_eq!(read().await?.as_deref(), Some("Old"));
        old.disconnect();
        assert_eq!(read().await?.as_deref(), Some("Old"));
        old.disconnect();
        first.drop_database().await?;
        Tenant::query().delete().await?;
        let next = tenant("acme").await?;
        assert_ne!(first.id, next.id);
        next.run(async { create!(Project { name: "New" }).await })
            .await?;
        assert!(read().await.is_err());
        assert!(
            old.query("UPDATE projects SET name = 'Late'")
                .statement()
                .await
                .is_err()
        );
        old.close().await;
        assert_eq!(next.run(names()).await?, ["New"]);
        assert!(names().await?.is_empty());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn strict_workers_cannot_fail_over_to_shared_memory_in_rows_mode() -> laravel::Result<()> {
    let Ok(server) = std::env::var("TENANCY_TEST_ROWS_SERVER") else {
        return Ok(());
    };
    let app = configure(&server, "database")
        .with_envs([("TENANCY_STRICT", "true"), ("CACHE_STORE", "failover")])
        .create();
    let error = app.boot().await.expect_err("a shared fallback");
    assert!(
        format!("{error:#}").contains("shared fallback"),
        "{error:#}"
    );
    Ok(())
}

#[laravel::test]
async fn row_visibility_and_reassignment_match_the_lean_model() -> laravel::Result<()> {
    let Some(server) = server() else {
        return Ok(());
    };
    let app = application(&server, "sync");
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;
        globex
            .run(async { create!(Project { name: "Reactor" }).await })
            .await?;

        for line in include_str!("../proofs/rows.txt").lines() {
            let [actor, owner, visible, moved] = line
                .split_whitespace()
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            let (value, sql) = match owner {
                "acme" => (
                    "Rocket",
                    "update projects set tenant_id = 'globex' where name = 'Rocket'",
                ),
                "globex" => (
                    "Reactor",
                    "update projects set tenant_id = 'acme' where name = 'Reactor'",
                ),
                _ => panic!("unknown row owner"),
            };
            let check = async {
                let seen = names().await?.iter().any(|name| name == value);
                assert_eq!(seen, visible.parse::<bool>().unwrap(), "{line}");
                let changed = execute(sql).await;
                // A visible row must fail WITH CHECK. An invisible one cannot even be selected.
                if seen {
                    assert!(changed.is_err(), "{line}");
                } else {
                    assert_eq!(changed.as_ref().unwrap(), &0, "{line}");
                }
                assert_eq!(changed.is_ok_and(|n| n > 0), moved.parse::<bool>().unwrap());
                Ok::<_, laravel::Error>(())
            };
            match actor {
                "central" => tenancy::central(check).await?,
                "acme" => acme.run(check).await?,
                "globex" => globex.run(check).await?,
                _ => panic!("unknown actor"),
            }
        }
        assert_eq!(acme.run(names()).await?, ["Rocket"]);
        assert_eq!(globex.run(names()).await?, ["Reactor"]);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn resource_checks_do_not_charge_shared_database_bytes_to_each_tenant() -> laravel::Result<()>
{
    let Some(server) = server() else {
        return Ok(());
    };
    let app = configure(&server, "sync").create();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        tenant("acme").await?;
        tenant("globex").await?;
        let output = app.command("tenants:check --resources --json").await;
        let json: serde_json::Value = serde_json::from_str(output.output())?;
        let samples = json["resources"].as_array().expect("tenant resources");
        assert_eq!(samples.len(), 2);
        for sample in samples {
            assert!(sample["storage_bytes"].is_null());
            assert!(sample["database_sessions"].is_null());
        }
        Ok(())
    })
    .await
}

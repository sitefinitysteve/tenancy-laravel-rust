//! Both PostgreSQL layouts in one application, with the same migrations and pool limit.
mod common;

use common::{Account, Project, RecordTenant, names};
use futures_util::future::join_all;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::model::{Column, create, model};
use tenancy::Synced;
use tenancy::testing::prelude::*;
use tenancy::{Database, TenancyServiceProvider, Tenantable};

laravel::db::migrations!(fn mixed = "tests/database/mixed");

// The same central table and routes, with one additional column on the application's model.
#[model(connection = "central", table = "tenants", route_key = "slug")]
pub struct Customer {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub database: Option<String>,
    pub isolation: String,
    pub created_at: laravel::time::Timestamp,
    pub updated_at: laravel::time::Timestamp,
}

impl Tenantable for Customer {
    fn isolation_column() -> Option<Column<Self, String>> {
        Some(Customer::isolation)
    }

    fn database() -> Database<Self> {
        Database::column(Self::database)
    }

    fn database_server(&self) -> Option<String> {
        (self.slug == "remote").then(|| {
            std::env::var("TENANCY_TEST_REMOTE_SERVER").unwrap_or_else(|_| common::remote_server())
        })
    }
}

fn postgres() -> bool {
    std::env::var("TENANCY_TEST_SERVER").is_ok_and(|url| url.starts_with("postgres"))
}

fn configure() -> laravel::foundation::ApplicationBuilder {
    common::configure_providing(
        TenancyServiceProvider::<Customer>::new()
            .migrations(common::test_tenant_migrations())
            .sync::<common::Account>()
            .deprovisioning(),
    )
    .with_migrations(mixed())
}

async fn customer(slug: &str, isolation: &str) -> laravel::Result<Customer> {
    create!(Customer {
        slug: slug,
        name: slug,
        isolation: isolation
    })
    .await
}

async fn value(sql: &str) -> laravel::Result<String> {
    db::manager()
        .default_connection()?
        .query(db::AssertSqlSafe(sql.to_owned()))
        .select()
        .await?
        .first()
        .expect("a row")
        .try_get(0)
}

async fn execute(sql: &str) -> laravel::Result<()> {
    db::manager()
        .default_connection()?
        .query(db::AssertSqlSafe(sql.to_owned()))
        .statement()
        .await
        .map(drop)
}

#[laravel::test]
async fn one_migration_run_builds_both_kinds_and_keeps_their_work_apart() -> laravel::Result<()> {
    if !postgres() {
        return Ok(());
    }
    let app = common::create_from(configure().with_envs([
        ("TENANCY_MAX_OPEN_TENANTS", "2"),
        ("TENANCY_LOOKUP_CACHE", "60"),
        ("QUEUE_CONNECTION", "database"),
    ]));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        create!(Project { name: "central" }).await?;
        let central = value("select current_database()::text").await?;
        let tenants = [
            customer("enterprise", "database").await?,
            customer("acme", "schema").await?,
            customer("remote", "database").await?,
            customer("globex", "schema").await?,
        ];
        app.command("tenants:migrate --plan")
            .await
            .assert_successful()
            .assert_output_contains("acme (schema)")
            .assert_output_contains("enterprise (database)");
        app.command("tenants:migrate --concurrency 4")
            .await
            .assert_successful();
        app.command("tenants:list")
            .await
            .assert_successful()
            .assert_output_contains("Isolation");
        let inventory = app.command("tenants:list --json").await;
        inventory.assert_successful();
        let rows: Vec<serde_json::Value> = serde_json::from_str(inventory.output())?;
        assert_eq!(rows.len(), tenants.len());
        assert!(!inventory.output().contains("://"));
        for tenant in &tenants {
            let row = rows.iter().find(|r| r["tenant"] == tenant.slug).unwrap();
            assert_eq!(row["isolation"], tenant.isolation);
        }
        for t in &tenants {
            t.try_run(async {
                let schema = value("select current_schema()::text").await?;
                let database = value("select current_database()::text").await?;
                let suffix = format!("_{}", t.slug);
                if t.isolation == "schema" {
                    assert_eq!(database, central);
                    assert!(schema.ends_with(&suffix), "{schema}");
                } else {
                    assert_ne!(database, central);
                    assert!(database.ends_with(&suffix), "{database}");
                    assert_eq!(schema, "public");
                }
                assert_eq!(
                    value(
                        "SELECT count(*)::text FROM migrations WHERE migration LIKE '%projects%'"
                    )
                    .await?,
                    "1"
                );
                create!(Project {
                    name: t.slug.clone()
                })
                .await?;
                RecordTenant.dispatch().await?;
                Ok::<_, laravel::Error>(())
            })
            .await??;
        }
        let reads = async {
            for _ in 0..4 {
                join_all(tenants.iter().map(|t| async {
                    let response = app.get("/projects.txt").for_tenant(t).await;
                    response.assert_ok();
                    assert_eq!(response.text(), format!("{}\nas {}", t.slug, t.slug));
                }))
                .await;
            }
        };
        let (_, result) = futures_util::join!(reads, async {
            app.command("tenants:migrate --concurrency 4").await
        });
        result.assert_successful();
        app.command("queue:work --stop-when-empty")
            .await
            .assert_successful();
        app.command("tenants:check --require-migrated")
            .await
            .assert_successful();
        for t in &tenants {
            assert_eq!(
                t.try_run(names()).await??,
                [t.slug.clone(), format!("ran as {}", t.slug)]
            );
            // Read the second server directly. A write and a read routed to the same
            // wrong server would otherwise agree.
            if t.slug == "remote"
                && let Ok(server) = std::env::var("TENANCY_TEST_REMOTE_SERVER")
            {
                let database = t.run(value("SELECT current_database()::text")).await?;
                let url = format!("{}/{database}", server.trim_end_matches('/'));
                let remote = db::manager().connect(ConnectionConfig::new(url))?;
                let job = remote
                    .query("SELECT name FROM projects WHERE name = 'ran as remote'")
                    .scalar::<String>()
                    .await?;
                remote.close().await;
                assert_eq!(job.as_deref(), Some("ran as remote"));
            }
        }
        assert_eq!(names().await?, ["central"]);
        for t in &tenants {
            t.drop_database().await?;
        }
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_stored_mode_is_fixed_and_a_stale_model_cannot_create_a_second_target()
-> laravel::Result<()> {
    if !postgres() {
        return Ok(());
    }
    let app = common::create_from(configure());
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let mut t = customer("acme", "schema").await?;
        t.create_database().await?;
        t.run(async { create!(Project { name: "only here" }).await })
            .await?;
        assert!(
            execute("UPDATE tenants SET isolation = 'database'")
                .await
                .is_err()
        );
        assert!(customer("invalid", "rows").await.is_err());
        assert!(customer("unknown", "other").await.is_err());
        for mode in ["database", "rows", ""] {
            t.isolation = mode.into();
            assert!(t.try_run(names()).await.is_err());
            assert!(t.create_database().await.is_err());
            assert!(t.drop_database().await.is_err());
        }
        t.isolation = "schema".into();
        assert_eq!(t.try_run(names()).await??, ["only here"]);
        let remote = customer("remote", "schema").await?;
        assert!(remote.create_database().await.is_err());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn schema_logins_can_connect_after_public_access_is_revoked_but_database_logins_cannot()
-> laravel::Result<()> {
    if !postgres() {
        return Ok(());
    }
    let app = common::create_from(configure().with_envs([
        ("TENANCY_SCHEMA_ROLES", "true"),
        ("TENANCY_SCHEMA_USERS", "true"),
        ("TENANCY_DATABASE_USERS", "true"),
    ]));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let central = value("SELECT current_database()::text").await?;
        execute(&format!(
            "REVOKE CONNECT ON DATABASE \"{central}\" FROM PUBLIC"
        ))
        .await?;
        let a = customer("small", "schema").await?;
        let b = customer("large", "database").await?;
        a.create_database().await?;
        b.create_database().await?;
        let mut roles = Vec::new();
        for t in [&a, &b] {
            let role = t.try_run(value("SELECT current_user::text")).await??;
            assert!(role.ends_with(&format!("_{}", t.slug)));
            let may_connect = value(&format!(
                "SELECT has_database_privilege('{role}',current_database(),'CONNECT')::text"
            ))
            .await?;
            assert_eq!(
                may_connect,
                if t.isolation == "schema" {
                    "true"
                } else {
                    "false"
                }
            );
            roles.push(role);
        }
        let account = create!(Account {
            name: "Ada",
            email: "ada@example.com",
            plan: "free"
        })
        .await?;
        account.attach(&a).await?;
        assert_eq!(
            a.run(async { common::Member::query().count().await })
                .await?,
            1
        );
        assert_eq!(
            b.run(async { common::Member::query().count().await })
                .await?,
            0
        );
        account.attach(&b).await?;
        assert!(a.deprovision().await?.is_complete());
        assert!(a.try_run(names()).await.is_err());
        assert_eq!(
            b.run(async { common::Member::query().count().await })
                .await?,
            1
        );
        assert_eq!(common::Member::query().count().await?, 0);
        assert!(b.deprovision().await?.is_complete());
        for role in roles {
            assert_eq!(
                value(&format!(
                    "SELECT count(*)::text FROM pg_roles WHERE rolname='{role}'"
                ))
                .await?,
                "0"
            );
        }
        app.command("tenants:check --require-migrated")
            .await
            .assert_successful();
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_failed_canary_stops_both_kinds_and_a_retry_migrates_each_once() -> laravel::Result<()> {
    if !postgres() {
        return Ok(());
    }
    let app = common::create_from(configure());
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let a = customer("alpha", "schema").await?;
        let b = customer("beta", "database").await?;
        app.command("tenants:migrate").await.assert_successful();
        for t in [&a, &b] {
            t.run(execute(
                "DELETE FROM migrations WHERE migration LIKE '%projects%'",
            ))
            .await?;
        }
        b.run(execute("DROP TABLE projects")).await?;
        app.command("tenants:migrate --first alpha --chunk 1")
            .await
            .assert_exit_code(1);
        app.command("tenants:check --require-migrated")
            .await
            .assert_exit_code(1);
        let count = "SELECT count(*)::text FROM migrations WHERE migration LIKE '%projects%'";
        assert_eq!(b.run(value(count)).await?, "0");
        a.run(execute("DROP TABLE projects")).await?;
        app.command("tenants:migrate --first alpha --first beta")
            .await
            .assert_successful();
        app.command("tenants:migrate").await.assert_successful();
        for t in [&a, &b] {
            assert_eq!(t.run(value(count)).await?, "1");
            t.run(async {
                create!(Project {
                    name: t.slug.clone()
                })
                .await
            })
            .await?;
        }
        app.command("tenants:migrate-fresh --tenant beta")
            .await
            .assert_successful();
        assert!(b.run(names()).await?.is_empty());
        assert_eq!(a.run(names()).await?, ["alpha"]);
        app.command("tenants:check --require-migrated")
            .await
            .assert_successful();
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_job_cannot_follow_a_reused_key_from_a_schema_to_a_database() -> laravel::Result<()> {
    if !postgres() {
        return Ok(());
    }
    let app = common::create_from(configure().with_envs([
        ("TENANCY_LOOKUP_CACHE", "60"),
        ("QUEUE_CONNECTION", "database"),
    ]));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        create!(Project { name: "central" }).await?;
        let old = customer("acme", "schema").await?;
        old.create_database().await?;
        old.run(async { RecordTenant.dispatch().await }).await?;
        app.get("/projects").for_tenant(&old).await.assert_ok();
        old.drop_database().await?;
        Customer::query().delete().await?;
        assert!(old.create_database().await.is_err());
        let current = customer("acme", "database").await?;
        assert_ne!(current.id, old.id);
        current.create_database().await?;
        current
            .run(async {
                create!(Project {
                    name: "new customer"
                })
                .await
            })
            .await?;
        app.command("queue:work --stop-when-empty").await;
        assert!(old.try_run(names()).await.is_err());
        assert!(old.drop_database().await.is_err());
        assert_eq!(current.try_run(names()).await??, ["new customer"]);
        assert_eq!(names().await?, ["central"]);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_name_cannot_be_claimed_in_both_modes_even_after_a_row_is_deleted() -> laravel::Result<()>
{
    if !postgres() {
        return Ok(());
    }
    let app = common::create_from(configure());
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let a = customer("first", "schema").await?;
        a.create_database().await?;
        let schema = a.run(value("SELECT current_schema()::text")).await?;
        a.run(async { create!(Project { name: "original" }).await })
            .await?;
        let b = create!(Customer {
            slug: "second",
            name: "second",
            isolation: "database",
            database: Some("tenant_first".to_owned())
        })
        .await?;
        assert!(b.create_database().await.is_err());
        app.command("tenants:check").await.assert_exit_code(1);
        a.delete().await?;
        assert!(b.create_database().await.is_err());
        assert!(b.drop_database().await.is_err());
        assert_eq!(
            value(&format!("SELECT name FROM \"{schema}\".projects")).await?,
            "original"
        );
        assert_eq!(
            value(&format!(
                "SELECT count(*)::text FROM pg_database WHERE datname='{schema}'"
            ))
            .await?,
            "0"
        );
        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_unguarded_column_cannot_route_work_even_on_the_first_migration() -> laravel::Result<()>
{
    if !postgres() {
        return Ok(());
    }
    let app = common::create_from(configure());
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let t = customer("new", "database").await?;
        execute("ALTER TABLE tenants DISABLE TRIGGER tenancy_fixed_isolation").await?;
        app.command("tenants:check")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("add_isolation_column");
        assert!(t.create_database().await.is_err());
        assert!(t.try_run(names()).await.is_err());
        execute("ALTER TABLE tenants ENABLE TRIGGER tenancy_fixed_isolation").await?;
        t.create_database().await?;
        assert!(t.try_run(names()).await??.is_empty());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_isolation_column_requires_postgres_and_excludes_shared_rows() -> laravel::Result<()> {
    for (url, mode) in [
        ("sqlite::memory:", "database"),
        ("postgres://localhost/unused", "rows"),
    ] {
        let app = configure()
            .with_env("DATABASE_URL", url)
            .with_env("TENANCY_ISOLATION", mode)
            .create();
        let error = app.boot().await.expect_err("unsupported combination");
        assert!(
            format!("{error:#}").contains("an isolation column needs PostgreSQL"),
            "{error:#}"
        );
    }
    Ok(())
}

#[laravel::test]
async fn warm_requests_use_the_tenant_lookup_already_made_in_both_modes() -> laravel::Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    if !postgres() {
        return Ok(());
    }
    for (cache, per_request) in [("0", 3), ("60", 2)] {
        let app = common::create_from(configure().with_envs([
            ("TENANCY_LOOKUP_CACHE", cache),
            ("TENANCY_CHECK_INTERVAL", "60"),
        ]));
        app.scope(async || {
            app.command("migrate --force").await.assert_successful();
            let tenants = [
                customer("one", "schema").await?,
                customer("two", "database").await?,
            ];
            for t in &tenants {
                t.create_database().await?;
                t.run(async {
                    create!(Project {
                        name: t.slug.clone()
                    })
                    .await
                })
                .await?;
                assert_eq!(app.get("/projects").for_tenant(t).await.text(), t.slug);
            }
            let queries = Arc::new(AtomicUsize::new(0));
            let count = queries.clone();
            db::listen(move |_| {
                count.fetch_add(1, Ordering::Relaxed);
            });
            for t in tenants.iter().cycle().take(100) {
                assert_eq!(app.get("/projects").for_tenant(t).await.text(), t.slug);
            }
            assert_eq!(queries.load(Ordering::Relaxed), per_request * 100);
            Ok::<(), laravel::Error>(())
        })
        .await?;
    }
    Ok(())
}

struct SetupProjects;

impl tenancy::provisioning::Provision for SetupProjects {
    const NAME: &'static str = "projects";

    async fn setup(setup: &tenancy::provisioning::Setup<'_>) -> laravel::Result<()> {
        let slug = setup.tenant_key().to_owned();
        setup
            .step("starter", move || async move {
                create!(Project { name: slug }).await?;
                Ok(())
            })
            .await
    }
}

#[laravel::test]
async fn one_worker_provisions_both_kinds_and_keeps_their_locations_on_retry() -> laravel::Result<()>
{
    use tenancy::provisioning::Status;
    if !postgres() {
        return Ok(());
    }
    let app = common::create_from(
        common::configure_providing(
            TenancyServiceProvider::<Customer>::new()
                .migrations(common::test_tenant_migrations())
                .provision_with::<SetupProjects>(),
        )
        .with_migrations(mixed())
        .with_envs([
            ("QUEUE_CONNECTION", "database"),
            ("WORKFLOW_STORE", "database"),
        ]),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let tenants = [
            customer("small", "schema").await?,
            customer("large", "database").await?,
        ];
        for t in &tenants {
            assert_eq!(t.provision().await?.status(), Status::Pending);
            assert!(t.try_run(names()).await.is_err());
        }
        app.command("queue:work --stop-when-empty")
            .await
            .assert_successful();
        for t in &tenants {
            assert_eq!(t.provision().await?.status(), Status::Ready);
            assert_eq!(t.try_run(names()).await??, [t.slug.as_str()]);
        }
        app.command("tenants:check --require-migrated")
            .await
            .assert_successful();
        assert!(names().await?.is_empty());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn replacing_the_column_cannot_leave_the_guard_attached_to_the_wrong_one()
-> laravel::Result<()> {
    if !postgres() {
        return Ok(());
    }
    let app = common::create_from(configure());
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        execute("ALTER TABLE tenants RENAME COLUMN isolation TO old_mode").await?;
        execute("ALTER TABLE tenants ADD COLUMN isolation varchar(8) NOT NULL DEFAULT 'database'")
            .await?;
        let t = customer("unguarded", "database").await?;
        assert!(t.create_database().await.is_err());
        app.command("tenants:check")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("add_isolation_column");
        Ok(())
    })
    .await
}

impl tenancy::HasPending for Customer {
    fn is_pending(&self) -> bool {
        self.name == "Pending"
    }

    async fn create_pending() -> laravel::Result<Self> {
        let mode = laravel::config()
            .section::<tenancy::TenancyConfig>()
            .isolation;
        create!(Customer {
            slug: "ready",
            name: "Pending",
            isolation: mode.to_string()
        })
        .await
    }

    async fn claim_pending(&mut self) -> laravel::Result<bool> {
        let claimed = Self::query()
            .filter(Self::id.eq(self.id))
            .filter(Self::name.eq("Pending"))
            .update()
            .name("Claimed")
            .await?;
        self.name = "Claimed".to_owned();
        Ok(claimed == 1)
    }
}

#[laravel::test]
async fn a_signup_only_pulls_a_pending_tenant_in_the_configured_mode() -> laravel::Result<()> {
    if !postgres() {
        return Ok(());
    }
    let app = common::create_from(
        common::configure_providing(
            TenancyServiceProvider::<Customer>::new()
                .migrations(common::test_tenant_migrations())
                .pending_tenants(),
        )
        .with_migrations(mixed()),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let default = laravel::config()
            .section::<tenancy::TenancyConfig>()
            .isolation
            .to_string();
        let other = if default == "schema" {
            "database"
        } else {
            "schema"
        };
        let special = create!(Customer {
            slug: "special",
            name: "Pending",
            isolation: other
        })
        .await?;
        special.create_database().await?;
        app.command("tenants:pending-create --count 1")
            .await
            .assert_successful();
        let t = Customer::pull_pending().await?.expect("a built tenant");
        assert_eq!(t.isolation, default);
        assert!(Customer::pull_pending().await?.is_none());
        t.run(async { create!(Project { name: "claimed" }).await })
            .await?;
        app.command("tenants:pending-clear")
            .await
            .assert_successful();
        assert_eq!(Customer::query().count().await?, 1);
        assert_eq!(t.try_run(names()).await??, ["claimed"]);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_refreshed_strict_app_can_build_the_database_first_and_keep_the_schema_on_its_central_copy()
-> laravel::Result<()> {
    if !postgres() {
        return Ok(());
    }
    let app = common::create_refreshed_from(configure().with_envs([
        ("TENANCY_STRICT", "true"),
        ("CACHE_STORE", "tenant-database"),
    ]));
    app.scope(async || {
        let central = tenancy::central(value("SELECT current_database()::text")).await?;
        tenancy::central(async { create!(Project { name: "central" }).await }).await?;
        let b = customer("enterprise", "database").await?;
        b.create_database().await?;
        let a = customer("small", "schema").await?;
        a.create_database().await?;
        assert_ne!(
            b.run(value("SELECT current_database()::text")).await?,
            central
        );
        assert_eq!(
            a.run(value("SELECT current_database()::text")).await?,
            central
        );
        for t in [&a, &b] {
            t.run(async {
                create!(Project {
                    name: t.slug.clone()
                })
                .await?;
                laravel::cache::put("status", t.slug.clone(), std::time::Duration::from_secs(60))
                    .await
            })
            .await?;
        }
        for t in [&a, &b] {
            assert_eq!(t.run(names()).await?, [t.slug.as_str()]);
            assert_eq!(
                t.run(laravel::cache::get::<String>("status"))
                    .await?
                    .as_deref(),
                Some(t.slug.as_str())
            );
        }
        assert!(names().await.is_err());
        assert_eq!(tenancy::central(names()).await?, ["central"]);
        assert!(
            tenancy::central(laravel::cache::get::<String>("status"))
                .await?
                .is_none()
        );
        Ok(())
    })
    .await
}

#[laravel::test]
async fn upgrading_a_schema_app_keeps_existing_data_and_queued_work_in_the_original_schema()
-> laravel::Result<()> {
    if !postgres() {
        return Ok(());
    }
    // The old and new applications must share a prefix, just as two releases do on deployment.
    let process = std::process::id();
    let server = common::remote_server();
    common::sweep::central_databases(&server, "tenancy_central");
    let url = format!(
        "{}/tenancy_central_{process}_upgrade",
        server.trim_end_matches('/')
    );
    let prefix = format!("tenant_test_{process}_upgrade_");
    let boot = |builder: laravel::foundation::ApplicationBuilder| {
        builder
            .with_envs([
                ("APP_ENV", "local"),
                ("QUEUE_CONNECTION", "database"),
                ("TENANCY_ISOLATION", "schema"),
            ])
            .with_env("DATABASE_URL", url.as_str())
            .with_env("TENANCY_DATABASE_PREFIX", prefix.as_str())
            .create()
    };

    let old = boot(common::configure());
    old.scope(async || {
        old.command("migrate --force").await.assert_successful();
        let t = common::tenant("existing").await?;
        t.run(async {
            create!(Project {
                name: "before rollout"
            })
            .await?;
            RecordTenant.dispatch().await.map(drop)
        })
        .await
    })
    .await?;
    drop(old);

    let app = boot(configure());
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let t = Customer::query().first().await?.expect("original customer");
        assert_eq!(t.isolation, "schema");
        let new = customer("enterprise", "database").await?;
        app.command("tenants:migrate").await.assert_successful();
        app.command("queue:work --stop-when-empty")
            .await
            .assert_successful();
        assert_eq!(
            t.try_run(names()).await??,
            ["before rollout", "ran as existing"]
        );
        assert!(new.try_run(names()).await??.is_empty());
        assert!(names().await?.is_empty());
        app.command("tenants:check --require-migrated")
            .await
            .assert_successful();
        new.drop_database().await?;
        t.drop_database().await?;
        Ok(())
    })
    .await
}

#[laravel::test]
async fn concurrent_schema_logins_share_the_central_database_grants() -> laravel::Result<()> {
    if !postgres() {
        return Ok(());
    }
    let app = common::create_from(configure().with_envs([
        ("TENANCY_SCHEMA_ROLES", "true"),
        ("TENANCY_SCHEMA_USERS", "true"),
        ("TENANCY_SEARCH_PATH", "extensions"),
    ]));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        execute("CREATE SCHEMA extensions").await?;
        let central = value("SELECT current_database()::text").await?;
        execute(&format!(
            "REVOKE CONNECT ON DATABASE \"{central}\" FROM PUBLIC"
        ))
        .await?;
        let mut tenants = Vec::new();
        for i in 0..12 {
            tenants.push(customer(&format!("shop{i}"), "schema").await?);
        }
        let dedicated = customer("large", "database").await?;
        dedicated.create_database().await?;
        dedicated
            .run(async { create!(Project { name: "only here" }).await })
            .await?;
        // Different tenants have different role locks, but CONNECT on central is one grant list.
        app.command("tenants:migrate").await.assert_successful();
        app.command("tenants:migrate-fresh --skip-tenant large --force")
            .await
            .assert_successful();
        let mut roles = Vec::new();
        for t in &tenants {
            assert!(t.try_run(names()).await??.is_empty());
            roles.push(
                t.run(value("SELECT current_user::regrole::oid::text"))
                    .await?,
            );
        }
        // These grants still have to go even if the configured schema no longer exists.
        execute("ALTER SCHEMA extensions RENAME TO archived").await?;
        for result in join_all(tenants.iter().map(|t| t.drop_database())).await {
            result?;
        }
        assert_eq!(
            value(&format!(
                "SELECT count(*)::text FROM pg_roles WHERE oid IN ({})",
                roles.join(",")
            ))
            .await?,
            "0"
        );
        assert_eq!(dedicated.try_run(names()).await??, ["only here"]);
        assert!(names().await?.is_empty());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_stale_lookup_is_forgotten_when_the_central_record_changes_elsewhere()
-> laravel::Result<()> {
    if !postgres() {
        return Ok(());
    }
    let app = common::create_from(configure().with_envs([
        ("TENANCY_LOOKUP_CACHE", "60"),
        ("TENANCY_CHECK_INTERVAL", "0"),
    ]));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let t = customer("acme", "database").await?;
        t.create_database().await?;
        t.run(async { create!(Project { name: "acme only" }).await })
            .await?;
        create!(Project {
            name: "central only"
        })
        .await?;
        assert_eq!(
            app.get("/projects").for_tenant(&t).await.text(),
            "acme only"
        );
        // Pin the existing name from another process, bypassing local model hooks.
        // Store the configured name. The test harness adds its own prefix when connecting.
        execute("UPDATE tenants SET database='tenant_acme' WHERE slug='acme'").await?;
        assert_eq!(app.get("/projects").for_tenant(&t).await.status(), 500);
        assert_eq!(
            app.get("/projects").for_tenant(&t).await.text(),
            "acme only"
        );
        assert_eq!(names().await?, ["central only"]);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_invalid_pending_tenant_does_not_block_building_or_claiming_the_next_one()
-> laravel::Result<()> {
    if !postgres() {
        return Ok(());
    }
    let app = common::create_from(
        common::configure_providing(
            TenancyServiceProvider::<Customer>::new()
                .migrations(common::test_tenant_migrations())
                .pending_tenants(),
        )
        .with_migrations(mixed()),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // The model returns a server for "remote", which a schema cannot use.
        create!(Customer {
            slug: "remote",
            name: "Pending",
            isolation: "schema"
        })
        .await?;
        app.command("tenants:pending-create --count 1")
            .await
            .assert_successful();
        let claimed = Customer::pull_pending().await?.expect("the usable tenant");
        assert_eq!(claimed.slug, "ready");
        assert!(Customer::pull_pending().await?.is_none());
        app.command("tenants:check").await.assert_exit_code(1);
        Ok(())
    })
    .await
}

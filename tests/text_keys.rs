//! Tenants whose primary key is text, which may differ from another's only in case.
//!
//! MySQL compares text without regard to case by default, and so do the file systems macOS and
//! Windows use by default, so `AbC` and `abc` would share every name there.

#[path = "common/sweep.rs"]
mod sweep;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use laravel::Application;
use laravel::model::{Changes, Draft, Hooks, create, model, update};
use laravel::queue::Queueable;
use laravel::time::Timestamp;
use laravel::workflow::{Resumed, Run, Started, workflow};
use tenancy::sync::Columns;
use tenancy::testing::prelude::*;
use tenancy::{Synced, TenancyServiceProvider, Tenantable};

laravel::db::migrations!(fn central_migrations = "tests/database/text_keys");
laravel::db::migrations!(fn tenant_migrations = "tests/database/migrations/tenant");
laravel::db::migrations!(fn plan_copy_migrations = "tests/database/text_keys_tenant");

#[model(connection = "central", route_key = "slug")]
pub struct Tenant {
    pub id: String,
    pub slug: String,
    /// `down` while the tenant is down for maintenance.
    pub state: Option<String>,
    /// When the tenant closes, for `tenants:prune`.
    pub closes_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Tenantable for Tenant {}

impl tenancy::MaintenanceMode for Tenant {
    fn is_down_for_maintenance(&self) -> bool {
        self.state.as_deref() == Some("down")
    }

    async fn put_down_for_maintenance(&mut self) -> laravel::Result<()> {
        update!(self {
            state: Some("down".to_owned())
        })
        .await
    }

    async fn bring_up_from_maintenance(&mut self) -> laravel::Result<()> {
        update!(self { state: None }).await
    }
}

/// A customer's account, kept in the central database and copied into each tenant it's attached
/// to.
#[model(connection = "central")]
pub struct Account {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub plan: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Synced for Account {
    type TenantModel = Member;

    fn columns() -> Columns<Self, Member> {
        Columns::linked_by(Member::account_id)
            .column(Account::name, Member::name)
            .column(Account::email, Member::email)
    }
}

/// A tenant's copy of an account.
#[model(hooks)]
pub struct Member {
    pub id: i64,
    pub account_id: i64,
    pub name: String,
    pub email: String,
    pub role: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Hooks for Member {
    async fn creating(_: &mut Draft<Self>) -> laravel::Result<()> {
        tenancy::sync::creating::<Account>()
    }

    async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
        tenancy::sync::updating::<Account>(changes)
    }

    async fn deleting(&self) -> laravel::Result<()> {
        tenancy::sync::deleting::<Account>()
    }
}

/// A plan, kept in the central database under a text key, and copied into each tenant it's
/// attached to.
#[model(connection = "central")]
pub struct Plan {
    pub id: String,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Synced for Plan {
    type TenantModel = PlanCopy;

    fn columns() -> Columns<Self, PlanCopy> {
        Columns::linked_by(PlanCopy::plan_id).column(Plan::name, PlanCopy::name)
    }
}

/// A tenant's copy of a plan.
#[model(hooks)]
pub struct PlanCopy {
    pub id: i64,
    pub plan_id: String,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Hooks for PlanCopy {
    async fn creating(_: &mut Draft<Self>) -> laravel::Result<()> {
        tenancy::sync::creating::<Plan>()
    }

    async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
        tenancy::sync::updating::<Plan>(changes)
    }

    async fn deleting(&self) -> laravel::Result<()> {
        tenancy::sync::deleting::<Plan>()
    }
}

async fn account(name: &str) -> laravel::Result<Account> {
    create!(Account {
        name: name,
        email: format!("{}@example.com", name.to_lowercase()),
        plan: "free",
    })
    .await
}

/// The names of the accounts copied into `tenant`.
async fn members(tenant: &Tenant) -> laravel::Result<Vec<String>> {
    tenant
        .run(async {
            laravel::db::table("members")
                .order_by("name")
                .pluck("name")
                .await
        })
        .await
}

/// Waits for its tenant's `decision` token.
#[derive(Queueable)]
pub struct WaitForDecision;

#[workflow(name = "tests.text-keys.wait-for-decision")]
impl WaitForDecision {
    async fn handle(self, run: &Run) -> laravel::Result<()> {
        let _approved: bool = run.wait_for(tenancy::workflow::token("decision")).await?;

        Ok(())
    }
}

fn application() -> Application {
    application_providing(TenancyServiceProvider::<Tenant>::new().migrations(tenant_migrations()))
}

/// The keys of the tenants whose `on_ready` ran, as it was given them.
static WELCOMED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Whether `on_ready` fails.
static WELCOME_FAILS: AtomicBool = AtomicBool::new(false);

/// A recipe with no steps, whose `on_ready` writes a project into the tenant.
struct Welcome;

impl tenancy::provisioning::Provision for Welcome {
    const NAME: &'static str = "welcome";

    async fn setup(_: &tenancy::provisioning::Setup<'_>) -> laravel::Result<()> {
        Ok(())
    }

    async fn on_ready(provisioning: tenancy::provisioning::Provisioned) -> laravel::Result<()> {
        if WELCOME_FAILS.load(Ordering::SeqCst) {
            return Err(laravel::Error::msg("the welcome mail couldn't be sent"));
        }
        WELCOMED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(provisioning.tenant_key().to_owned());
        let now = laravel::now().timestamp();
        laravel::db::table("projects")
            .insert([laravel::db::values! { name: "welcomed", created_at: now, updated_at: now }])
            .await
            .map(drop)
    }
}

#[laravel::test]
async fn a_stale_value_never_closes_or_reopens_a_successor_whose_id_differs_only_in_case()
-> laravel::Result<()> {
    use laravel::time::ToSpan as _;

    if std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|isolation| isolation == "rows") {
        return Ok(());
    }
    let app = application_providing(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(tenant_migrations())
            .closing_tenants(Tenant::closes_at),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let created = create!(Tenant {
            id: "acme-AbC".to_owned(),
            slug: "acme",
        })
        .await?;
        created.create_database().await?;
        let mut stale = created.clone();
        delete(created).await?;
        // MySQL finds the successor for the stale value's primary key.
        let successor = create!(Tenant {
            id: "acme-abc".to_owned(),
            slug: "acme-successor",
        })
        .await?;
        successor.create_database().await?;
        let successor_now = async || {
            tenancy::central(async {
                Tenant::query()
                    .filter(Tenant::slug.eq("acme-successor"))
                    .use_write_connection()
                    .first()
                    .await
            })
            .await
            .map(|found| found.expect("the successor"))
        };

        assert!(stale.close_in(1.day()).await.is_err(), "not its tenant");
        assert_eq!(successor_now().await?.closes_at, None);

        // Closing on its own, the successor isn't reopened by the stale value either.
        let mut closing = successor_now().await?;
        closing.close_in(1.day()).await?;
        assert!(!stale.reopen().await?);
        assert!(successor_now().await?.closes_at.is_some());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_stale_value_never_renames_a_successor_with_its_key_whose_id_differs_only_in_case()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|isolation| isolation == "rows") {
        return Ok(());
    }
    let app = application_providing(
        TenancyServiceProvider::<Tenant>::new().migrations(tenant_migrations()),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let created = create!(Tenant {
            id: "renamed-AbC".to_owned(),
            slug: "renamed",
        })
        .await?;
        created.create_database().await?;
        let mut stale = created.clone();
        delete(created).await?;
        // The successor has the stale value's key, and on MySQL its primary key too.
        let successor = create!(Tenant {
            id: "renamed-abc".to_owned(),
            slug: "renamed",
        })
        .await?;
        successor.create_database().await?;

        let error = stale
            .rename("renamed-elsewhere")
            .await
            .expect_err("deleted");
        assert!(error.to_string().contains("it was deleted"), "{error}");
        assert_eq!(stale.id, "renamed-AbC", "still the stale value");
        let found = tenancy::central(async {
            Tenant::query()
                .filter(Tenant::id.eq("renamed-abc"))
                .use_write_connection()
                .first()
                .await
        })
        .await?
        .expect("the successor");
        assert_eq!(found.slug, "renamed", "the successor keeps its key");

        Ok(())
    })
    .await
}

/// Without `TenantAware`, so it carries the tenant that dispatched it, and starts a run for it.
#[derive(Queueable)]
struct StartWaiting;

#[laravel::queue::job]
impl StartWaiting {
    async fn handle(self) -> laravel::Result<()> {
        tenancy::workflow::start(WaitForDecision).await.map(drop)
    }
}

#[laravel::test]
async fn a_job_queued_with_an_uppercase_ulid_starts_no_run_for_a_torn_down_tenant()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|isolation| isolation == "rows") {
        return Ok(());
    }
    let app = application_providing(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(tenant_migrations())
            .deprovisioning(),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let id = "01jabcdefghjkmnpqrstvwxyz0";
        let tenant = tenant_with(id, "ulid").await?;
        tenant
            .run(async { StartWaiting.dispatch().await.map(drop) })
            .await?;
        tenant.deprovision().await?;
        // As a job queued before Laravel Rust 0.4 carries it: the ULID in uppercase.
        let upper = id.to_ascii_uppercase();
        tenancy::central(async {
            let jobs = laravel::db::table("jobs").into_query().select().await?;
            let mut carried = 0;
            for job in jobs {
                let job_id: i64 = job.try_get("id")?;
                let payload: String = job.try_get("payload")?;
                if !payload.contains(id) {
                    continue;
                }
                carried += 1;
                laravel::db::table("jobs")
                    .filter(laravel::db::col("id").eq(job_id))
                    .update(laravel::db::values! { payload: payload.replace(id, &upper) })
                    .await?;
            }
            assert_eq!(carried, 1, "the job carries the tenant");
            Ok::<_, laravel::Error>(())
        })
        .await?;

        app.command("queue:work --stop-when-empty").await;

        let runs = tenancy::central(laravel::db::table("workflow_runs").count()).await?;
        assert_eq!(runs, 0, "no run for the torn-down tenant");

        Ok(())
    })
    .await
}

/// Not on MySQL, whose tenants table here can't hold two keys that differ only in case.
#[laravel::test]
async fn two_torn_down_tenants_whose_ids_differ_only_in_case_both_stay_closed()
-> laravel::Result<()> {
    if on_mysql() || std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|mode| mode == "rows") {
        return Ok(());
    }
    let app = application_providing(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(tenant_migrations())
            .deprovisioning(),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let id = "01jabcdefghjkmnpqrstvwxyz1";
        let lower = tenant_with(id, "case-lower").await?;
        let upper = tenant_with(&id.to_ascii_uppercase(), "case-upper").await?;
        lower.deprovision().await?;
        upper.deprovision().await?;

        // Each finds its own teardown, whichever record a lookup in both cases comes to first.
        for tenant in [&lower, &upper] {
            let error = tenant.create_database().await.expect_err("closed for good");
            assert!(error.to_string().contains("closed for good"), "{error}");
        }

        Ok(())
    })
    .await
}

/// Runs on MySQL, whose tenants table here tells `pad` and `pad ` apart, as MySQL 8's default
/// collation does, while the settings table's `utf8mb4_bin` doesn't.
#[laravel::test]
async fn a_tenant_whose_key_ends_in_a_space_never_reaches_another_tenants_settings()
-> laravel::Result<()> {
    if !on_mysql() || std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|mode| mode == "rows") {
        return Ok(());
    }
    let app = application_providing(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(tenant_migrations())
            .settings(),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let pad = tenant_with("pad", "pad").await?;
        let spaced = tenant_with("pad ", "pad-spaced").await?;
        pad.settings().put("plan", "pro").await?;

        let error = spaced
            .settings()
            .get::<String>("plan")
            .await
            .expect_err("can't be told apart");
        assert!(error.to_string().contains("ends in a space"), "{error}");
        assert!(spaced.settings().put("plan", "free").await.is_err());
        assert!(spaced.settings().forget("plan").await.is_err());

        // Deleting it leaves the other tenant's settings.
        delete(spaced).await?;
        assert_eq!(
            pad.settings().get::<String>("plan").await?.as_deref(),
            Some("pro")
        );

        Ok(())
    })
    .await
}

/// Runs on MySQL. Settings and a provisioning kept before this release for a tenant whose key
/// ends in a space stay that tenant's, and go with it.
#[laravel::test]
async fn what_a_tenant_whose_key_ends_in_a_space_kept_before_stays_its_own() -> laravel::Result<()>
{
    if !on_mysql() || std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|mode| mode == "rows") {
        return Ok(());
    }
    let app = application_providing(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(tenant_migrations())
            .settings()
            .provision_with::<Welcome>(),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let pad = create!(Tenant {
            id: "pad".to_owned(),
            slug: "pad",
        })
        .await?;
        let _ = pad.provision().await?;
        app.command("queue:work --stop-when-empty").await;
        let spaced = create!(Tenant {
            id: "pad ".to_owned(),
            slug: "pad-spaced",
        })
        .await?;
        pad.settings().put("plan", "pro").await?;
        // As the earlier release kept it: a setting saved by `pad `.
        tenancy::central(async {
            laravel::db::table("tenant_settings")
                .insert([laravel::db::values! {
                    tenant_id: "pad ",
                    name: "theme",
                    value: "\"dark\"",
                }])
                .await
        })
        .await?;

        // `pad` neither reads, overwrites nor deletes it.
        assert_eq!(pad.settings().get::<String>("theme").await?, None);
        let error = pad
            .settings()
            .put("theme", "light")
            .await
            .expect_err("held by the other");
        assert!(error.to_string().contains("trailing space"), "{error}");
        assert!(!pad.settings().forget("theme").await?);

        // As the earlier release could keep it too: the provisioning both keys share kept by
        // `pad `, which isn't adopted again.
        tenancy::central(async {
            laravel::db::table("tenant_provisions")
                .filter(laravel::db::col("tenant_id").eq("pad"))
                .update(laravel::db::values! { tenant_id: "pad ", tenant_key: "pad-spaced" })
                .await
        })
        .await?;
        app.command("provisioning:adopt --tenant pad-spaced")
            .await
            .assert_error_output_contains("ends in a space");

        // Deleting `pad ` takes what it kept, and leaves `pad`'s.
        delete(spaced).await?;
        let left = tenancy::central(async {
            let settings = laravel::db::table("tenant_settings").count().await?;
            let provisions = laravel::db::table("tenant_provisions").count().await?;
            Ok::<_, laravel::Error>((settings, provisions))
        })
        .await?;
        assert_eq!(left, (1, 0), "only `pad`'s setting is left");
        app.command("provisioning:adopt --tenant pad")
            .await
            .assert_successful();
        assert_eq!(
            pad.settings().get::<String>("plan").await?.as_deref(),
            Some("pro")
        );
        pad.settings().put("theme", "light").await?;

        Ok(())
    })
    .await
}

/// A primary key longer than the package's tables hold, ending in spaces PostgreSQL and MySQL
/// would cut off to fit, is refused before anything is recorded for it.
#[laravel::test]
async fn a_primary_key_longer_than_the_packages_tables_hold_is_refused() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|mode| mode == "rows") {
        return Ok(());
    }
    let app = application_providing(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(tenant_migrations())
            .settings()
            .deprovisioning(),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let long = create!(Tenant {
            id: format!("{} ", "a".repeat(191)),
            slug: "long",
        })
        .await?;

        let error = long.deprovision().await.expect_err("too long");
        assert!(format!("{error:#}").contains("longer than"), "{error:#}");
        let error = long
            .settings()
            .put("plan", "pro")
            .await
            .expect_err("too long");
        assert!(format!("{error:#}").contains("longer than"), "{error:#}");
        let recorded = tenancy::central(laravel::db::table("tenant_deprovisions").count()).await?;
        assert_eq!(recorded, 0);

        Ok(())
    })
    .await
}

fn application_providing(provider: TenancyServiceProvider<Tenant>) -> Application {
    application_configured(provider, |builder| builder)
}

/// As [`application_providing`], configured further by `configure`.
fn application_configured(
    provider: TenancyServiceProvider<Tenant>,
    configure: impl FnOnce(
        laravel::foundation::ApplicationBuilder,
    ) -> laravel::foundation::ApplicationBuilder,
) -> Application {
    static TESTS: AtomicU32 = AtomicU32::new(0);

    let builder = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "central"),
            ("QUEUE_CONNECTION", "database"),
            ("WORKFLOW_STORE", "database"),
            ("CACHE_STORE", "memory"),
        ])
        .with_migrations(central_migrations())
        .with_providers(move |providers| {
            providers.add(provider);
        });
    let builder = configure(builder);
    let Ok(server) = std::env::var("TENANCY_TEST_SERVER") else {
        let directory = tempfile::tempdir().expect("a temporary directory").keep();
        let url = format!("sqlite://{}/central.sqlite?mode=rwc", directory.display());

        return builder.with_env("DATABASE_URL", url).create();
    };
    sweep::central_databases(&server, "tenancy_text_keys");
    let name = format!(
        "tenancy_text_keys_{}_{}",
        std::process::id(),
        TESTS.fetch_add(1, Ordering::Relaxed)
    );
    let isolation =
        std::env::var("TENANCY_TEST_ISOLATION").unwrap_or_else(|_| "database".to_owned());

    builder
        .with_env("TENANCY_ISOLATION", isolation)
        .with_env(
            "DATABASE_URL",
            format!("{}/{name}", server.trim_end_matches('/')),
        )
        .create()
}

/// Creates the tenant `acme` with the primary key `id`, and its database.
async fn acme(id: &str) -> laravel::Result<Tenant> {
    let tenant = create!(Tenant {
        id: id.to_owned(),
        slug: "acme",
    })
    .await?;
    tenant.create_database().await?;

    Ok(tenant)
}

/// Deletes the tenant and drops its database, so its key can be given to another.
async fn delete(tenant: Tenant) -> laravel::Result<()> {
    tenant.drop_database().await?;
    tenant.delete().await
}

/// Every name the package builds from the tenant's primary key.
async fn names() -> Vec<String> {
    vec![
        tenancy::cache::key("report"),
        tenancy::redis::key("report"),
        tenancy::storage::path("report"),
        tenancy::broadcast::channel("report"),
        tenancy::workflow::token("report"),
    ]
}

#[laravel::test]
async fn a_primary_key_that_differs_only_in_case_never_shares_a_name() -> laravel::Result<()> {
    let app = application();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let first = acme("AbC").await?;
        let first_names = first.run(names()).await;
        delete(first).await?;
        let second = acme("abc").await?;
        let second_names = second.run(names()).await;

        for (first, second) in first_names.iter().zip(&second_names) {
            assert!(
                !first.eq_ignore_ascii_case(second),
                "{first} and {second} are one name where case doesn't count"
            );
        }
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_later_tenant_whose_key_differs_only_in_case_never_reaches_a_waiting_run()
-> laravel::Result<()> {
    use tenancy::workflow::{start, token};

    let app = application();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // The first acme starts a run that holds the key `report` and waits for its decision.
        let first = acme("AbC").await?;
        let started = first
            .run(async { start(WaitForDecision).unique("report").await })
            .await?;
        let Started::New(waiting) = started else {
            panic!("{started:?}")
        };
        app.command("queue:work --stop-when-empty").await;
        delete(first).await?;

        // A later acme, `abc`, neither shares the key nor resumes the first acme's run.
        let second = acme("abc").await?;
        let started = second
            .run(async { start(WaitForDecision).unique("report").await })
            .await?;
        assert!(
            matches!(started, Started::New(id) if id != waiting),
            "{started:?}"
        );
        let resumed = second
            .run(async { laravel::workflow::resume(token("decision"), true).await })
            .await?;
        assert_eq!(resumed, Resumed::NotFound);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_on_ready_left_for_a_deleted_tenant_never_runs_as_one_whose_key_differs_only_in_case()
-> laravel::Result<()> {
    let app = application_providing(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(tenant_migrations())
            .provision_with::<Welcome>(),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // `AbC` is set up, and its row goes without its model's events before its `on_ready` has
        // run, so its provisioning stays behind.
        WELCOME_FAILS.store(true, Ordering::SeqCst);
        let first = create!(Tenant {
            id: "AbC".to_owned(),
            slug: "acme",
        })
        .await?;
        let _ = first.provision().await?;
        app.command("queue:work --stop-when-empty").await;
        tenancy::central(async {
            laravel::db::table("tenants")
                .filter(laravel::db::col("id").eq("AbC"))
                .delete()
                .await
        })
        .await?;
        WELCOME_FAILS.store(false, Ordering::SeqCst);

        // A later tenant, `abc`, is set up and welcomed once.
        let second = create!(Tenant {
            id: "abc".to_owned(),
            slug: "globex",
        })
        .await?;
        let _ = second.provision().await?;
        app.command("queue:work --stop-when-empty").await;
        assert_eq!(
            *WELCOMED.lock().unwrap_or_else(PoisonError::into_inner),
            ["globex"]
        );

        // `AbC`'s `on_ready`, dispatched again, never runs as `abc`, which MySQL finds for it.
        app.command("provisioning:dispatch --after=0 --notify-after=0")
            .await
            .assert_successful();
        app.command("queue:work --stop-when-empty").await;

        assert_eq!(
            *WELCOMED.lock().unwrap_or_else(PoisonError::into_inner),
            ["globex"]
        );
        let welcomed = second
            .run(async {
                laravel::db::table("projects")
                    .filter(laravel::db::col("name").eq("welcomed"))
                    .count()
                    .await
            })
            .await?;
        assert_eq!(welcomed, 1);
        let left = tenancy::central(async {
            laravel::db::table("tenant_provisions")
                .filter(laravel::db::col("tenant_id").eq("AbC"))
                .count()
                .await
        })
        .await?;
        assert_eq!(left, 0, "the deleted tenant's provisioning is forgotten");

        Ok(())
    })
    .await
}

/// Whether the database is MySQL or MariaDB, whose default collation ignores case.
fn on_mysql() -> bool {
    std::env::var("TENANCY_TEST_SERVER").is_ok_and(|server| server.starts_with("mysql"))
}

/// A deleted tenant `AbC` leaves Ada attached behind it. A later tenant `abc`, given Bob, never
/// gets Ada, and forgetting `AbC` never takes Bob from `abc`.
async fn a_deleted_tenants_attachments_stay_its_own(app: &Application) -> laravel::Result<()> {
    let first = acme("AbC").await?;
    let mut ada = account("Ada").await?;
    ada.attach(&first).await?;
    // `AbC`'s row goes without its model's events, so its attachment stays behind.
    first.drop_database().await?;
    tenancy::central(async {
        laravel::db::table("tenants")
            .filter(laravel::db::col("id").eq("AbC"))
            .delete()
            .await
    })
    .await?;

    let second = acme("abc").await?;
    let bob = account("Bob").await?;
    bob.attach(&second).await?;
    assert!(!ada.is_attached_to(&second).await?);
    assert!(ada.attached_tenants::<Tenant>().await?.is_empty());
    app.command("tenants:sync").await.assert_successful();
    assert_eq!(members(&second).await?, ["Bob"], "abc never gets AbC's Ada");

    // Ada's change reaches `AbC`'s attachment, which names no tenant now and is forgotten. `abc`
    // keeps Bob.
    update!(ada {
        name: "Ada Lovelace"
    })
    .await?;
    app.command("queue:work --stop-when-empty").await;
    assert!(bob.is_attached_to(&second).await?, "abc keeps Bob");
    assert!(ada.attached_tenants::<Tenant>().await?.is_empty());
    let left: Vec<String> = tenancy::central(async {
        laravel::db::table("tenant_resources")
            .order_by("resource_id")
            .pluck("tenant_id")
            .await
    })
    .await?;
    assert_eq!(left, ["abc"], "only abc's attachment of Bob is left");
    app.command("tenants:sync").await.assert_successful();
    assert_eq!(members(&second).await?, ["Bob"]);

    Ok(())
}

#[laravel::test]
async fn a_tenant_whose_key_differs_only_in_case_never_gets_a_deleted_tenants_synced_records()
-> laravel::Result<()> {
    let app = application_providing(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(tenant_migrations())
            .sync::<Account>(),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        a_deleted_tenants_attachments_stay_its_own(&app).await?;

        let check = app.command("tenants:check --json").await;
        assert!(
            !check.output().contains("attachments-ignore-case"),
            "{}",
            check.output()
        );
        Ok(())
    })
    .await
}

#[laravel::test]
async fn attachments_made_before_their_table_compared_case_stay_each_tenants_own()
-> laravel::Result<()> {
    if !on_mysql() {
        return Ok(());
    }
    let app = application_providing(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(tenant_migrations())
            .sync::<Account>(),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // The table as MySQL made it before 0.19, with its default collation, which ignores case.
        tenancy::central(async {
            laravel::db::manager()
                .default_connection()?
                .query(
                    "ALTER TABLE tenant_resources \
                     MODIFY resource_id varchar(191) CHARACTER SET utf8mb4 \
                     COLLATE utf8mb4_general_ci NOT NULL, \
                     MODIFY tenant_id varchar(191) CHARACTER SET utf8mb4 \
                     COLLATE utf8mb4_general_ci NOT NULL",
                )
                .statement()
                .await
        })
        .await?;
        let check = app.command("tenants:check --json").await;
        assert!(
            check.output().contains("attachments-ignore-case"),
            "{}",
            check.output()
        );

        a_deleted_tenants_attachments_stay_its_own(&app).await?;

        // The upgrade guide's migration makes it compare exactly.
        tenancy::central(async {
            laravel::db::manager()
                .default_connection()?
                .query(
                    "ALTER TABLE tenant_resources \
                     MODIFY resource varchar(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL, \
                     MODIFY resource_id varchar(191) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL, \
                     MODIFY tenant_id varchar(191) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL, \
                     MODIFY tenant_key varchar(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL",
                )
                .statement()
                .await
        })
        .await?;
        let check = app.command("tenants:check --json").await;
        assert!(
            !check.output().contains("attachments-ignore-case"),
            "{}",
            check.output()
        );

        Ok(())
    })
    .await
}

/// A key shaped like a ULID, in capitals, and the same in lowercase: text keys all the same.
const ULID_UPPER: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const ULID_LOWER: &str = "01arz3ndektsv4rrffq69g5fav";

/// Runs `sql` on the central database.
async fn alter(sql: &'static str) -> laravel::Result<()> {
    tenancy::central(async {
        laravel::db::manager()
            .default_connection()?
            .query(sql)
            .statement()
            .await
            .map(drop)
    })
    .await
}

/// Creates the tenant with the primary key `id` and the key `slug`, and its database.
async fn tenant_with(id: &str, slug: &str) -> laravel::Result<Tenant> {
    let tenant = create!(Tenant {
        id: id.to_owned(),
        slug: slug,
    })
    .await?;
    tenant.create_database().await?;

    Ok(tenant)
}

#[laravel::test]
async fn an_attachment_a_case_blind_table_would_give_another_tenant_is_refused()
-> laravel::Result<()> {
    if !on_mysql() {
        return Ok(());
    }
    let app = application_providing(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(tenant_migrations())
            .sync::<Account>(),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // Tenants whose primary keys differ only in case, both alive, and the attachments table
        // as MySQL made it before 0.19, which ignores case.
        alter(
            "ALTER TABLE tenants MODIFY id varchar(64) CHARACTER SET utf8mb4 \
             COLLATE utf8mb4_bin NOT NULL",
        )
        .await?;
        alter(
            "ALTER TABLE tenant_resources \
             MODIFY resource_id varchar(191) CHARACTER SET utf8mb4 \
             COLLATE utf8mb4_general_ci NOT NULL, \
             MODIFY tenant_id varchar(191) CHARACTER SET utf8mb4 \
             COLLATE utf8mb4_general_ci NOT NULL",
        )
        .await?;
        // Text keys, one of them shaped like a ULID: only a key of the type `Ulid` is the same
        // key in either case.
        for (upper, lower, account_name) in [("AbC", "abc", "Ada"), (ULID_UPPER, ULID_LOWER, "Bea")]
        {
            let first = tenant_with(upper, &format!("first-{account_name}").to_lowercase()).await?;
            let second =
                tenant_with(lower, &format!("second-{account_name}").to_lowercase()).await?;
            let account = account(account_name).await?;
            account.attach(&first).await?;

            // Its row would be taken for the second tenant's, and the first's attachment changed
            // instead.
            let error = account
                .attach(&second)
                .await
                .expect_err("the table can't tell the tenants apart");
            assert!(
                format!("{error:#}").contains("without regard to case"),
                "{error:#}"
            );

            app.command("tenants:sync").await.assert_successful();
            assert_eq!(members(&first).await?, [account_name]);
            assert!(members(&second).await?.is_empty());
            assert!(account.is_attached_to(&first).await?);
            assert!(!account.is_attached_to(&second).await?);
            let rows: Vec<String> = tenancy::central(async {
                laravel::db::table("tenant_resources")
                    .filter(laravel::db::col("resource_id").eq(account.id.to_string()))
                    .pluck("tenant_id")
                    .await
            })
            .await?;
            assert_eq!(rows, [upper]);
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_synced_record_found_for_another_whose_key_differs_only_in_case_is_never_copied()
-> laravel::Result<()> {
    if !on_mysql() {
        return Ok(());
    }
    let mut migrations = tenant_migrations();
    migrations.add(plan_copy_migrations());
    let app = application_providing(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(migrations)
            .sync::<Plan>(),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // Text keys, one pair shaped like a ULID: only a key of the type `Ulid` is the same key
        // in either case.
        for (old, new, slug) in [("x1", "X1", "acme"), (ULID_LOWER, ULID_UPPER, "initech")] {
            let tenant = tenant_with(&format!("id-{slug}"), slug).await?;
            let starter = create!(Plan {
                id: old.to_owned(),
                name: "Starter",
            })
            .await?;
            starter.attach(&tenant).await?;

            // The old plan goes without its model's events, so its attachment stays behind, and
            // another plan, attached to no one, is made. MySQL's default collation finds the new
            // one for the old one's key.
            tenancy::central(async {
                laravel::db::table("plans")
                    .filter(laravel::db::col("id").eq(old))
                    .delete()
                    .await
            })
            .await?;
            create!(Plan {
                id: new.to_owned(),
                name: "Globex's own plan",
            })
            .await?;
            app.command("tenants:sync").await.assert_successful();

            let copies: Vec<String> = tenant
                .run(async {
                    laravel::db::table("plan_copies")
                        .order_by("name")
                        .pluck("name")
                        .await
                })
                .await?;
            assert!(
                !copies.contains(&"Globex's own plan".to_owned()),
                "{slug}: {copies:?}"
            );
        }

        Ok(())
    })
    .await
}

#[laravel::test]
async fn renaming_a_tenant_never_moves_the_attachments_of_one_whose_key_differs_only_in_case()
-> laravel::Result<()> {
    if !on_mysql() {
        return Ok(());
    }
    let app = application_providing(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(tenant_migrations())
            .sync::<Account>(),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // Tenants whose primary keys differ only in case, both alive, and the attachments table
        // as MySQL made it before 0.19, which ignores case.
        alter(
            "ALTER TABLE tenants MODIFY id varchar(64) CHARACTER SET utf8mb4 \
             COLLATE utf8mb4_bin NOT NULL",
        )
        .await?;
        alter(
            "ALTER TABLE tenant_resources \
             MODIFY resource_id varchar(191) CHARACTER SET utf8mb4 \
             COLLATE utf8mb4_general_ci NOT NULL, \
             MODIFY tenant_id varchar(191) CHARACTER SET utf8mb4 \
             COLLATE utf8mb4_general_ci NOT NULL",
        )
        .await?;
        let first = tenant_with("AbC", "rename-first").await?;
        let mut second = tenant_with("abc", "rename-second").await?;
        let ada = account("Ada").await?;
        let bob = account("Bob").await?;
        ada.attach(&first).await?;
        bob.attach(&second).await?;

        second.rename("rename-second-two").await?;

        assert!(ada.is_attached_to(&first).await?, "AbC keeps Ada");
        assert!(bob.is_attached_to(&second).await?, "abc keeps Bob");
        assert!(!ada.is_attached_to(&second).await?);
        assert_eq!(members(&first).await?, ["Ada"]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn deleting_a_synced_record_never_ends_the_attachments_of_one_whose_key_differs_only_in_case()
-> laravel::Result<()> {
    if !on_mysql() {
        return Ok(());
    }
    let mut migrations = tenant_migrations();
    migrations.add(plan_copy_migrations());
    let app = application_providing(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(migrations)
            .sync::<Plan>(),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // Plans whose keys differ only in case, both alive, and the attachments table as MySQL
        // made it before 0.19, which ignores case.
        alter(
            "ALTER TABLE plans MODIFY id varchar(64) CHARACTER SET utf8mb4 \
             COLLATE utf8mb4_bin NOT NULL",
        )
        .await?;
        alter(
            "ALTER TABLE tenant_resources \
             MODIFY resource_id varchar(191) CHARACTER SET utf8mb4 \
             COLLATE utf8mb4_general_ci NOT NULL, \
             MODIFY tenant_id varchar(191) CHARACTER SET utf8mb4 \
             COLLATE utf8mb4_general_ci NOT NULL",
        )
        .await?;
        let acme = tenant_with("id-acme", "acme").await?;
        let globex = tenant_with("id-globex", "globex").await?;
        let starter = create!(Plan {
            id: "x1".to_owned(),
            name: "Starter",
        })
        .await?;
        let other = create!(Plan {
            id: "X1".to_owned(),
            name: "Other",
        })
        .await?;
        starter.attach(&acme).await?;
        other.attach(&globex).await?;

        other.delete().await?;
        app.command("queue:work --stop-when-empty").await;

        assert!(starter.is_attached_to(&acme).await?, "acme keeps x1");
        let copies = |tenant: Tenant| async move {
            tenant
                .run(async {
                    laravel::db::table("plan_copies")
                        .order_by("name")
                        .pluck::<String>("name")
                        .await
                })
                .await
        };
        assert_eq!(copies(acme).await?, ["Starter"]);
        assert!(copies(globex).await?.is_empty());

        Ok(())
    })
    .await
}

/// A store that compares names without case, as a MySQL table with a case-insensitive collation
/// does.
#[derive(Default)]
struct CaseBlind(laravel::cache::MemoryStore);

impl laravel::cache::Store for CaseBlind {
    async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
        self.0.get(&key.to_lowercase()).await
    }

    async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> {
        self.0.put(&key.to_lowercase(), value, ttl).await
    }

    async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> {
        self.0.add(&key.to_lowercase(), value, ttl).await
    }

    async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
        self.0.increment(&key.to_lowercase(), by).await
    }

    async fn forget(&self, key: &str) -> laravel::Result<bool> {
        self.0.forget(&key.to_lowercase()).await
    }

    async fn flush(&self) -> laravel::Result<()> {
        self.0.flush().await
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        self.0.acquire_lock(&name.to_lowercase(), owner, ttl).await
    }

    async fn lock_owner(&self, name: &str) -> laravel::Result<Option<String>> {
        self.0.lock_owner(&name.to_lowercase()).await
    }
}

#[laravel::test]
async fn case_distinct_text_ids_have_distinct_cache_names() -> laravel::Result<()> {
    use laravel::cache::Store;

    let app = application();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let store = tenancy::cache::TenantStore::new(CaseBlind::default());
        let hour = Duration::from_secs(3600);
        let first = acme("AbC").await?;
        first
            .run(async {
                store.put("report", "AbC's".to_owned(), hour).await?;
                assert!(store.acquire_lock("import", "AbC", hour).await?);
                Ok::<_, laravel::Error>(())
            })
            .await?;
        delete(first).await?;

        // A store that ignores case still keeps the second tenant's names apart from the first's.
        let second = acme("abc").await?;
        let (report, owner) = second
            .run(async {
                Ok::<_, laravel::Error>((
                    store.get("report").await?,
                    store.lock_owner("import").await?,
                ))
            })
            .await?;
        assert_eq!(report, None, "abc read what AbC cached");
        assert_eq!(owner, None, "abc found AbC's lock");

        Ok(())
    })
    .await
}

/// What the queued listener for new databases did, as `what:tenant-id`.
static SEEDED: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[laravel::event::listener(queued)]
async fn seed_later(event: laravel::event::Event<tenancy::events::DatabaseCreated>) {
    let ran = event.run(async { Ok(()) }).await;
    let what = match &ran {
        Ok(()) => "entered",
        Err(error) if error.is::<tenancy::events::StaleTenantEvent>() => "stale",
        Err(_) => "refused",
    };
    SEEDED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(format!("{what}:{}", event.tenant_id()));
}

/// Replaces the tenant `second` with one whose primary key differs only in case once `first` is
/// down, as a deletion and a sign-up between the two would.
async fn replace_on_down(
    event: laravel::event::Event<tenancy::events::MaintenanceModeEnabled>,
) -> laravel::Result<()> {
    if event.tenant_key() != "first" {
        return Ok(());
    }
    let second = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::slug.eq("second"))
            .first()
            .await
    })
    .await?
    .expect("the second tenant");
    delete(second).await?;
    let successor = create!(Tenant {
        id: "second-abc".to_owned(),
        slug: "second",
    })
    .await?;
    successor.create_database().await
}

#[laravel::test]
async fn a_successor_whose_id_differs_only_in_case_is_never_put_down() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|isolation| isolation == "rows") {
        return Ok(());
    }
    let app = application_configured(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(tenant_migrations())
            .maintenance_mode(),
        |builder| {
            builder.with_events(|events, _| {
                events.listen(replace_on_down);
            })
        },
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        for (id, slug) in [("first", "first"), ("second-AbC", "second")] {
            create!(Tenant {
                id: id.to_owned(),
                slug: slug,
            })
            .await?
            .create_database()
            .await?;
        }

        app.command("tenants:down --tenant first --tenant second")
            .await
            .assert_exit_code(1);

        // MySQL finds `second-abc` for `second-AbC`. The command selected `second-AbC`, so the
        // tenant that has its key now is left up.
        let successor = tenancy::central(async {
            Tenant::query()
                .filter(Tenant::slug.eq("second"))
                .use_write_connection()
                .first()
                .await
        })
        .await?
        .expect("the new tenant");
        assert_eq!(successor.id, "second-abc");
        assert!(!tenancy::MaintenanceMode::is_down_for_maintenance(
            &successor
        ));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_text_id_that_looks_like_a_ulid_still_matches_exactly() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|isolation| isolation == "rows") {
        return Ok(());
    }
    let app = application_configured(
        TenancyServiceProvider::<Tenant>::new().migrations(tenant_migrations()),
        |builder| {
            builder.with_events(|events, _| {
                events.listen(seed_later);
            })
        },
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // Text primary keys that would be one ULID, if the model's keys were ULIDs.
        let first = acme("01ARZ3NDEKTSV4RRFFQ69G5FAV").await?;
        delete(first).await?;
        acme("01arz3ndektsv4rrffq69g5fav").await?;

        app.command("queue:work --stop-when-empty").await;

        let seeded = SEEDED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(
            seeded,
            [
                "stale:01ARZ3NDEKTSV4RRFFQ69G5FAV",
                "entered:01arz3ndektsv4rrffq69g5fav"
            ]
        );
        Ok(())
    })
    .await
}

/// Replaces the other closed tenant, whichever `tenants:prune` reaches second, with one whose
/// primary key differs only in case and that's closed too, as a deletion and a sign-up between
/// the two would.
async fn replace_on_drop(
    event: laravel::event::Event<tenancy::events::DatabaseDropped>,
) -> laravel::Result<()> {
    static REPLACED: AtomicBool = AtomicBool::new(false);

    if REPLACED.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let others = tenancy::central(async {
        Tenant::query()
            .filter(Tenant::slug.ne(event.tenant_key()))
            .use_write_connection()
            .get()
            .await
    })
    .await?;
    let other = others.into_iter().next().expect("the other closed tenant");
    let (id, slug, closes_at) = (other.id.to_lowercase(), other.slug.clone(), other.closes_at);
    delete(other).await?;
    let successor = create!(Tenant {
        id: id,
        slug: slug,
        closes_at: closes_at,
    })
    .await?;
    successor.create_database().await
}

#[laravel::test]
async fn prune_never_deletes_a_successor_whose_id_differs_only_in_case() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|isolation| isolation == "rows") {
        return Ok(());
    }
    let app = application_configured(
        TenancyServiceProvider::<Tenant>::new()
            .migrations(tenant_migrations())
            .closing_tenants(Tenant::closes_at),
        |builder| {
            builder.with_events(|events, _| {
                events.listen(replace_on_drop);
            })
        },
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let closed = laravel::now().timestamp();
        for (id, slug) in [("first-AbC", "first"), ("second-AbC", "second")] {
            create!(Tenant {
                id: id.to_owned(),
                slug: slug,
                closes_at: Some(closed),
            })
            .await?
            .create_database()
            .await?;
        }

        app.command("tenants:prune").await;

        // MySQL finds the successor for the tenant the command listed in its place. The command
        // listed another tenant, so the successor is kept, with its database.
        let left =
            tenancy::central(async { Tenant::query().use_write_connection().get().await }).await?;
        let ids: Vec<&str> = left.iter().map(|tenant| tenant.id.as_str()).collect();
        assert_eq!(ids.len(), 1, "{ids:?}");
        assert!(ids[0].ends_with("-abc"), "{ids:?}");
        let projects = left[0]
            .run(async { laravel::db::table("projects").count().await })
            .await?;
        assert_eq!(projects, 0);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn tenant_names_match_the_lean_model_across_key_reuse() -> laravel::Result<()> {
    let app = application();
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        for line in include_str!("../proofs/tenant-names.tsv").lines() {
            let [id, key, path, channel, token] =
                line.split('\t').collect::<Vec<_>>().try_into().unwrap();
            let tenant = acme(id).await?;
            assert_eq!(tenant.run(names()).await, [key, key, path, channel, token]);
            delete(tenant).await?;
        }
        Ok(())
    })
    .await
}

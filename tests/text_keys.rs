//! Tenants whose primary key is text, which may differ from another's only in case.
//!
//! MySQL compares text without regard to case by default, and so do the file systems macOS and
//! Windows use by default, so `AbC` and `abc` would share every name there.

#[path = "common/sweep.rs"]
mod sweep;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};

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
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Tenantable for Tenant {}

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

fn application_providing(provider: TenancyServiceProvider<Tenant>) -> Application {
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

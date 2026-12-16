//! `tenants:check`, which reports what's wrong with the tenants without changing anything.

mod common;

use common::{Tenant, tenant};
use laravel::db;
use laravel::model::create;
use tenancy::testing::prelude::*;

fn mode() -> String {
    std::env::var("TENANCY_TEST_ISOLATION").unwrap_or_else(|_| "database".to_owned())
}

/// The findings `tenants:check --json` prints, as `(level, code, tenant)`.
async fn findings(app: &Application) -> (bool, Vec<(String, String, Option<String>)>) {
    let output = app.command("tenants:check --json").await;
    let json: serde_json::Value =
        serde_json::from_str(output.output()).expect("tenants:check prints JSON");
    let found = json["findings"]
        .as_array()
        .expect("a list of findings")
        .iter()
        .map(|finding| {
            (
                finding["level"].as_str().unwrap_or_default().to_owned(),
                finding["code"].as_str().unwrap_or_default().to_owned(),
                finding["tenant"].as_str().map(str::to_owned),
            )
        })
        .collect();

    (json["ok"].as_bool().expect("ok"), found)
}

fn has(
    found: &[(String, String, Option<String>)],
    level: &str,
    code: &str,
    tenant: Option<&str>,
) -> bool {
    found
        .iter()
        .any(|(l, c, t)| l == level && c == code && t.as_deref() == tenant)
}

#[laravel::test(app = common::create)]
async fn healthy_tenants_pass_the_check(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenant("acme").await?;
    tenant("globex").await?;

    app.command("tenants:check")
        .await
        .assert_successful()
        .assert_error_output_contains("Checked 2 tenant(s)");
    let (ok, found) = findings(&app).await;
    assert!(ok);
    // On PostgreSQL every role may connect to a database unless that's revoked, which is only
    // a warning.
    assert!(
        found
            .iter()
            .all(|(level, code, _)| level == "warn" && code == "role-reaches-central"),
        "{found:?}"
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn two_tenants_given_one_database_fail_the_check(app: Application) -> laravel::Result<()> {
    if mode() == "rows" {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    for slug in ["twin-a", "twin-b"] {
        create!(Tenant {
            slug: slug,
            name: slug,
            database: Some("tenant_shared".to_owned())
        })
        .await?;
    }

    app.command("tenants:check").await.assert_exit_code(1);
    let (ok, found) = findings(&app).await;
    assert!(!ok);
    assert!(has(&found, "fail", "database-shared", None), "{found:?}");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_without_its_database_fails_the_check(app: Application) -> laravel::Result<()> {
    if mode() == "rows" {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    tenant("acme").await?;
    create!(Tenant {
        slug: "unbuilt",
        name: "Unbuilt"
    })
    .await?;

    let (ok, found) = findings(&app).await;
    assert!(!ok);
    assert!(
        has(&found, "fail", "database-unreachable", Some("unbuilt")),
        "{found:?}"
    );
    assert!(
        !found
            .iter()
            .any(|(level, _, tenant)| level == "fail" && tenant.as_deref() == Some("acme"))
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_database_no_tenant_has_and_missing_migrations_are_warned_about(
    app: Application,
) -> laravel::Result<()> {
    if mode() == "rows" {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    // A tenant deleted without its database leaves the database behind.
    let gone = tenant("gone").await?;
    tenancy::central(async {
        Tenant::query()
            .filter(Tenant::id.eq(gone.id))
            .delete()
            .await
    })
    .await?;
    // And a migration that hasn't run on a tenant's database.
    acme.run(async {
        db::manager()
            .default_connection()?
            .query("DELETE FROM migrations WHERE migration LIKE '%projects%'")
            .statement()
            .await
    })
    .await?;

    let (ok, found) = findings(&app).await;
    // Neither lets a tenant reach another's data.
    assert!(ok, "{found:?}");
    assert!(has(&found, "warn", "database-orphaned", None), "{found:?}");
    assert!(
        has(&found, "warn", "migrations-pending", Some("acme")),
        "{found:?}"
    );
    app.command("tenants:check")
        .await
        .assert_successful()
        .assert_error_output_contains("only warnings");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_check_changes_nothing(app: Application) -> laravel::Result<()> {
    if mode() == "rows" {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    create!(Tenant {
        slug: "unbuilt",
        name: "Unbuilt"
    })
    .await?;

    app.command("tenants:check").await.assert_exit_code(1);
    app.command("tenants:check").await.assert_exit_code(1);
    // No database was made for it along the way, not even an empty SQLite file beside the
    // central one.
    if std::env::var("TENANCY_TEST_SERVER").is_err() {
        let central = tenancy::central(async {
            let rows = laravel::db::manager()
                .default_connection()?
                .query(laravel::db::AssertSqlSafe(
                    "select file from pragma_database_list where name = 'main'",
                ))
                .select()
                .await?;
            rows.first().expect("a row").try_get::<String>(0)
        })
        .await?;
        let directory = std::path::Path::new(&central)
            .parent()
            .expect("a directory");
        let made: Vec<_> = std::fs::read_dir(directory)?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.contains("unbuilt"))
            .collect();
        assert!(made.is_empty(), "{made:?}");
    }

    Ok(())
}

#[laravel::test(app = common::create)]
async fn settings_no_tenant_owns_are_warned_about(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    // One of `acme`'s settings, and one under a primary key no tenant has, as a deleted tenant's,
    // or a ULID still in uppercase from before Laravel Rust 0.4, would be.
    tenancy::central(async {
        for id in [acme.id.to_string().as_str(), "01KCJ5VQ7XG3M2N8P4R6T9W0YZ"] {
            db::table("tenant_settings")
                .insert(db::values! { tenant_id: id, name: "plan", value: "\"pro\"" })
                .await?;
        }

        Ok::<_, laravel::Error>(())
    })
    .await?;

    let (ok, found) = findings(&app).await;
    // Nothing reads them, so no tenant can reach them: it's only a warning.
    assert!(ok, "{found:?}");
    assert!(has(&found, "warn", "records-unowned", None), "{found:?}");

    Ok(())
}

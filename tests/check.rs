//! `tenants:check`, which reports what's wrong with the tenants without changing anything.

mod common;

use common::{Tenant, tenant};
use laravel::config::cache::StoreConfig;
use laravel::db;
use laravel::model::create;
use tenancy::Synced as _;
use tenancy::testing::prelude::*;

fn mode() -> String {
    std::env::var("TENANCY_TEST_ISOLATION").unwrap_or_else(|_| "database".to_owned())
}

/// The findings `tenants:check --json` prints, as `(level, code, tenant)`.
async fn findings(app: &Application) -> (bool, Vec<(String, String, Option<String>)>) {
    findings_of(app, "tenants:check --json").await
}

/// The findings `command`, a `tenants:check --json` with options, prints.
async fn findings_of(
    app: &Application,
    command: &str,
) -> (bool, Vec<(String, String, Option<String>)>) {
    let output = app.command(command).await;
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
    // a warning. So is leaving strict mode off, as this application does, and caching in the
    // memory store, which every tenant shares.
    assert!(
        found.iter().all(|(level, code, _)| level == "warn"
            && (code == "role-reaches-central" || code == "strict-off" || code == "cache-shared")),
        "{found:?}"
    );
    assert!(has(&found, "warn", "strict-off", None), "{found:?}");

    Ok(())
}

#[laravel::test]
async fn strict_mode_isnt_warned_about() -> laravel::Result<()> {
    let app = common::configure_with([("TENANCY_STRICT", "true")]);

    app.scope(async || {
        app.command("migrate --database central --force")
            .await
            .assert_successful();
        let (ok, found) = findings(&app).await;
        assert!(ok, "{found:?}");
        assert!(
            found.iter().all(|(_, code, _)| code != "strict-off"),
            "{found:?}"
        );

        Ok(())
    })
    .await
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

#[laravel::test(app = common::create)]
async fn attachments_made_under_another_key_are_warned_about(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    // Under `acme`'s primary key, made under a key it doesn't have, as a tenant removed without
    // its model's events leaves for a later tenant given its primary key.
    tenancy::central(async {
        db::table("tenant_resources")
            .insert(db::values! {
                resource: "accounts",
                resource_id: "1",
                tenant_id: acme.id.to_string(),
                tenant_key: "former",
            })
            .await
    })
    .await?;

    let (ok, found) = findings(&app).await;
    // They reach no tenant: it's only a warning.
    assert!(ok, "{found:?}");
    assert!(
        has(
            &found,
            "warn",
            "attachments-under-another-key",
            Some("acme")
        ),
        "{found:?}"
    );

    Ok(())
}

/// Runs only on SQLite.
#[laravel::test(app = common::create)]
async fn a_sqlite_tenants_table_that_reuses_primary_keys_is_warned_about(
    app: Application,
) -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let (_, found) = findings(&app).await;
    // `table.id()` makes the column `AUTOINCREMENT`.
    assert!(
        !has(&found, "warn", "primary-keys-reused", None),
        "{found:?}"
    );

    // Made by hand without it, however the column is written, SQLite gives a new tenant the last
    // deleted tenant's primary key.
    for (key, reused) in [
        ("id INTEGER PRIMARY KEY", true),
        ("id integer not null primary key", true),
        ("id INTEGER, PRIMARY KEY (id)", true),
        ("id BIGINT PRIMARY KEY", false),
        ("id INTEGER PRIMARY KEY AUTOINCREMENT", false),
        ("id INTEGER PRIMARY KEY /* AUTOINCREMENT later */", true),
        ("id INTEGER PRIMARY KEY DESC", false),
        ("id INTEGER PRIMARY KEY, \"AUTOINCREMENT\" TEXT", true),
        // One name each, which SQLite reads without quotes.
        ("id INTEGER PRIMARY KEY, name$AUTOINCREMENT TEXT", true),
        ("id INTEGER PRIMARY KEY, éAUTOINCREMENT TEXT", true),
    ] {
        replace_tenants_table(key, "tenants").await?;
        let (_, found) = findings(&app).await;
        assert_eq!(
            has(&found, "warn", "primary-keys-reused", None),
            reused,
            "{key}: {found:?}"
        );
    }

    // Made with a name in another case, it's still the tenants table.
    replace_tenants_table("id INTEGER PRIMARY KEY", "Tenants").await?;
    let (_, found) = findings(&app).await;
    assert!(
        has(&found, "warn", "primary-keys-reused", None),
        "{found:?}"
    );

    Ok(())
}

/// Makes the tenants table again by hand, with its primary key declared as `key`, and named
/// `name`.
async fn replace_tenants_table(key: &str, name: &str) -> laravel::Result<()> {
    tenancy::central(async {
        let central = db::manager().default_connection()?;
        for sql in [
            format!(
                "CREATE TABLE tenants_plain (slug TEXT NOT NULL UNIQUE, name TEXT NOT NULL, \
                 database TEXT, closes_at TEXT, created_at TEXT, updated_at TEXT, {key})"
            ),
            "INSERT INTO tenants_plain (id, slug, name, database, closes_at, created_at, \
             updated_at) SELECT id, slug, name, database, closes_at, created_at, updated_at \
             FROM tenants"
                .to_owned(),
            "DROP TABLE tenants".to_owned(),
            format!("ALTER TABLE tenants_plain RENAME TO {name}"),
        ] {
            central.query(db::AssertSqlSafe(sql)).statement().await?;
        }

        Ok(())
    })
    .await
}

/// The codes of the cache findings `tenants:check` reports with `env`.
async fn cache_codes<const N: usize>(
    env: [(&'static str, &'static str); N],
) -> laravel::Result<Vec<String>> {
    Ok(cache_findings(common::configure().with_envs(env))
        .await?
        .into_iter()
        .map(|(code, _)| code)
        .collect())
}

/// The cache warnings `tenants:check` gives the application, as `(code, message)`.
async fn cache_findings(
    builder: laravel::foundation::ApplicationBuilder,
) -> laravel::Result<Vec<(String, String)>> {
    let app = common::create_from(builder);
    app.scope(async || {
        app.command("migrate --database central --force")
            .await
            .assert_successful();
        let output = app.command("tenants:check --json").await;
        let json: serde_json::Value =
            serde_json::from_str(output.output()).expect("tenants:check prints JSON");
        // Only warnings: a shared cache is the application's to key, as the docs say.
        assert_eq!(json["ok"], true, "{json}");

        Ok(json["findings"]
            .as_array()
            .expect("a list of findings")
            .iter()
            .filter(|finding| finding["level"] == "warn")
            .filter_map(|finding| {
                let code = finding["code"].as_str()?;
                code.starts_with("cache-").then(|| {
                    (
                        code.to_owned(),
                        finding["message"].as_str().unwrap_or_default().to_owned(),
                    )
                })
            })
            .collect())
    })
    .await
}

#[laravel::test]
async fn a_cache_store_every_tenant_shares_is_warned_about() -> laravel::Result<()> {
    assert_eq!(
        cache_codes([("CACHE_STORE", "memory")]).await?,
        ["cache-shared"]
    );

    Ok(())
}

#[laravel::test]
async fn a_tenant_store_default_gets_only_the_queue_lock_warning() -> laravel::Result<()> {
    for store in ["tenant-memory", "tenant-database"] {
        let findings = cache_findings(common::configure().with_env("CACHE_STORE", store)).await?;
        let codes: Vec<&str> = findings.iter().map(|(code, _)| code.as_str()).collect();
        assert_eq!(codes, ["cache-tenant-queue-locks"], "{store}: {findings:?}");
    }

    Ok(())
}

#[laravel::test]
async fn the_checker_recognizes_drivers_even_under_other_names() -> laravel::Result<()> {
    let findings = cache_findings(
        common::configure()
            .with_env("CACHE_STORE", "shared")
            .with_config(|config, _| {
                config
                    .cache
                    .add_store("shared", StoreConfig::custom("TENANT-DATABASE"));
            }),
    )
    .await?;
    let codes: Vec<&str> = findings.iter().map(|(code, _)| code.as_str()).collect();
    assert_eq!(codes, ["cache-tenant-queue-locks"]);
    assert!(findings[0].1.contains("`shared`"), "{}", findings[0].1);

    Ok(())
}

#[laravel::test]
async fn renaming_a_raw_store_does_not_hide_its_warning() -> laravel::Result<()> {
    let findings = cache_findings(
        common::configure()
            .with_env("CACHE_STORE", "tenant-cache")
            .with_config(|config, _| {
                config.cache.add_store("tenant-cache", StoreConfig::Memory);
            }),
    )
    .await?;
    let codes: Vec<&str> = findings.iter().map(|(code, _)| code.as_str()).collect();
    assert_eq!(codes, ["cache-shared"]);
    assert!(
        findings[0].1.contains("`tenant-memory`"),
        "{}",
        findings[0].1
    );

    Ok(())
}

#[laravel::test]
async fn the_checker_warns_once_for_a_tenant_default_even_through_failover() -> laravel::Result<()>
{
    let codes = cache_findings(
        common::configure()
            .with_env("CACHE_STORE", "scoped")
            .with_config(|config, _| {
                config.cache.add_store(
                    "scoped",
                    StoreConfig::failover(["tenant-database", "tenant-memory"]),
                );
            }),
    )
    .await?;
    let codes: Vec<&str> = codes.iter().map(|(code, _)| code.as_str()).collect();
    assert_eq!(codes, ["cache-tenant-queue-locks"]);

    Ok(())
}

#[laravel::test]
async fn a_tenant_store_used_by_name_alone_gets_no_queue_lock_warning() -> laravel::Result<()> {
    // The default is Laravel's memory store; the tenant stores are only there to use by name.
    let codes = cache_codes([("CACHE_STORE", "memory")]).await?;
    assert_eq!(codes, ["cache-shared"]);

    Ok(())
}

#[laravel::test]
async fn a_custom_driver_is_warned_about_as_unverified() -> laravel::Result<()> {
    let findings = cache_findings(
        common::configure()
            .with_env("CACHE_STORE", "reports")
            .with_config(|config, _| {
                config
                    .cache
                    .add_store("reports", StoreConfig::custom("reports"));
            })
            .with_services(|app| {
                app.cache().extend("reports", |_app, _definition| async {
                    Ok(laravel::cache::MemoryStore::default())
                });
            }),
    )
    .await?;
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].0, "cache-shared");
    assert!(
        findings[0].1.contains("could not verify"),
        "{}",
        findings[0].1
    );

    Ok(())
}

#[laravel::test]
async fn a_database_cache_store_is_warned_about_only_where_tenants_share_it() -> laravel::Result<()>
{
    let codes = cache_codes([("CACHE_STORE", "database")]).await?;
    if mode() == "rows" {
        // Every tenant's cache is in the one central table.
        assert_eq!(codes, ["cache-shared"]);
    } else {
        assert!(codes.is_empty(), "{codes:?}");
    }

    Ok(())
}

#[laravel::test]
async fn a_database_cache_store_pinned_to_one_connection_is_warned_about() -> laravel::Result<()> {
    let codes = cache_codes([
        ("CACHE_STORE", "database"),
        ("DB_CACHE_CONNECTION", "central"),
        ("DB_CACHE_LOCK_CONNECTION", "central"),
    ])
    .await?;
    if mode() == "rows" {
        assert_eq!(codes, ["cache-shared"]);
    } else {
        assert_eq!(codes, ["cache-pinned", "cache-locks-pinned"]);
    }

    Ok(())
}

#[laravel::test]
async fn a_cache_that_fails_over_to_a_shared_store_is_warned_about() -> laravel::Result<()> {
    // Laravel's `failover` store tries `database`, then `memory`.
    let codes = cache_codes([("CACHE_STORE", "failover")]).await?;
    if mode() == "rows" {
        assert_eq!(codes, ["cache-shared", "cache-shared"]);
    } else {
        assert_eq!(codes, ["cache-failover-shared"]);
    }

    Ok(())
}

#[laravel::test]
async fn a_failover_caches_locks_are_warned_about_only_in_its_first_store() -> laravel::Result<()> {
    if mode() == "rows" {
        return Ok(());
    }
    // Laravel's `failover` store tries `database`, then `memory`, and keeps every lock in
    // `database`.
    let found = cache_findings(common::configure().with_envs([
        ("CACHE_STORE", "failover"),
        ("DB_CACHE_LOCK_CONNECTION", "central"),
    ]))
    .await?;
    let codes: Vec<&str> = found.iter().map(|(code, _)| code.as_str()).collect();
    assert_eq!(codes, ["cache-locks-pinned", "cache-failover-shared"]);
    assert!(!found[1].1.contains("unique-job"), "{}", found[1].1);

    // With memory first, the locks are in memory, and the database store's lock connection
    // holds none.
    let builder = common::configure()
        .with_envs([
            ("CACHE_STORE", "resilient"),
            ("DB_CACHE_LOCK_CONNECTION", "central"),
        ])
        .with_config(|config, _| {
            config.cache.add_store(
                "resilient",
                laravel::config::cache::StoreConfig::failover(["memory", "database"]),
            );
        });
    let found = cache_findings(builder).await?;
    let codes: Vec<&str> = found.iter().map(|(code, _)| code.as_str()).collect();
    assert_eq!(codes, ["cache-shared"]);
    assert!(found[0].1.contains("unique-job locks"), "{}", found[0].1);

    Ok(())
}

#[laravel::test]
async fn unpinning_a_cache_store_says_where_unique_jobs_keep_their_locks() -> laravel::Result<()> {
    if mode() == "rows" {
        return Ok(());
    }
    let found = cache_findings(common::configure().with_envs([
        ("CACHE_STORE", "database"),
        ("DB_CACHE_CONNECTION", "central"),
    ]))
    .await?;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "cache-pinned");
    assert!(
        found[0].1.contains("DB_CACHE_LOCK_CONNECTION"),
        "{}",
        found[0].1
    );

    Ok(())
}

#[laravel::test]
async fn a_cache_store_you_define_is_told_how_to_change_it_in_code() -> laravel::Result<()> {
    if mode() == "rows" {
        return Ok(());
    }
    let builder = common::configure()
        .with_env("CACHE_STORE", "reports")
        .with_config(|config, _| {
            config.cache.add_store(
                "reports",
                laravel::config::cache::DatabaseStore::new().connection("central"),
            );
        });
    let found = cache_findings(builder).await?;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "cache-pinned");
    // Laravel reads `DB_CACHE_*` for its own `database` store only.
    assert!(
        found[0].1.contains(r#"`.connection("central")`"#),
        "{}",
        found[0].1
    );
    assert!(
        found[0].1.contains(r#"`.lock_connection("central")`"#),
        "{}",
        found[0].1
    );
    assert!(!found[0].1.contains("DB_CACHE"), "{}", found[0].1);

    // Laravel's own `database` store set up again in code may have been changed either way.
    let builder = common::configure()
        .with_env("CACHE_STORE", "database")
        .with_config(|config, _| {
            config.cache.add_store(
                "database",
                laravel::config::cache::DatabaseStore::new().connection("central"),
            );
        });
    let found = cache_findings(builder).await?;
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].1.contains("DB_CACHE_CONNECTION"), "{}", found[0].1);
    assert!(
        found[0].1.contains(r#"`.connection("central")`"#),
        "{}",
        found[0].1
    );

    Ok(())
}

#[laravel::test]
async fn a_cache_table_named_with_its_schema_is_warned_about() -> laravel::Result<()> {
    if mode() != "schema" {
        return Ok(());
    }
    let codes = cache_codes([
        ("CACHE_STORE", "database"),
        ("DB_CACHE_TABLE", "shared.cache"),
    ])
    .await?;
    assert_eq!(codes, ["cache-pinned"]);
    let found = cache_findings(common::configure().with_envs([
        ("CACHE_STORE", "database"),
        ("DB_CACHE_LOCK_TABLE", "shared.cache_locks"),
    ]))
    .await?;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "cache-locks-pinned");
    // The schema picks no connection, which unique jobs' locks need.
    assert!(
        found[0].1.contains("DB_CACHE_LOCK_CONNECTION"),
        "{}",
        found[0].1
    );
    // Pinned by both, the warning names both changes.
    let found = cache_findings(common::configure().with_envs([
        ("CACHE_STORE", "database"),
        ("DB_CACHE_CONNECTION", "central"),
        ("DB_CACHE_TABLE", "shared.cache"),
    ]))
    .await?;
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].1.contains("DB_CACHE_CONNECTION"), "{}", found[0].1);
    assert!(found[0].1.contains("DB_CACHE_TABLE"), "{}", found[0].1);
    // Without a schema, each tenant's table is in its own.
    let codes = cache_codes([("CACHE_STORE", "database"), ("DB_CACHE_TABLE", "cache")]).await?;
    assert!(codes.is_empty(), "{codes:?}");

    Ok(())
}

/// Runs `sql` on the tenant's database.
async fn on_tenant(tenant: &Tenant, sql: &'static str) -> laravel::Result<()> {
    tenant
        .run(async {
            db::manager()
                .default_connection()?
                .query(sql)
                .statement()
                .await
                .map(drop)
        })
        .await
}

#[laravel::test(app = common::create)]
async fn requiring_migrations_fails_the_check_for_a_tenant_with_one_pending(
    app: Application,
) -> laravel::Result<()> {
    if mode() == "rows" {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    tenant("globex").await?;
    app.command("tenants:check --require-migrated")
        .await
        .assert_successful();

    let acme = tenant("acme").await?;
    on_tenant(
        &acme,
        "DELETE FROM migrations WHERE migration LIKE '%projects%'",
    )
    .await?;

    // Without the option it's a warning, as before.
    let (ok, found) = findings(&app).await;
    assert!(ok, "{found:?}");
    assert!(
        has(&found, "warn", "migrations-pending", Some("acme")),
        "{found:?}"
    );
    // With it, the check fails for that tenant alone, and other warnings stay warnings.
    let (ok, found) = findings_of(&app, "tenants:check --require-migrated --json").await;
    assert!(!ok, "{found:?}");
    assert!(
        has(&found, "fail", "migrations-pending", Some("acme")),
        "{found:?}"
    );
    assert!(
        !found
            .iter()
            .any(|(_, _, tenant)| tenant.as_deref() == Some("globex")),
        "{found:?}"
    );
    assert!(has(&found, "warn", "strict-off", None), "{found:?}");
    assert!(
        found
            .iter()
            .all(|(level, code, _)| level == "warn" || code == "migrations-pending"),
        "{found:?}"
    );
    app.command("tenants:check --require-migrated")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("migrations-pending");

    // The check changed nothing: the migration is still pending.
    let (_, found) = findings(&app).await;
    assert!(
        has(&found, "warn", "migrations-pending", Some("acme")),
        "{found:?}"
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_migration_history_that_cant_be_read_is_told_apart_from_a_pending_one(
    app: Application,
) -> laravel::Result<()> {
    if mode() == "rows" {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    on_tenant(
        &acme,
        "ALTER TABLE migrations RENAME COLUMN migration TO name",
    )
    .await?;

    let (ok, found) = findings(&app).await;
    assert!(ok, "{found:?}");
    assert!(
        has(&found, "warn", "migrations-unverified", Some("acme")),
        "{found:?}"
    );
    assert!(
        !has(&found, "warn", "migrations-pending", Some("acme")),
        "{found:?}"
    );
    let (ok, found) = findings_of(&app, "tenants:check --require-migrated --json").await;
    assert!(!ok, "{found:?}");
    assert!(
        has(&found, "fail", "migrations-unverified", Some("acme")),
        "{found:?}"
    );

    Ok(())
}

#[laravel::test]
async fn the_check_reads_its_records_from_the_writer_when_a_replica_is_behind()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        // Shown with SQLite files for the replica. The lookups are the same on every server.
        return Ok(());
    }
    let (builder, replica) = common::Replica::of(common::configure());
    let app = common::create_from(builder);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let mut acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let ada = create!(common::Account {
            name: "Ada",
            email: "ada@example.com",
            plan: "free",
        })
        .await?;
        ada.attach(&acme).await?;
        globex.settings().put("plan", "pro").await?;
        replica.fall_behind().await?;

        // Both succeed on the writer; the replica still has the attachment under the old key
        // and the deleted tenant's setting.
        acme.rename("acme-corp").await?;
        globex.drop_database().await?;
        globex.delete().await?;

        let (_, found) = findings(&app).await;
        let codes: Vec<&str> = found.iter().map(|(_, code, _)| code.as_str()).collect();
        assert!(
            !codes.contains(&"attachments-under-another-key"),
            "{found:?}"
        );
        assert!(!codes.contains(&"records-unowned"), "{found:?}");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn strict_workers_need_cache_values_outside_the_tenant_even_with_named_locks()
-> laravel::Result<()> {
    for store in ["database", "tenant-memory", "tenant-database"] {
        let found = cache_findings(common::configure().with_envs([
            ("TENANCY_STRICT", "true"),
            ("CACHE_STORE", store),
            ("DB_CACHE_LOCK_CONNECTION", "central"),
        ]))
        .await?;
        let message = found
            .iter()
            .find(|(code, _)| code == "cache-queue-signals")
            .unwrap_or_else(|| panic!("{store}: {found:?}"));
        for operation in [
            "queue:restart",
            "queue:pause",
            "queue:continue",
            "max_errors",
        ] {
            assert!(message.1.contains(operation), "{}", message.1);
        }
    }
    let pinned = cache_codes([
        ("TENANCY_STRICT", "true"),
        ("CACHE_STORE", "database"),
        ("DB_CACHE_CONNECTION", "central"),
    ])
    .await?;
    assert!(!pinned.iter().any(|code| code == "cache-queue-signals"));
    Ok(())
}

#[laravel::test]
async fn a_worker_signal_warning_follows_the_default_through_failover() -> laravel::Result<()> {
    let found = cache_findings(
        common::configure()
            .with_envs([("TENANCY_STRICT", "true"), ("CACHE_STORE", "workers")])
            .with_config(|config, _| {
                config
                    .cache
                    .add_store("nested", StoreConfig::failover(["tenant-memory"]));
                config.cache.add_store(
                    "workers",
                    StoreConfig::failover(["nested", "tenant-database"]),
                );
            }),
    )
    .await?;
    assert_eq!(
        found
            .iter()
            .filter(|(code, _)| code == "cache-queue-signals")
            .count(),
        1
    );
    Ok(())
}

#[laravel::test(app = common::create)]
async fn resource_measurements_are_opt_in_and_do_not_create_missing_databases(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    tenant("ready").await?;
    create!(Tenant {
        slug: "absent",
        name: "Missing"
    })
    .await?;
    let ordinary = app.command("tenants:check --json").await;
    assert!(
        serde_json::from_str::<serde_json::Value>(ordinary.output())?
            .get("resources")
            .is_none()
    );
    let report = app.command("tenants:check --resources --json").await;
    let json: serde_json::Value = serde_json::from_str(report.output())?;
    let samples = json["resources"]
        .as_array()
        .expect("resources for each tenant");
    assert_eq!(samples.len(), 2);
    let ready = samples
        .iter()
        .find(|s| s["tenant"] == "ready")
        .expect("ready");
    assert!(
        ready["storage_bytes"].as_i64().is_some_and(|size| size > 0),
        "{ready}"
    );
    assert_eq!(ready["local_leases"], 0);
    if mode() == "schema"
        || !std::env::var("TENANCY_TEST_SERVER")
            .unwrap_or_default()
            .starts_with("postgres")
    {
        assert!(ready["database_sessions"].is_null());
    } else {
        assert!(ready["database_sessions"].as_i64().is_some());
    }
    let absent = samples
        .iter()
        .find(|s| s["tenant"] == "absent")
        .expect("missing");
    assert!(absent["storage_bytes"].is_null());
    assert!(!json["resources"].to_string().contains("://"));
    assert!(!findings(&app).await.0);
    Ok(())
}

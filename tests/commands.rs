mod common;

use common::{Project, Tenant};
use laravel::model::{create, update};
use tenancy::HasPending as _;
use tenancy::testing::prelude::*;

// A package's tenant migrations, as a dependency would expose them.
laravel::db::migrations!(fn billing_tenant_migrations = "tests/database/provisioning_later");

#[laravel::test(app = common::create)]
async fn tenants_are_listed_with_their_databases(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    create!(Tenant {
        slug: "acme",
        name: "Acme"
    })
    .await?;

    app.command("tenants:list")
        .await
        .assert_successful()
        .assert_output_contains("acme")
        .assert_output_contains("_acme");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn every_tenant_is_migrated(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = create!(Tenant {
        slug: "acme",
        name: "Acme"
    })
    .await?;
    let globex = create!(Tenant {
        slug: "globex",
        name: "Globex"
    })
    .await?;

    app.command("tenants:migrate")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: ran 5 migration(s).")
        .assert_error_output_contains("globex: ran 5 migration(s).");
    app.command("tenants:migrate --tenant acme")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: nothing to migrate.");

    assert_eq!(acme.run(async { Project::query().count().await }).await?, 0);
    assert_eq!(
        globex.run(async { Project::query().count().await }).await?,
        0
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenants_database_can_be_dropped(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;

    acme.drop_database().await?;
    acme.create_database().await?;

    assert_eq!(acme.run(async { Project::query().count().await }).await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_skipped_tenant_keeps_its_database(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    let globex = common::tenant("globex").await?;
    for tenant in [&acme, &globex] {
        tenant
            .run(async { create!(Project { name: "Rocket" }).await })
            .await?;
    }

    app.command("tenants:migrate-fresh --skip-tenant globex")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: rebuilt")
        .assert_error_output_missing("globex");

    assert_eq!(acme.run(async { Project::query().count().await }).await?, 0);
    assert_eq!(
        globex.run(async { Project::query().count().await }).await?,
        1
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn skipping_a_tenant_that_doesnt_exist_runs_nothing(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;

    // A typo must not leave the tenant it meant to protect in the run. Nor may a key in the
    // wrong case, which a database that compares without case would find, but not skip.
    for key in ["acmee", "ACME"] {
        app.command(&format!("tenants:migrate-fresh --skip-tenant {key}"))
            .await
            .assert_failed()
            .assert_error_output_contains(&format!("there's no tenant `{key}` to skip"));
    }
    // Naming the tenants to run for and the ones to skip at once is a mistake.
    app.command("tenants:migrate-fresh --tenant acme --skip-tenant acme")
        .await
        .assert_failed();

    assert_eq!(acme.run(async { Project::query().count().await }).await?, 1);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_goes_down_for_maintenance_and_comes_back_up(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    let globex = common::tenant("globex").await?;

    app.command("tenants:down --tenant acme")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: down.");
    app.get("/whoami")
        .for_tenant(&acme)
        .await
        .assert_service_unavailable();
    app.get("/whoami").for_tenant(&globex).await.assert_ok();

    app.command("tenants:up --tenant acme")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: up.");
    app.get("/whoami").for_tenant(&acme).await.assert_ok();

    Ok(())
}

#[laravel::test(app = common::create)]
async fn pending_tenants_are_kept_ready_and_cleared(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    common::tenant("acme").await?;

    app.command("tenants:pending-create --count 2")
        .await
        .assert_successful();
    app.command("tenants:pending-create --count 2")
        .await
        .assert_successful()
        .assert_error_output_contains("There are 2 pending tenants already.");
    let pending = Tenant::query()
        .filter(Tenant::name.eq("Pending"))
        .get()
        .await?;
    assert_eq!(pending.len(), 2);
    for tenant in &pending {
        // The database is built, and the tenant takes no requests while it waits.
        assert_eq!(
            tenant.run(async { Project::query().count().await }).await?,
            0
        );
        app.get("/whoami")
            .for_tenant(tenant)
            .await
            .assert_not_found();
    }

    // Two customers sign up at once, and each gets a tenant of their own.
    let (first, second) = futures_util::join!(Tenant::pull_pending(), Tenant::pull_pending());
    let (mut first, second) = (first?.expect("a tenant"), second?.expect("a tenant"));
    assert_ne!(first.slug, second.slug);
    assert!(Tenant::pull_pending().await?.is_none());
    // One is cleared again, as if its sign-up were abandoned, and the other is kept.
    update!(first { name: "Pending" }).await?;
    let claimed = second;

    app.command("tenants:pending-clear")
        .await
        .assert_successful()
        .assert_error_output_contains(&format!("{}: deleted.", first.slug));
    let mut left: Vec<String> = Tenant::query()
        .get()
        .await?
        .into_iter()
        .map(|tenant| tenant.slug)
        .collect();
    left.sort();
    assert_eq!(left, ["acme".to_owned(), claimed.slug.clone()]);

    Ok(())
}

/// Runs only on SQLite, which the dump in `tests/database/schema` is written for.
#[laravel::test]
async fn a_new_tenants_database_is_built_from_the_dump() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        return Ok(());
    }
    let app = common::create_from(
        common::configure().with_schema(laravel::db::schema!("tests/database/schema")),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = common::tenant("acme").await?;

        let built = acme
            .run(async {
                laravel::db::manager()
                    .default_connection()?
                    .query("SELECT count(*) FROM from_the_dump")
                    .select()
                    .await
            })
            .await;
        assert!(
            built.is_ok(),
            "the tenant's database wasn't built from the dump"
        );
        // The record the dump held is gone, and the database is recorded as the tenant's own.
        let recorded: Vec<String> = acme
            .run(async {
                let rows = laravel::db::manager()
                    .default_connection()?
                    .query("SELECT tenant_id FROM tenancy_identity")
                    .select()
                    .await?;
                rows.iter()
                    .map(|row| row.try_get::<String>(0))
                    .collect::<laravel::Result<_>>()
            })
            .await?;
        assert_eq!(recorded, [acme.id.to_string()]);
        // The migrations the dump records don't run again, and the database works.
        assert_eq!(acme.migrate().await?, 0);
        assert_eq!(acme.run(async { Project::query().count().await }).await?, 0);

        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn tenants_databases_are_dropped_and_their_rows_kept(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    let globex = common::tenant("globex").await?;
    for tenant in [&acme, &globex] {
        tenant
            .run(async { create!(Project { name: "Rocket" }).await })
            .await?;
    }

    app.command("tenants:drop --skip-tenant globex")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: dropped.")
        .assert_error_output_missing("globex");

    // acme's database is gone with its data, and its row is still there to build it again.
    assert_eq!(Tenant::query().count().await?, 2);
    acme.create_database().await?;
    assert_eq!(acme.run(async { Project::query().count().await }).await?, 0);
    assert_eq!(
        globex.run(async { Project::query().count().await }).await?,
        1
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_pending_tenant_isnt_handed_out_before_its_database_is_built(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // The row exists, as it does while `tenants:pending-create` is still building the database.
    let pending = Tenant::create_pending().await?;

    assert!(Tenant::pull_pending().await?.is_none());

    pending.create_database().await?;
    let pulled = Tenant::pull_pending().await?.expect("a built tenant");
    assert_eq!(pulled.slug, pending.slug);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn every_tenant_is_seeded(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    let globex = common::tenant("globex").await?;

    app.command("tenants:seed --tenant acme")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: seeded.");

    assert_eq!(acme.run(common::names()).await?, ["Welcome"]);
    assert!(globex.run(common::names()).await?.is_empty());
    assert!(common::names().await?.is_empty());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenants_database_is_rebuilt_and_seeded(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;

    app.command("tenants:migrate-fresh --seed")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: rebuilt, ran 5 migration(s).");

    assert_eq!(acme.run(common::names()).await?, ["Welcome"]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_migration_is_made_in_the_tenant_directory(
    app: Application,
) -> laravel::Result<()> {
    let directory = laravel::config()
        .app
        .base_path
        .join("database/migrations/tenant");

    app.command("make:tenant-migration create_invoices_table")
        .await
        .assert_successful();

    let made: Vec<_> = std::fs::read_dir(&directory)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    let contents = made
        .first()
        .map(std::fs::read_to_string)
        .transpose()?
        .unwrap_or_default();
    std::fs::remove_dir_all(laravel::config().app.base_path.join("database"))?;

    assert_eq!(made.len(), 1);
    assert!(
        made[0]
            .to_string_lossy()
            .ends_with("_create_invoices_table.rs")
    );
    assert!(contents.contains(".create(\"invoices\", |table| {"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_with_a_reserved_key_is_pointed_out(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // A tenant given its key before the key was reserved.
    create!(Tenant {
        slug: "status",
        name: "status"
    })
    .await?;

    app.command("tenants:list")
        .await
        .assert_successful()
        .assert_output_contains("status")
        .assert_error_output_contains("have reserved keys")
        .assert_error_output_contains("or header: status.");

    Ok(())
}

/// Runs `sql` on the tenant's database.
async fn on_tenant(tenant: &Tenant, sql: &'static str) -> laravel::Result<()> {
    tenant
        .run(async {
            laravel::db::manager()
                .default_connection()?
                .query(sql)
                .statement()
                .await
                .map(drop)
        })
        .await
}

/// Leaves the tenant's projects migration to run again, over a table that's still there, so it
/// fails.
async fn break_migrations(tenant: &Tenant) -> laravel::Result<()> {
    on_tenant(
        tenant,
        "DELETE FROM migrations WHERE migration LIKE '%projects%'",
    )
    .await
}

/// Takes the tenant's projects table away with its migration, so migrating builds it again.
async fn unmigrate(tenant: &Tenant) -> laravel::Result<()> {
    on_tenant(tenant, "DROP TABLE projects").await?;
    on_tenant(
        tenant,
        "DELETE FROM migrations WHERE migration LIKE '%projects%'",
    )
    .await
}

/// Whether the tenant's projects migration has run.
async fn has_projects(tenant: &Tenant) -> laravel::Result<bool> {
    let rows = tenant
        .run(async {
            laravel::db::manager()
                .default_connection()?
                .query("SELECT COUNT(*) FROM migrations WHERE migration LIKE '%projects%'")
                .select()
                .await
        })
        .await?;
    let count: i64 = rows.first().expect("a count").try_get(0)?;

    Ok(count == 1)
}

#[laravel::test(app = common::create)]
async fn a_rollout_stops_when_a_tenant_tried_first_fails(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let canary = common::tenant("canary").await?;
    let globex = common::tenant("globex").await?;
    let initech = common::tenant("initech").await?;
    break_migrations(&canary).await?;
    unmigrate(&globex).await?;
    unmigrate(&initech).await?;

    app.command("tenants:migrate --first canary --chunk 1 --force")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("weren't migrated");

    // Nobody after the tenant tried first was touched.
    assert!(!has_projects(&globex).await?);
    assert!(!has_projects(&initech).await?);

    // Once it's fixed, the same rollout reaches everyone.
    on_tenant(&canary, "DROP TABLE projects").await?;
    app.command("tenants:migrate --first canary --chunk 1 --force")
        .await
        .assert_successful();
    for tenant in [&canary, &globex, &initech] {
        assert!(has_projects(tenant).await?);
    }

    Ok(())
}

#[laravel::test(app = common::create)]
async fn requiring_migrations_names_the_tenants_a_stopped_rollout_left_behind(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let canary = common::tenant("canary").await?;
    let globex = common::tenant("globex").await?;
    break_migrations(&canary).await?;
    unmigrate(&globex).await?;
    app.command("tenants:migrate --first canary --force")
        .await
        .assert_exit_code(1);

    let output = app.command("tenants:check --require-migrated --json").await;
    output.assert_exit_code(1);
    let json: serde_json::Value = serde_json::from_str(output.output()).expect("JSON");
    let mut pending: Vec<&str> = json["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .filter(|finding| finding["code"] == "migrations-pending" && finding["level"] == "fail")
        .filter_map(|finding| finding["tenant"].as_str())
        .collect();
    pending.sort_unstable();
    assert_eq!(pending, ["canary", "globex"], "{json}");
    assert_eq!(json["ok"], false);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_rollout_stops_after_the_first_group_with_a_failure(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let fine = common::tenant("fine").await?;
    let broken = common::tenant("broken").await?;
    let waiting = common::tenant("waiting").await?;
    unmigrate(&fine).await?;
    break_migrations(&broken).await?;
    unmigrate(&waiting).await?;

    app.command("tenants:migrate --tenant fine --tenant broken --tenant waiting --chunk 2 --force")
        .await
        .assert_exit_code(1);

    // The group with the failure ran in full, and the group after it didn't run.
    assert!(has_projects(&fine).await?);
    assert!(!has_projects(&waiting).await?);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_rollout_refuses_a_first_tenant_it_wouldnt_migrate(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    common::tenant("globex").await?;
    unmigrate(&acme).await?;

    // A typo, or a tenant the run leaves out, would otherwise send the migration to everyone
    // without trying it anywhere first.
    app.command("tenants:migrate --first acmee --force")
        .await
        .assert_exit_code(1);
    app.command("tenants:migrate --first acme --skip-tenant acme --force")
        .await
        .assert_exit_code(1);
    app.command("tenants:migrate --chunk 0 --force")
        .await
        .assert_exit_code(2);
    assert!(!has_projects(&acme).await?);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_rollout_plan_lists_its_stages_and_changes_nothing(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let mut built = Vec::new();
    for slug in ["first", "second", "acme", "globex", "skipped"] {
        let tenant = common::tenant(slug).await?;
        unmigrate(&tenant).await?;
        built.push(tenant);
    }
    // And one whose database was never made.
    create!(Tenant {
        slug: "unbuilt",
        name: "Unbuilt"
    })
    .await?;
    // An update moves a row to the end of a PostgreSQL table, where a listing without an order
    // would find it last.
    tenancy::central(async {
        laravel::db::manager()
            .default_connection()?
            .query("UPDATE tenants SET name = 'Acme, renamed' WHERE slug = 'acme'")
            .statement()
            .await
            .map(drop)
    })
    .await?;

    let output = app
        .command(
            "tenants:migrate --first second --first first --first second --skip-tenant skipped \
             --chunk 2 --seed --plan",
        )
        .await;
    output.assert_successful();
    let lines: Vec<&str> = output
        .output()
        .lines()
        .filter(|line| line.starts_with("Stage "))
        .collect();
    // The tenants named first, once each and in the order given, then the rest two at a time,
    // with the last group partial.
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!(lines[0], "Stage 1 (first): second");
    assert_eq!(lines[1], "Stage 2 (first): first");
    // The rest go by primary key, so the groups are the same from one run to the next.
    assert_eq!(lines[2], "Stage 3: acme, globex");
    assert_eq!(lines[3], "Stage 4: unbuilt");
    output
        .assert_error_output_contains("5 tenant(s) in 4 stage(s)")
        .assert_error_output_contains("seeded with the default seeder");

    // Nothing ran: no migration, and no database for the tenant that had none.
    for tenant in &built {
        assert!(!has_projects(tenant).await?, "{}", tenant.slug);
    }
    let check = app.command("tenants:check --json").await;
    let json: serde_json::Value = serde_json::from_str(check.output()).expect("JSON");
    assert!(
        json["findings"]
            .as_array()
            .expect("findings")
            .iter()
            .any(|finding| {
                finding["code"] == "database-unreachable" && finding["tenant"] == "unbuilt"
            }),
        "{json}"
    );

    // A plan refuses what the run would refuse, before it reaches any tenant.
    app.command("tenants:migrate --first nobody --plan")
        .await
        .assert_exit_code(1);
    app.command("tenants:migrate --chunk 0 --plan")
        .await
        .assert_exit_code(2);
    app.command("tenants:migrate --seeder Nonexistent --plan")
        .await
        .assert_exit_code(1);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn tenants_run_runs_a_command_as_each_tenant_in_turn(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    let globex = common::tenant("globex").await?;

    let output = app
        .command("tenants:run projects:report -- --add Rocket")
        .await
        .assert_successful()
        .output()
        .to_owned();

    // Each run saw only its own tenant's database.
    assert!(
        output.contains(r#"report Some("acme") [Rocket]"#),
        "{output}"
    );
    assert!(
        output.contains(r#"report Some("globex") [Rocket]"#),
        "{output}"
    );
    assert_eq!(acme.run(common::names()).await?, ["Rocket"]);
    assert_eq!(globex.run(common::names()).await?, ["Rocket"]);
    assert!(tenancy::central(common::names()).await?.is_empty());

    // The tenants can be named or skipped as with any `tenants:*` command.
    let output = app
        .command("tenants:run projects:report --skip-tenant acme")
        .await
        .assert_successful()
        .output()
        .to_owned();
    assert!(!output.contains("acme"), "{output}");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn tenants_run_carries_on_past_a_tenant_that_fails_and_reports_it(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    common::tenant("acme").await?;
    common::tenant("globex").await?;

    let run = app
        .command("tenants:run projects:report -- --fail-for acme")
        .await;
    run.assert_exit_code(1)
        .assert_error_output_contains("acme: exited with 3.")
        .assert_error_output_contains("globex: done.");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn tenants_run_takes_an_isolated_commands_lock_for_each_tenant_apart(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;
    common::tenant("globex").await?;

    // Another run of the command holds acme's lock, as Laravel names it, with the tenant in front.
    let lock = acme
        .run(async {
            laravel::cache::lock(
                &tenancy::cache::key("framework/command:14:projects:tally"),
                1.hours(),
            )
        })
        .await?;
    assert!(acme.run(lock.acquire()).await?);

    let run = app.command("tenants:run projects:tally").await;
    run.assert_successful()
        .assert_output_contains("The [projects:tally] command is already running.")
        .assert_output_contains("tally Some(\"globex\")")
        .assert_output_missing("tally Some(\"acme\")");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn tenants_run_refuses_commands_it_wasnt_given_and_arguments_they_dont_take(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    common::tenant("acme").await?;

    // Only a command registered for it: `migrate:fresh` run for each tenant would be a disaster.
    app.command("tenants:run migrate:fresh")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("tenant_command");
    // Arguments are checked before the command runs for anyone.
    app.command("tenants:run projects:report -- --no-such-option")
        .await
        .assert_exit_code(1);

    Ok(())
}

#[laravel::test]
async fn a_command_that_runs_until_stopped_cant_be_run_for_each_tenant() -> laravel::Result<()> {
    let app = common::create_from(common::configure_providing(
        common::bare_provider().tenant_command::<common::projects_watch>(),
    ));

    let error = app
        .boot()
        .await
        .expect_err("the application refuses to boot");
    assert!(
        format!("{error:#}").contains("runs until it's stopped"),
        "{error:#}"
    );

    Ok(())
}

#[laravel::test]
async fn a_packages_tenant_migrations_build_each_tenant_and_never_the_central_database()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").as_deref() == Ok("rows") {
        return Ok(());
    }
    let mut migrations = common::test_tenant_migrations();
    migrations.add(billing_tenant_migrations());
    let app = common::create_from(common::configure_providing(
        common::bare_provider().migrations(migrations),
    ));

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = common::tenant("acme").await?;
        let count = "SELECT COUNT(*) FROM invoices";
        // Both sets built the tenant's database.
        acme.run(async {
            laravel::db::manager()
                .default_connection()?
                .query(count)
                .select()
                .await
        })
        .await?;
        assert!(has_projects(&acme).await?);
        // Neither reached the central database.
        let central = tenancy::central(async {
            laravel::db::manager()
                .default_connection()?
                .query(count)
                .select()
                .await
        })
        .await;
        assert!(
            central.is_err(),
            "the central database has an invoices table"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenant_migration_added_twice_keeps_the_application_from_starting() {
    let mut migrations = common::test_tenant_migrations();
    migrations
        .add(billing_tenant_migrations())
        .add(billing_tenant_migrations());
    let app = common::create_from(common::configure_providing(
        common::bare_provider().migrations(migrations),
    ));

    let booted =
        futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(app.scope(async || {})))
            .await;
    let error = booted.expect_err("the application started");
    let message = error
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| error.downcast_ref::<&str>().copied())
        .unwrap_or_default();
    assert!(message.contains("create_invoices_table"), "{message}");
}

#[laravel::test]
async fn deploy_commands_see_a_tenant_a_replica_thats_behind_doesnt_have() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        // Shown with two SQLite files. The queries are the same on every server.
        return Ok(());
    }
    let (builder, replica) = common::Replica::of(common::configure());
    let app = common::create_from(builder);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        replica.fall_behind().await?;
        let acme = common::tenant("acme").await?;
        unmigrate(&acme).await?;

        let plan = app.command("tenants:migrate --tenant acme --plan").await;
        plan.assert_successful();
        assert!(plan.output().contains("Stage 1: acme"), "{}", plan.output());
        let check = app.command("tenants:check --require-migrated --json").await;
        check.assert_exit_code(1);
        let json: serde_json::Value = serde_json::from_str(check.output()).expect("JSON");
        assert_eq!(json["tenants"], 1, "{json}");
        assert!(
            json["findings"]
                .as_array()
                .expect("findings")
                .iter()
                .any(|finding| {
                    finding["code"] == "migrations-pending" && finding["tenant"] == "acme"
                }),
            "{json}"
        );

        app.command("tenants:migrate --force")
            .await
            .assert_successful();
        assert!(has_projects(&acme).await?);

        // Changing a tenant reads it from the writer too.
        app.command("tenants:down --tenant acme")
            .await
            .assert_successful()
            .assert_error_output_contains("acme: down.");
        app.command("tenants:up --tenant acme")
            .await
            .assert_successful();
        app.command("tenants:close --tenant acme --in 7d")
            .await
            .assert_successful();
        app.command("tenants:reopen --tenant acme")
            .await
            .assert_successful();
        let closes_at = tenancy::central(async {
            Tenant::query()
                .filter(Tenant::slug.eq("acme"))
                .use_write_connection()
                .first()
                .await
        })
        .await?
        .expect("acme")
        .closes_at;
        assert_eq!(closes_at, None);

        // As does a pending tenant cleared away.
        app.command("tenants:pending-create --count 1")
            .await
            .assert_successful();
        app.command("tenants:pending-clear")
            .await
            .assert_successful()
            .assert_error_output_contains("deleted.");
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
    })
    .await
}

#[laravel::test]
async fn a_command_of_your_own_finds_a_tenant_a_replica_thats_behind_doesnt_have()
-> laravel::Result<()> {
    use laravel::console::clap::{self, Parser as _};

    /// A command of the application's own, taking the tenants as the docs show.
    #[derive(clap::Parser)]
    struct Report {
        #[command(flatten)]
        tenants: tenancy::console::Tenants,
    }

    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        // Shown with two SQLite files. The queries are the same on every server.
        return Ok(());
    }
    let (builder, replica) = common::Replica::of(common::configure());
    let app = common::create_from(builder);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        replica.fall_behind().await?;
        common::tenant("acme").await?;

        let named = Report::parse_from(["reports:send", "--tenant", "acme"]);
        let found = named.tenants.get::<Tenant>().await?;
        let slugs: Vec<&str> = found.iter().map(|tenant| tenant.slug.as_str()).collect();
        assert_eq!(slugs, ["acme"]);
        let every = Report::parse_from(["reports:send"]);
        assert_eq!(every.tenants.get::<Tenant>().await?.len(), 1);

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_tenant_named_twice_in_two_spellings_is_migrated_once(
    app: Application,
) -> laravel::Result<()> {
    // MySQL compares the key column without regard to case, so `ACME` finds `acme`. A key that
    // can't be spelled two ways elsewhere isn't found twice there.
    if !std::env::var("TENANCY_TEST_SERVER").is_ok_and(|server| server.starts_with("mysql")) {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    common::tenant("acme").await?;

    let plan = app
        .command("tenants:migrate --tenant acme --tenant ACME --plan")
        .await;
    plan.assert_successful();
    let stages: Vec<&str> = plan
        .output()
        .lines()
        .filter(|line| line.starts_with("Stage "))
        .collect();
    assert_eq!(stages, ["Stage 1: acme"]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_sweep_reports_skips_and_failures_and_restores_central(
    app: Application,
) -> laravel::Result<()> {
    use tenancy::console::{Outcome, Tenants};
    app.command("migrate --force").await.assert_successful();
    for slug in ["acme", "globex", "third"] {
        common::tenant(slug).await?;
    }
    let report = Tenants::default()
        .for_each(
            |tenant: &Tenant| tenant.slug != "globex",
            |tenant| async move {
                assert_eq!(tenancy::id(), Some(tenant.id.to_string()));
                if tenant.slug == "acme" {
                    return Err(laravel::abort(500));
                }
                create!(Project { name: "Done" }).await?;
                Ok(())
            },
        )
        .await?;
    assert_eq!(report.exit_code(), 1);
    assert!(
        report
            .outcomes
            .iter()
            .any(|r| matches!(r, Outcome::Completed(key) if key == "third"))
    );
    assert!(
        report
            .outcomes
            .iter()
            .any(|r| matches!(r, Outcome::Skipped(key) if key == "globex"))
    );
    assert!(
        report
            .outcomes
            .iter()
            .any(|r| matches!(r, Outcome::Failed(key, _) if key == "acme"))
    );
    assert_eq!(tenancy::id(), None);
    assert!(common::names().await?.is_empty());
    Ok(())
}

/// Compare the same independent seed work on warm tenant databases, excluding setup.
#[laravel::test(app = common::create)]
async fn compare_serial_and_bounded_seed_work(app: Application) -> laravel::Result<()> {
    use futures_util::{StreamExt, stream};
    app.command("migrate --force").await.assert_successful();
    let mut tenants = Vec::new();
    for n in 0..8 {
        tenants.push(common::tenant(&format!("seed{n}")).await?);
    }
    for (round, width) in [1, 4, 4, 1, 1, 4, 4, 1].into_iter().enumerate() {
        let start = std::time::Instant::now();
        let results = stream::iter(&tenants)
            .map(|tenant| tenant.run(common::database()))
            .buffered(width)
            .collect::<Vec<_>>()
            .await;
        let elapsed = start.elapsed();
        for result in results {
            result?;
        }
        for tenant in &tenants {
            assert_eq!(
                tenant.run(common::names()).await?,
                vec!["Welcome"; round + 1]
            );
        }
        assert!(common::names().await?.is_empty());
        eprintln!("seed width {width} took {elapsed:?}");
    }
    Ok(())
}

#[laravel::test(app = common::create)]
async fn open_sweeps_skip_unavailable_tenants_before_touching_their_databases(
    app: Application,
) -> laravel::Result<()> {
    use tenancy::console::{Outcome, Tenants};
    app.command("migrate --force").await.assert_successful();
    // Neither unavailable tenant has a database. Trying to bind first would fail.
    create!(Tenant {
        slug: "away",
        name: "Down"
    })
    .await?;
    create!(Tenant {
        slug: "waiting",
        name: "Pending"
    })
    .await?;
    common::tenant("ready").await?;
    let report = Tenants::default()
        .only_open()
        .for_each(
            |_: &Tenant| true,
            |t| async move {
                assert_eq!(t.slug, "ready");
                assert_eq!(tenancy::id(), Some(t.id.to_string()));
                Ok(())
            },
        )
        .await?;
    assert_eq!(report.exit_code(), 0);
    assert_eq!(report.outcomes.len(), 3);
    assert_eq!(
        report
            .outcomes
            .iter()
            .filter(|o| matches!(o, Outcome::Skipped(_)))
            .count(),
        2
    );
    assert_eq!(tenancy::id(), None);
    Ok(())
}

#[laravel::test]
async fn an_open_sweep_checks_again_after_the_only_pool_comes_free() -> laravel::Result<()> {
    use laravel::console::clap::{self, Parser as _};
    use tenancy::console::{Outcome, Tenants};
    #[derive(clap::Parser)]
    struct Reports {
        #[command(flatten)]
        tenants: Tenants,
    }
    let app = common::configure_with([
        ("TENANCY_MAX_OPEN_TENANTS", "1"),
        ("TENANCY_OPEN_TENANT_WAIT", "30"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let a = common::tenant("acme").await?;
        let b = common::tenant("globex").await?;
        let (held, holding) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        let busy = laravel::task::spawn(async move {
            b.run(async move {
                held.send(()).expect("signal the sweep");
                released.await.expect("release the pool");
            })
            .await;
        });
        holding.await.expect("globex owns the pool");
        let named = Reports::parse_from(["reports", "--tenant", "acme"]);
        let selection = named.tenants.only_open();
        let mut sweep = Box::pin(selection.for_each(
            |_: &Tenant| true,
            |_| async { Err(laravel::Error::msg("the callback should have been skipped")) },
        ));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(250), &mut sweep)
                .await
                .is_err()
        );
        Tenant::query()
            .filter(Tenant::id.eq(a.id))
            .update()
            .name("Down")
            .await?;
        release.send(()).expect("globex is waiting");
        busy.await.expect("no panic");
        let report = sweep.await?;
        assert!(
            matches!(&report.outcomes[..], [Outcome::Skipped(key)] if key=="acme"),
            "{report:?}"
        );
        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_explicit_hold_skips_an_open_sweep_while_other_tenants_continue() -> laravel::Result<()>
{
    let directory = tempfile::tempdir()?;
    let app = common::create_from(common::configure_providing(
        common::provider().coordinate_migrations(directory.path()),
    ));
    app.scope(async || {
    use laravel::console::clap::{self, Parser as _};
    use tenancy::console::{Outcome, Tenants};
    #[derive(clap::Parser)]
    struct Reports {
        #[command(flatten)]
        tenants: Tenants,
    }
    app.command("migrate --force").await.assert_successful();
    let held = common::tenant("held").await?;
    let hold = held.hold("export").await?;
    common::tenant("ready").await?;
    let command = Reports::parse_from(["reports", "--tenant", "held", "--tenant", "ready"]);
    let report = command
        .tenants
        .only_open()
        .for_each(
            |_: &Tenant| true,
            |t| async move {
                assert_eq!(t.slug, "ready");
                Ok(())
            },
        )
        .await?;
    assert!(
        matches!(&report.outcomes[..], [Outcome::Skipped(a),Outcome::Completed(b)] if a=="held" && b=="ready"),
        "{report:?}"
    );
    hold.resume().await?;
    Ok(())
    }).await
}

#[laravel::test(app = common::create)]
async fn tenant_inventory_filters_the_catalog_without_opening_databases(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let empty = app.command("tenants:list --json").await;
    empty.assert_successful();
    assert_eq!(empty.output().trim(), "[]");

    for (slug, name) in [
        ("acme", "Down"),
        ("waiting", "Pending"),
        ("remote", "Private company name"),
    ] {
        create!(Tenant {
            slug: slug,
            name: name
        })
        .await?;
    }
    let result = app
        .command("tenants:list --tenant acme --tenant remote --tenant acme --json")
        .await;
    result.assert_successful();
    let rows: Vec<serde_json::Value> = serde_json::from_str(result.output())?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["tenant"], "acme");
    assert_eq!(rows[0]["maintenance"], true);
    assert_eq!(rows[0]["pending"], false);
    assert_eq!(rows[1]["tenant"], "remote");
    assert_eq!(rows[1]["maintenance"], false);
    assert_eq!(
        rows[0]["isolation"],
        std::env::var("TENANCY_TEST_ISOLATION").unwrap_or_else(|_| "database".to_owned())
    );
    for row in rows {
        assert_eq!(row.as_object().unwrap().len(), 6);
        assert!(!row.to_string().contains("://"));
        assert!(!row.to_string().contains("Private company name"));
    }
    let pending = app
        .command("tenants:list --pending --skip-tenant acme --json")
        .await;
    pending.assert_successful();
    let rows: Vec<serde_json::Value> = serde_json::from_str(pending.output())?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["tenant"], "waiting");
    assert_eq!(rows[0]["pending"], true);
    app.command("tenants:list --pending --skip-tenant waiting --json")
        .await
        .assert_successful()
        .assert_output_contains("[]");
    app.command("tenants:list --pending --skip-tenant waiting")
        .await
        .assert_successful()
        .assert_error_output_contains("No tenants match");
    app.command("tenants:list --tenant nobody --json")
        .await
        .assert_exit_code(1);
    Ok(())
}

#[laravel::test]
async fn unconfigured_inventory_markers_are_unknown() -> laravel::Result<()> {
    let provider = tenancy::TenancyServiceProvider::<Tenant>::new();
    let app = common::create_from(common::configure_providing(provider));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        create!(Tenant {
            slug: "plain",
            name: "Down"
        })
        .await?;
        let output = app.command("tenants:list --json").await;
        output.assert_successful();
        let rows: Vec<serde_json::Value> = serde_json::from_str(output.output())?;
        assert!(rows[0]["maintenance"].is_null());
        assert!(rows[0]["pending"].is_null());
        app.command("tenants:list --pending")
            .await
            .assert_exit_code(1);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn stopping_after_a_failed_command_leaves_the_rest_alone() -> laravel::Result<()> {
    use laravel::event::Event;
    use std::sync::{Arc, Mutex};
    use tenancy::events::{CommandOutcome, TenantCommandFinished};
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let app = common::create_from(common::configure().with_events(move |events, _| {
        events.listen(move |event: Event<TenantCommandFinished>| {
            let sink = sink.clone();
            async move {
                sink.lock().unwrap().push((
                    (*event).clone(),
                    tenancy::key(),
                    laravel::context::get_hidden::<String>("customer"),
                ));
                laravel::context::add_hidden("customer", event.tenant_key.clone());
                Err::<(), _>(laravel::Error::msg("private listener details"))
            }
        });
    }));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let a = common::tenant("first").await?;
        let b = common::tenant("second").await?;
        let c = common::tenant("last").await?;
        let (logs, _guard) = common::capture_logs()?;
        app.command(concat!(
            "tenants:run projects:report --tenant first --tenant second --tenant last ",
            "--stop-on-failure -- --add PrivateArgument --fail-for second"
        ))
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("second: exited with 3.");
        assert_eq!(a.run(common::names()).await?, ["PrivateArgument"]);
        assert_eq!(b.run(common::names()).await?, ["PrivateArgument"]);
        assert!(c.run(common::names()).await?.is_empty());
        assert!(common::names().await?.is_empty());
        assert_eq!(tenancy::key(), None);
        app.command("tenants:run projects:report --tenant last")
            .await
            .assert_successful();
        let events = seen.lock().unwrap();
        assert_eq!(events.len(), 3);
        let first = &events[0].0;
        let second = &events[1].0;
        assert_eq!(first.tenant_key, "first");
        assert_eq!(first.tenant_id, a.id.to_string());
        assert_eq!(first.outcome, CommandOutcome::Completed);
        assert_eq!(second.tenant_key, "second");
        assert_eq!(second.tenant_id, b.id.to_string());
        assert_eq!(second.outcome, CommandOutcome::Failed);
        assert_eq!(first.batch_id, second.batch_id);
        assert_ne!(first.batch_id, events[2].0.batch_id);
        assert!(events.iter().all(|(event, key, customer)| {
            event.command == "projects:report" && key.is_none() && customer.is_none()
        }));
        let logs = std::fs::read_to_string(logs.path())?;
        assert!(
            logs.contains(&first.batch_id)
                && logs.contains("outcome=Completed")
                && logs.contains("outcome=Failed"),
            "{logs}"
        );
        assert!(logs.contains("TenantCommandFinished listener failed"));
        assert!(!logs.contains("PrivateArgument") && !logs.contains("private listener details"));
        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_disk_scan_reports_only_counts_for_the_selected_tenant(
    app: Application,
) -> laravel::Result<()> {
    use tenancy::events::{DiskScanGap, DiskScanStatus, TenantDiskScanFinished};
    app.command("migrate --force").await.assert_successful();
    let _disk = laravel::storage::fake("local")?;
    let tenant = common::tenant("sample").await?;
    tenant
        .run(async {
            let disk = tenancy::storage::disk("local")?;
            disk.put("private-name", "abc").await?;
            disk.put("private-again", "xyz").await
        })
        .await?;
    let (logs, _guard) = common::capture_logs()?;
    let fake = laravel::event::fake();
    app.command("tenants:check --resources")
        .await
        .assert_successful();
    assert!(fake.dispatched::<TenantDiskScanFinished>().is_empty());
    app.command("tenants:check --resources --disk local --disk-limit 1")
        .await
        .assert_successful();
    app.command("tenants:check --resources --disk local")
        .await
        .assert_successful();
    let seen = fake.dispatched::<TenantDiskScanFinished>();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].status, DiskScanStatus::Incomplete);
    assert_eq!(seen[0].reason, Some(DiskScanGap::FileLimit));
    assert_eq!(seen[0].bytes, Some(3));
    assert_eq!(seen[1].status, DiskScanStatus::Complete);
    assert_eq!(seen[1].files, Some(2));
    assert_eq!(seen[1].bytes, Some(6));
    let logs = std::fs::read_to_string(logs.path())?;
    let scans: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("tenancy::storage"))
        .collect();
    assert_eq!(scans.len(), 2, "{logs}");
    assert!(scans[0].contains("Incomplete") && scans[0].contains("FileLimit"));
    assert!(scans[1].contains("Complete") && scans[1].contains("bytes=6"));
    assert!(
        scans
            .iter()
            .all(|line| line.contains("disk_number=1") && !line.contains("private"))
    );
    for event in seen {
        assert_eq!(event.tenant_id, tenant.id.to_string());
        assert_eq!(event.tenant_key, "sample");
        assert_eq!(event.disk, "local");
        assert!(!format!("{:?}", *event).contains("private"));
    }
    Ok(())
}

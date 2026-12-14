//! A new PostgreSQL database is a copy of the server's `template1`, which may hold tables of its
//! own, such as PostGIS's. The test changes `template1`, which every database made on the server
//! meanwhile copies, so it's alone in a test binary of its own: the tests of one binary run at
//! once, but binaries run one after another.

mod common;

use common::{Project, tenant};
use laravel::config::database::{ConnectionConfig, Database};
use laravel::db::{self, AssertSqlSafe, DatabaseManager};
use laravel::model::create;
use tenancy::testing::prelude::*;

/// Runs `sql` in the test server's `template1`, as the server's own account.
async fn in_template(server: &str, sql: &str) -> laravel::Result<()> {
    let mut config = ConnectionConfig::new(format!("{}/template1", server.trim_end_matches('/')));
    config.max_connections = 1;
    let manager = DatabaseManager::new(&Database::default(), env!("CARGO_MANIFEST_DIR"));
    let connection = manager.connect(config)?;
    let done = connection
        .query(AssertSqlSafe(sql.to_owned()))
        .statement()
        .await
        .map(drop);
    // `CREATE DATABASE` refuses to copy a template that a session still has open.
    connection.close().await;

    done
}

/// Runs only on PostgreSQL, with a database for each tenant.
#[laravel::test]
async fn a_new_database_copied_from_a_template_that_holds_tables_is_its_tenants()
-> laravel::Result<()> {
    let server = std::env::var("TENANCY_TEST_SERVER").unwrap_or_default();
    let isolation = std::env::var("TENANCY_TEST_ISOLATION").unwrap_or_default();
    if !server.starts_with("postgres") || !matches!(isolation.as_str(), "" | "database") {
        return Ok(());
    }
    // A name of this run's own, and no `IF NOT EXISTS`: a table already there, someone else's, is
    // never taken over and then dropped.
    let table = format!("tenancy_template_table_{}", std::process::id());
    in_template(&server, &format!("CREATE TABLE {table} (id integer)")).await?;
    let mut tested = Ok(());
    // With the application's role and with a role for each tenant.
    for setting in ["false", "true"] {
        let app = common::configure_with([("TENANCY_DATABASE_USERS", setting)]);
        tested = app
            .scope(async || {
                app.command("migrate --force").await.assert_successful();
                let acme = tenant("acme").await?;
                acme.run(async { create!(Project { name: "Rocket" }).await })
                    .await?;
                let copied = acme
                    .run(async {
                        db::manager()
                            .default_connection()?
                            .query(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                            .select()
                            .await
                    })
                    .await;
                // An error, not a panic, so the table is still dropped from the template.
                copied.map_err(|error| error.context("the template's table wasn't copied"))?;

                Ok::<_, laravel::Error>(())
            })
            .await;
        if tested.is_err() {
            break;
        }
    }
    in_template(&server, &format!("DROP TABLE {table}")).await?;

    tested
}

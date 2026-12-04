//! Dropping the central databases that earlier test runs left on the test server.
//!
//! Each test gets a central database of its own, named `<prefix>_<process>_<test>`, and nothing
//! drops it when the test ends. The package sweeps the tenants' databases it made, but not
//! these, so without this a server collects thousands of them. The first test of a run drops the
//! ones whose process has exited.

use std::sync::Once;

use laravel::config::database::{ConnectionConfig, Database};
use laravel::db::sqlx::AssertSqlSafe;
use laravel::db::{DatabaseManager, Driver};

/// Drops the databases on `server` named `<prefix>_<process>_...` whose process has finished,
/// once per test run.
pub fn central_databases(server: &str, prefix: &'static str) {
    static SWEPT: Once = Once::new();

    let server = server.trim_end_matches('/').to_owned();
    SWEPT.call_once(|| {
        // The factory runs inside the test's runtime, which mustn't be blocked on, so the sweep
        // gets a thread and a runtime of its own.
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime")
                .block_on(sweep(&server, prefix))
        })
        .join()
        .unwrap_or_else(|_| Err(laravel::Error::msg("the sweep panicked")))
        .unwrap_or_else(|error| {
            // A server left untidy is no reason to fail the tests.
            eprintln!("Couldn't drop the databases earlier test runs left: {error:#}");
        });
    });
}

async fn sweep(server: &str, prefix: &str) -> laravel::Result<()> {
    let maintenance = if server.starts_with("postgres") {
        "postgres"
    } else {
        "information_schema"
    };
    let mut config = ConnectionConfig::new(format!("{server}/{maintenance}"));
    config.max_connections = 1;
    let manager = DatabaseManager::new(&Database::default(), env!("CARGO_MANIFEST_DIR"));
    let connection = manager.connect(config)?;

    let (list, quote, force) = match connection.driver() {
        Driver::Postgres => ("SELECT datname FROM pg_database", '"', " WITH (FORCE)"),
        Driver::MySql | Driver::MariaDb => (
            "SELECT schema_name FROM information_schema.schemata",
            '`',
            "",
        ),
        Driver::Sqlite => return Ok(()),
    };

    for row in connection.query(list).select().await?.iter() {
        let name: String = row.try_get(0)?;
        if is_stale(&name, prefix) {
            let sql = format!("DROP DATABASE IF EXISTS {quote}{name}{quote}{force}");
            connection.query(AssertSqlSafe(sql)).statement().await?;
        }
    }
    connection.close().await;

    Ok(())
}

/// Whether `name` is `<prefix>_<process>_...` and that process is no longer running.
fn is_stale(name: &str, prefix: &str) -> bool {
    let Some(process) = name
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('_'))
        .and_then(|rest| rest.split_once('_'))
        .and_then(|(process, _)| process.parse::<u32>().ok())
    else {
        return false;
    };
    // Only names made of plain characters, so the name needs no escaping in the statement.
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    if process == std::process::id() {
        return false;
    }

    // Another test binary may be running beside this one. When it can't be checked, assume it is.
    cfg!(unix)
        && !std::process::Command::new("kill")
            .args(["-0", &process.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
}

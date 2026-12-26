//! Tenant databases that belong to one test.
//!
//! Laravel gives each test a copy of the central database and rolls its changes back. A tenant's
//! database is created while the test runs, so nothing rolls it back. Instead, in the `testing`
//! environment every application names its tenants' databases with a prefix of its own, so two
//! tests that both create an `acme` tenant never share a database, and the first test of a run
//! drops the databases that earlier runs left behind. A name kept in a tenant's column gets the
//! prefix as well.

use std::sync::atomic::{AtomicU32, Ordering};

use laravel::Result;
use laravel::db::AssertSqlSafe;
use laravel::db::{Connection, Driver};

/// What follows the configured prefix in every test's database names.
const MARKER: &str = "test_";

/// A prefix no other application in this process, or in any other running process, uses.
pub(crate) fn prefix(configured: &str) -> String {
    static APPLICATIONS: AtomicU32 = AtomicU32::new(0);

    format!(
        "{configured}{MARKER}{}_{}_",
        std::process::id(),
        APPLICATIONS.fetch_add(1, Ordering::Relaxed)
    )
}

/// The suffix allocated by the owning test. Only a live owner may lend its namespace.
#[derive(Clone)]
pub(crate) struct Shared(pub String);

impl Shared {
    pub(crate) fn prefix(&self, configured: &str) -> String {
        let valid = self.0.split_once('_').is_some_and(|(pid, index)| {
            pid.parse::<u32>()
                .is_ok_and(|id| id > 0 && id.to_string() == pid && is_running(id))
                && index.parse::<u32>().is_ok_and(|n| n.to_string() == index)
        });
        assert!(
            valid,
            "TENANCY_TEST_NAMESPACE needs a live test owner's namespace"
        );
        format!("{configured}{MARKER}{}_", self.0)
    }
}

/// What a test calls the database that a tenant's column names `stored`, given the test's own
/// `prefix` and the `configured` one it was made from.
///
/// Two tenants share a database in a test exactly when they would outside one. A stored name in
/// the configured prefix's namespace, such as `tenant_acme`, becomes the name a tenant with the
/// key `acme` and an empty column has, as it is outside tests. Any other name follows a `-`
/// where a key would follow a `_`, so it can't be the name any key gives.
pub(crate) fn named(prefix: &str, configured: &str, stored: &str) -> String {
    match stored.strip_prefix(configured) {
        Some(key) => format!("{prefix}{key}"),
        None => format!("{}-{stored}", prefix.strip_suffix('_').unwrap_or(prefix)),
    }
}

/// The ID of the process that created the test database `name`, when `name` is a test database
/// whose names start with `configured`.
fn owner(name: &str, configured: &str) -> Option<u32> {
    let rest = name.strip_prefix(configured)?.strip_prefix(MARKER)?;

    rest.split_once('_')?.0.parse().ok()
}

/// Whether the test run that created a database may still be using it.
fn is_running(process: u32) -> bool {
    if process == std::process::id() {
        return true;
    }

    // Another test binary may be running beside this one. When it can't be checked, assume it is.
    cfg!(not(unix))
        || std::process::Command::new("kill")
            .args(["-0", &process.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
}

fn is_stale(name: &str, configured: &str) -> bool {
    owner(name, configured).is_some_and(|process| !is_running(process))
}

/// Drops the test databases on `server` that finished test runs left behind.
pub(crate) async fn sweep_server(server: &Connection, configured: &str) -> Result<()> {
    let (list, quote, force) = match server.driver() {
        Driver::Postgres => ("SELECT datname FROM pg_database", '"', " WITH (FORCE)"),
        Driver::MySql | Driver::MariaDb => (
            "SELECT schema_name FROM information_schema.schemata",
            '`',
            "",
        ),
        Driver::Sqlite => return Ok(()),
    };

    for row in server.query(list).select().await?.iter() {
        let name: String = row.try_get(0)?;
        if is_stale(&name, configured) {
            let name = name.replace(quote, &format!("{quote}{quote}"));
            let sql = format!("DROP DATABASE IF EXISTS {quote}{name}{quote}{force}");
            // One that another account made, which this one may not drop, is left for that
            // account's next run: a server left untidy is no reason to fail a test.
            let _ = server.query(AssertSqlSafe(sql)).statement().await;
        }
    }

    // The roles that `TENANCY_DATABASE_USERS` and `TENANCY_SCHEMA_ROLES` made for them. A role
    // that still owns something in a database that's left is kept, as is one this account may not
    // drop.
    if quote == '"' {
        for row in server
            .query("SELECT rolname FROM pg_roles")
            .select()
            .await?
            .iter()
        {
            let name: String = row.try_get(0)?;
            if is_stale(&name, configured) {
                let name = name.replace('"', "\"\"");
                for sql in [
                    format!("DROP OWNED BY \"{name}\""),
                    format!("DROP ROLE IF EXISTS \"{name}\""),
                ] {
                    let _ = server.query(AssertSqlSafe(sql)).statement().await;
                }
            }
        }
    }

    // The users that `TENANCY_DATABASE_USERS` made for those databases. An account that may not
    // read the list of users made none, so there's nothing to clean up.
    if quote == '`'
        && let Ok(users) = server
            .query("SELECT user FROM mysql.user WHERE host = '%'")
            .select()
            .await
    {
        for row in users.iter() {
            let name: String = row.try_get(0)?;
            if is_stale(&name, configured) {
                let name = name.replace('\\', "\\\\").replace('\'', "''");
                let sql = format!("DROP USER IF EXISTS '{name}'@'%'");
                server.query(AssertSqlSafe(sql)).statement().await?;
            }
        }
    }

    Ok(())
}

/// Drops the test schemas in `central`'s database that finished test runs left behind.
pub(crate) async fn sweep_schemas(central: &Connection, configured: &str) -> Result<()> {
    let list = "SELECT schema_name FROM information_schema.schemata";

    for row in central.query(list).select().await?.iter() {
        let name: String = row.try_get(0)?;
        if is_stale(&name, configured) {
            let name = name.replace('"', "\"\"");
            let sql = format!("DROP SCHEMA IF EXISTS \"{name}\" CASCADE");
            central.query(AssertSqlSafe(sql)).statement().await?;
            // The schema's own role, when it had one. A role with grants left elsewhere stays.
            for sql in [
                format!("DROP OWNED BY \"{name}\""),
                format!("DROP ROLE IF EXISTS \"{name}\""),
            ] {
                let _ = central.query(AssertSqlSafe(sql)).statement().await;
            }
        }
    }

    Ok(())
}

/// Removes the SQLite test databases in `directory` that finished test runs left behind.
pub(crate) fn sweep_directory(directory: &std::path::Path, configured: &str) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };

    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| is_stale(name, configured))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{is_stale, named, owner, prefix};

    #[test]
    fn a_stored_name_is_a_test_database_of_its_own() {
        let test = prefix("tenant_");
        let other = prefix("tenant_");

        // A name of its own is told apart from every name a key gives, in every application.
        let stored = named(&test, "tenant_", "acme");
        assert_ne!(stored, format!("{test}acme"));
        assert_ne!(stored, named(&other, "tenant_", "acme"));
        assert_ne!(stored, named(&test, "tenant_", "acme2"));
        // The name the key `acme` gives outside tests is the name it gives in one.
        assert_eq!(
            named(&test, "tenant_", "tenant_acme"),
            format!("{test}acme")
        );
        // Either way it's swept up with the test run's other databases.
        assert_eq!(owner(&stored, "tenant_"), Some(std::process::id()));
        assert!(!is_stale(&stored, "tenant_"));
        assert!(is_stale("tenant_test_4294967294_0-acme", "tenant_"));

        // With no prefix configured, every name is in its namespace.
        let bare = prefix("");
        assert_eq!(named(&bare, "", "acme"), format!("{bare}acme"));
    }

    #[test]
    fn a_test_database_names_the_process_that_made_it() {
        let name = format!("{}acme", prefix("tenant_"));

        assert_eq!(owner(&name, "tenant_"), Some(std::process::id()));
        assert_eq!(owner("tenant_acme", "tenant_"), None);
        assert_eq!(owner("tenant_test_run", "tenant_"), None);
        assert_eq!(owner("laravel", "tenant_"), None);
    }

    #[test]
    fn only_a_finished_runs_databases_are_stale() {
        let own = format!("{}acme", prefix("tenant_"));

        assert!(!is_stale(&own, "tenant_"));
        assert!(!is_stale("tenant_acme", "tenant_"));
        // No process has this ID.
        assert!(is_stale("tenant_test_4294967294_0_acme", "tenant_"));
    }
}

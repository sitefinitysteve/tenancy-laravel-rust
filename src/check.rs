//! `tenants:check`: what's wrong with the application's tenants, without changing anything.

use std::collections::{BTreeMap, BTreeSet};

use laravel::db::{self, AssertSqlSafe, Connection, Driver};

use crate::config::Isolation;
use crate::database::driver_of;
use crate::tenancy::{Tenancy, is_key, tenant_url};
use crate::tenant::Entry;

/// How bad a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Level {
    /// Something that lets one tenant reach another's data, or keeps a tenant from working.
    Fail,
    /// Something to look at that doesn't break isolation.
    Warn,
}

/// One thing `tenants:check` found.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct Finding {
    pub level: Level,
    /// A short, stable name for the kind of finding, for scripts to match on.
    pub code: &'static str,
    /// The tenant it's about, when it's about one.
    pub tenant: Option<String>,
    pub message: String,
}

impl Finding {
    fn fail(code: &'static str, tenant: Option<&str>, message: impl Into<String>) -> Self {
        Self::new(Level::Fail, code, tenant, message)
    }

    fn warn(code: &'static str, tenant: Option<&str>, message: impl Into<String>) -> Self {
        Self::new(Level::Warn, code, tenant, message)
    }

    fn new(
        level: Level,
        code: &'static str,
        tenant: Option<&str>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            level,
            code,
            tenant: tenant.map(str::to_owned),
            message: scrub(&message.into()),
        }
    }
}

/// What `tenants:check` found, and how many tenants it looked at.
pub(crate) struct Report {
    pub tenants: usize,
    pub findings: Vec<Finding>,
}

impl Tenancy {
    /// Looks over the application's tenants and their databases, and reports what's wrong.
    pub(crate) async fn check(&self) -> Report {
        let mut findings = Vec::new();
        let isolation = match self.isolation() {
            Ok(isolation) => isolation,
            Err(error) => {
                findings.push(Finding::fail("isolation", None, error.to_string()));
                return Report {
                    tenants: 0,
                    findings,
                };
            }
        };
        if isolation == Isolation::Rows {
            let checked = match db::connection(&self.central.0) {
                Ok(central) => crate::rows::check_role(&central).await,
                Err(error) => Err(error),
            };
            if let Err(error) = checked {
                findings.push(Finding::fail("rows-role", None, error.to_string()));
            }
        }
        let tenants = match (self.catalog.all)().await {
            Ok(tenants) => tenants,
            Err(error) => {
                findings.push(Finding::fail("tenants-unreadable", None, error.to_string()));
                return Report {
                    tenants: 0,
                    findings,
                };
            }
        };

        let mut keys: BTreeMap<&str, usize> = BTreeMap::new();
        for tenant in &tenants {
            *keys.entry(tenant.key.as_str()).or_default() += 1;
        }
        for (key, count) in &keys {
            if *count > 1 {
                findings.push(Finding::fail(
                    "key-shared",
                    Some(key),
                    format!(
                        "{count} tenants have the key `{key}`, so the package refuses all of them: give each a key of \
                         its own, and the key column a unique index"
                    ),
                ));
            }
        }

        // The database each tenant's work goes to, by the server it's on, to find two tenants that
        // share one and the databases no tenant has.
        let mut claimed: BTreeMap<String, BTreeMap<String, Vec<&str>>> = BTreeMap::new();
        for tenant in &tenants {
            let key = tenant.key.as_str();
            if !is_key(key) {
                findings.push(Finding::fail(
                    "key-invalid",
                    Some(key),
                    format!(
                        "`{key}` can't be a tenant key: a key is made of lowercase letters, digits, `-`, and `_`, \
                         and is at most 48 characters long"
                    ),
                ));
                continue;
            }
            if self.is_reserved(key) {
                findings.push(Finding::warn(
                    "key-reserved",
                    Some(key),
                    format!(
                        "`{key}` is in `TENANCY_RESERVED_KEYS`, so no request reaches the tenant by subdomain, path, \
                         or header"
                    ),
                ));
            }
            if keys.get(key).is_some_and(|count| *count > 1) {
                continue;
            }
            if isolation == Isolation::Rows {
                continue;
            }
            let database = match self.database(key, tenant.database.as_deref()) {
                Ok(database) => database,
                Err(error) => {
                    findings.push(Finding::fail("database-name", Some(key), error.to_string()));
                    continue;
                }
            };
            let server = match isolation {
                Isolation::Schema => String::new(),
                _ => match self.server_url(tenant) {
                    Ok(url) => url.to_owned(),
                    Err(error) => {
                        findings.push(Finding::fail(
                            "database-server",
                            Some(key),
                            error.to_string(),
                        ));
                        continue;
                    }
                },
            };
            claimed
                .entry(server)
                .or_default()
                .entry(database.clone())
                .or_default()
                .push(key);

            self.check_tenant(tenant, &database, &mut findings).await;
        }

        for databases in claimed.values() {
            for (database, keys) in databases {
                if keys.len() > 1 {
                    findings.push(Finding::fail(
                        "database-shared",
                        None,
                        format!(
                            "the tenants {} all have the database `{database}`, so they'd see each other's data: \
                             the package refuses them until each has one of its own",
                            keys.iter().map(|key| format!("`{key}`")).collect::<Vec<_>>().join(", ")
                        ),
                    ));
                }
            }
        }
        if isolation != Isolation::Rows {
            self.find_orphans(isolation, &claimed, &mut findings).await;
        }
        find_unowned_records(&tenants, &mut findings).await;

        Report {
            tenants: tenants.len(),
            findings,
        }
    }

    /// Checks that the tenant's work can reach its database, that the database is its own and
    /// fully migrated, and that its own role, if it has one, can't reach the central database.
    async fn check_tenant(&self, tenant: &Entry, database: &str, findings: &mut Vec<Finding>) {
        let key = tenant.key.as_str();
        // Connecting to a SQLite file that isn't there would make it, and the check changes
        // nothing.
        if matches!(self.sqlite_file_missing(tenant, database), Ok(true)) {
            findings.push(Finding::fail(
                "database-unreachable",
                Some(key),
                "the tenant's work can't run: its database file isn't there: run `create_database()` for the tenant",
            ));
            return;
        }
        // Binding checks that the database is there and is this tenant's own, as the tenant's
        // work would, without changing anything.
        if let Err(error) = self.bound(tenant).await {
            findings.push(Finding::fail(
                "database-unreachable",
                Some(key),
                format!("the tenant's work can't run: {error}"),
            ));
            return;
        }
        if !matches!(self.is_built(tenant).await, Ok(true)) {
            findings.push(Finding::warn(
                "migrations-pending",
                Some(key),
                "the tenant's database hasn't run every tenant migration: run `tenants:migrate`",
            ));
        }
        if let Err(error) = self.check_role_reach(tenant, database).await {
            findings.push(Finding::warn(
                "role-reaches-central",
                Some(key),
                error.to_string(),
            ));
        }
    }

    /// With `TENANCY_DATABASE_USERS` on PostgreSQL, an error when the tenant's role may connect to
    /// the central database, as every role may unless `CONNECT` is revoked from `PUBLIC` there.
    async fn check_role_reach(&self, tenant: &Entry, database: &str) -> laravel::Result<()> {
        if self.isolation()? != Isolation::Database {
            return Ok(());
        }
        let url = self.server_url(tenant)?;
        if driver_of(url)? != Driver::Postgres {
            return Ok(());
        }
        let Some((role, _)) = self.database_user(url, database, &tenant.id)? else {
            return Ok(());
        };
        let central = db::connection(&self.central.0)?;
        // `CASE` is evaluated in order, so a role that isn't there is never asked about.
        let rows = central
            .query(
                "SELECT CASE WHEN EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1) \
                 THEN has_database_privilege($1, current_database(), 'CONNECT') ELSE false END",
            )
            .bind(role.clone())
            .select()
            .await?;
        let reaches: bool = match rows.first() {
            Some(row) => row.try_get(0)?,
            None => false,
        };
        if reaches {
            return Err(laravel::Error::msg(format!(
                "the tenant's PostgreSQL role `{role}` may connect to your central database. It can't read \
                 your tables there, but it can list your databases and roles: run `REVOKE CONNECT ON DATABASE \
                 ... FROM PUBLIC` there, and grant `CONNECT` to your application's role"
            )));
        }

        Ok(())
    }

    /// Warns about each database, or schema, named with `TENANCY_DATABASE_PREFIX` that no tenant
    /// has: left behind by a tenant deleted without its database, or by another application.
    async fn find_orphans(
        &self,
        isolation: Isolation,
        claimed: &BTreeMap<String, BTreeMap<String, Vec<&str>>>,
        findings: &mut Vec<Finding>,
    ) {
        let prefix = self.config.database_prefix.as_str();
        if prefix.is_empty() {
            return;
        }
        let mut servers: BTreeSet<String> = claimed.keys().cloned().collect();
        if isolation == Isolation::Schema {
            servers.insert(String::new());
        } else if let Ok(central) = self.central_url() {
            servers.insert(central.to_owned());
        }

        for server in servers {
            let names = match self.databases_on(isolation, &server).await {
                Ok(names) => names,
                Err(error) => {
                    findings.push(Finding::warn(
                        "server-unreadable",
                        None,
                        format!("the databases on a tenants' server couldn't be listed: {error}"),
                    ));
                    continue;
                }
            };
            let theirs = claimed.get(&server);
            for name in names {
                if name.starts_with(prefix)
                    && !theirs.is_some_and(|theirs| theirs.contains_key(&name))
                {
                    let kind = if isolation == Isolation::Schema {
                        "schema"
                    } else {
                        "database"
                    };
                    findings.push(Finding::warn(
                        "database-orphaned",
                        None,
                        format!(
                            "the {kind} `{name}` is named like a tenant's, and no tenant has it: drop it once you're \
                             sure it holds nothing you need"
                        ),
                    ));
                }
            }
        }
    }

    /// The names of the databases on the server at `url`, or of the schemas in the central
    /// database when `isolation` is `schema`.
    async fn databases_on(&self, isolation: Isolation, url: &str) -> laravel::Result<Vec<String>> {
        if isolation == Isolation::Schema {
            let central = self.schemas()?;
            let names = names(&central, "SELECT nspname FROM pg_namespace").await;
            central.close().await;
            return names;
        }
        match driver_of(url)? {
            Driver::Sqlite => {
                let file = tenant_url(url, "x")?;
                let path = file.split('?').next().unwrap_or_default();
                let path = path.strip_prefix("sqlite://").unwrap_or(path);
                let Some(directory) = laravel::config()
                    .app
                    .base_path
                    .join(path)
                    .parent()
                    .map(ToOwned::to_owned)
                else {
                    return Ok(Vec::new());
                };
                let mut names = Vec::new();
                for entry in std::fs::read_dir(directory)?.flatten() {
                    // SQLite's `-wal`, `-shm`, and `-journal` files sit beside a database, and
                    // aren't databases of their own.
                    if let Some(name) = entry
                        .file_name()
                        .to_str()
                        .and_then(|name| name.strip_suffix(".sqlite"))
                    {
                        names.push(name.to_owned());
                    }
                }
                Ok(names)
            }
            driver => {
                let server = self.server(url, driver)?;
                let sql = match driver {
                    Driver::Postgres => "SELECT datname FROM pg_database",
                    _ => "SELECT schema_name FROM information_schema.schemata",
                };
                let names = names(&server, sql).await;
                server.close().await;
                names
            }
        }
    }
}

/// Warns about the package's own central records of tenants, their settings and the records
/// synced to them, that name a primary key no tenant has. They're no tenant's, so nothing reads
/// them: rows a deleted tenant left, or ULIDs recorded in uppercase before Laravel Rust 0.4, which
/// now gives them in lowercase.
async fn find_unowned_records(tenants: &[Entry], findings: &mut Vec<Finding>) {
    let ids: BTreeSet<&str> = tenants.iter().map(|tenant| tenant.id.as_str()).collect();
    for table in [crate::settings::TABLE, crate::sync::TABLE] {
        let recorded = crate::scope::central(async {
            if !db::manager()
                .default_connection()?
                .schema()
                .has_table(table)
                .await?
            {
                return Ok(Vec::new());
            }
            db::table(table).pluck::<String>("tenant_id").await
        })
        .await;
        let recorded = match recorded {
            Ok(recorded) => recorded,
            Err(error) => {
                findings.push(Finding::warn(
                    "records-unreadable",
                    None,
                    format!("`{table}` couldn't be read: {error}"),
                ));
                continue;
            }
        };
        let unowned: BTreeSet<&str> = recorded
            .iter()
            .map(String::as_str)
            .filter(|id| !ids.contains(id))
            .collect();
        if !unowned.is_empty() {
            findings.push(Finding::warn(
                "records-unowned",
                None,
                format!(
                    "`{table}` has rows for {} primary keys no tenant has, so nothing reads them: rows a \
                     deleted tenant left, or ULIDs still in uppercase from before Laravel Rust 0.4. \
                     Lowercase those (see the upgrade guide), and delete the rest once you're sure \
                     they're no one's",
                    unowned.len()
                ),
            ));
        }
    }
}

async fn names(connection: &Connection, sql: &str) -> laravel::Result<Vec<String>> {
    let rows = connection
        .query(AssertSqlSafe(sql.to_owned()))
        .select()
        .await?;

    rows.iter().map(|row| row.try_get::<String>(0)).collect()
}

/// `message` with the password of any URL in it hidden: the one in its user information, and the
/// value of any query parameter that names a password, secret or token.
fn scrub(message: &str) -> String {
    let mut scrubbed = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(start) = rest.find("://") {
        let (before, after) = rest.split_at(start + 3);
        scrubbed.push_str(before);
        // A password needn't be percent-encoded, so it may hold `/`, `?` or `#`. The URL is taken to
        // run to the next space or backtick, and its user information to its last `@`: one too
        // many characters hidden is better than a password shown.
        let end = after
            .find(|c: char| c.is_whitespace() || c == '`')
            .unwrap_or(after.len());
        let url = &after[..end];
        let rest_of_url = match url.rsplit_once('@') {
            Some((userinfo, host)) => {
                let user = userinfo.split_once(':').map_or(userinfo, |(user, _)| user);
                scrubbed.push_str(user);
                if userinfo.contains(':') {
                    scrubbed.push_str(":***");
                }
                scrubbed.push('@');
                host
            }
            None => url,
        };
        match rest_of_url.split_once('?') {
            Some((path, query)) => {
                scrubbed.push_str(path);
                scrubbed.push('?');
                scrubbed.push_str(&scrub_query(query));
            }
            None => scrubbed.push_str(rest_of_url),
        }
        rest = &after[end..];
    }
    scrubbed.push_str(rest);

    scrubbed
}

/// `query` with the value of each parameter that names a password, secret or token hidden.
fn scrub_query(query: &str) -> String {
    query
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((name, _))
                if ["pass", "pwd", "secret", "token", "key"]
                    .iter()
                    .any(|word| name.to_ascii_lowercase().contains(word)) =>
            {
                format!("{name}=***")
            }
            _ => pair.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(test)]
mod tests {
    use super::scrub;

    #[test]
    fn passwords_in_urls_are_hidden() {
        assert_eq!(
            scrub("can't reach postgres://app:secret@db:5432/tenant_acme: refused"),
            "can't reach postgres://app:***@db:5432/tenant_acme: refused"
        );
        assert_eq!(
            scrub("mysql://root@db/x and sqlite://a/b.sqlite"),
            "mysql://root@db/x and sqlite://a/b.sqlite"
        );
        assert_eq!(scrub("`postgres://u:p@h`"), "`postgres://u:***@h`");
    }

    #[test]
    fn passwords_that_arent_encoded_or_are_in_the_query_are_hidden_too() {
        assert_eq!(
            scrub("postgres://app:se/cr?et#x@db/acme refused"),
            "postgres://app:***@db/acme refused"
        );
        assert_eq!(
            scrub("postgres://db/acme?user=app&password=secret&sslmode=require"),
            "postgres://db/acme?user=app&password=***&sslmode=require"
        );
        assert_eq!(
            scrub("mysql://db/x?sslpassword=a&PWD=b&api_token=c"),
            "mysql://db/x?sslpassword=***&PWD=***&api_token=***"
        );
    }
}

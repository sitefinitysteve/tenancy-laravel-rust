//! `tenants:check`: what's wrong with the application's tenants, without changing anything.

use std::collections::{BTreeMap, BTreeSet};

use laravel::console::clap;
use laravel::db::{self, AssertSqlSafe, Connection, Driver};

use crate::config::Isolation;
use crate::database::driver_of;
use crate::storage::{DiskScan, DiskUsage};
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

impl Report {
    /// Makes pending or unreadable tenant migrations a problem rather than a warning, for
    /// `--require-migrated`. Rows mode keeps no tenant migrations of its own to check, so it's
    /// refused there rather than passed.
    pub(crate) fn require_migrated(&mut self, isolation: Isolation) {
        for finding in &mut self.findings {
            if matches!(finding.code, "migrations-pending" | "migrations-unverified") {
                finding.level = Level::Fail;
            }
        }
        if isolation == Isolation::Rows {
            self.findings.push(Finding::fail(
                "migrations-unsupported",
                None,
                "`--require-migrated` checks each tenant's own database, and with shared tables \
                 tenants have none: they use your central migrations. `migrate:status --database` \
                 with your central connection's name lists them, but exits with `0` even when \
                 some are pending",
            ));
        }
    }
}

/// A missing measurement is unavailable, never an estimate of zero.
#[derive(serde::Serialize)]
pub(crate) struct Usage {
    pub tenant: String,
    pub local_leases: usize,
    pub storage_bytes: Option<i64>,
    pub database_sessions: Option<i64>,
    /// The tenant's files on each disk `--disk` names.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disks: Vec<DiskUsage>,
}

/// The disks `tenants:check --resources` measures. Only the ones named are read, since a bucket
/// can charge for every listing and lookup.
#[derive(Debug, clap::Args)]
pub struct Disks {
    /// Count each tenant's files and bytes on this disk. Repeat the option to name several.
    #[arg(long = "disk", value_name = "NAME", requires = "resources")]
    names: Vec<String>,
    /// The most files to look up for each tenant on each disk.
    #[arg(long, value_name = "FILES", default_value_t = 1000, requires = "names",
          value_parser = clap::value_parser!(u32).range(1..))]
    disk_limit: u32,
    /// The most time to spend measuring disks in the whole run.
    #[arg(long, value_name = "SECONDS", default_value_t = 60, requires = "names",
          value_parser = clap::value_parser!(u32).range(1..=86_400))]
    disk_timeout: u32,
}

impl Disks {
    pub(crate) fn scan(self) -> laravel::Result<DiskScan> {
        DiskScan::new(
            self.names,
            self.disk_limit.into(),
            std::time::Duration::from_secs(self.disk_timeout.into()),
        )
    }
}

impl Usage {
    /// Use the connection the check already validated. Never request extra privileges
    /// or print measurement errors that could include a server URL.
    async fn measure(&mut self, connection: &str, isolation: Isolation) -> laravel::Result<()> {
        let connection = db::connection(connection)?;
        let sql = match (connection.driver(), isolation) {
            (Driver::Sqlite, Isolation::Database) => {
                "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()"
            }
            (Driver::Postgres, Isolation::Database) => {
                self.database_sessions = connection.query(
                    "SELECT numbackends::bigint FROM pg_catalog.pg_stat_database WHERE datname = current_database()"
                ).select().await.ok().and_then(|rows| rows.first()?.try_get(0).ok());
                "SELECT pg_catalog.pg_database_size(current_database())"
            }
            (Driver::Postgres, Isolation::Schema) => {
                "SELECT SUM(pg_catalog.pg_total_relation_size(c.oid))::bigint \
                 FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON c.relnamespace = n.oid \
                 WHERE n.nspname = current_schema() AND c.relkind IN ('r', 'm')"
            }
            (Driver::MySql | Driver::MariaDb, Isolation::Database) => {
                "SELECT CAST(SUM(data_length + index_length) AS SIGNED) \
                 FROM information_schema.tables WHERE table_schema = DATABASE()"
            }
            _ => return Ok(()),
        };
        let rows = connection.query(sql).select().await?;
        self.storage_bytes = rows.first().and_then(|row| row.try_get(0).ok());
        Ok(())
    }
}

/// What `tenants:check` found, and how many tenants it looked at.
pub(crate) struct Report {
    pub tenants: usize,
    pub usage: Vec<Usage>,
    pub findings: Vec<Finding>,
}

impl Tenancy {
    /// Looks over the application's tenants and their databases, and reports what's wrong.
    pub(crate) async fn check(&self, resources: bool, mut scan: DiskScan) -> Report {
        let mut usage = Vec::new();
        let mut findings = Vec::new();
        if !self.config.strict {
            findings.push(Finding::warn(
                "strict-off",
                None,
                "`TENANCY_STRICT` is off, so work that loses its tenant, such as a job without \
                 `TenantAware`, runs on your central database instead of failing: turn it on",
            ));
        }
        let isolation = self.config.isolation;
        if let Err(error) = self.check_isolation_column().await {
            findings.push(Finding::fail("isolation", None, scrub(&error.to_string())));
            return Report {
                tenants: 0,
                usage,
                findings,
            };
        }
        findings.extend(cache_findings(
            &laravel::config().cache,
            self.cache_isolation(),
            self.config.strict,
            crate::framework::check_worker_cache().await,
        ));
        // Without them no tenant can be entered, so the rest of the report would only repeat it.
        if let Err(error) =
            crate::lifecycle::require_now(self, crate::lifecycle::Needs::of(self)).await
        {
            findings.push(Finding::fail(
                "lifecycle-tables",
                None,
                scrub(&error.to_string()),
            ));
        }
        // Tenants with a teardown are closed for good: their databases are meant to go.
        let mut closed = Vec::new();
        if crate::lifecycle::turned_on(self) {
            match crate::lifecycle::unfinished().await {
                Ok(unfinished) => {
                    for (id, key, status, stage, failure, stalled) in unfinished {
                        if status == crate::lifecycle::Status::Held {
                            let code = failure
                                .as_deref()
                                .filter(|code| crate::lifecycle::valid_reason(code))
                                .unwrap_or("held");
                            findings.push(Finding::warn(
                                "held",
                                Some(&key),
                                format!("administrative hold ({code})"),
                            ));
                            continue;
                        }
                        if !stalled {
                            continue;
                        }
                        let (code, what) = match status {
                            crate::lifecycle::Status::Failed => (
                                "deprovision-failed",
                                format!(
                                    "its teardown `{id}` failed at `{stage}` ({})",
                                    failure.as_deref().unwrap_or("error")
                                ),
                            ),
                            _ => (
                                "deprovision-stalled",
                                format!(
                                    "its teardown `{id}` is {} at `{stage}`, and nothing has \
                                     moved it on for a while",
                                    status.label()
                                ),
                            ),
                        };
                        findings.push(Finding::fail(
                            code,
                            Some(&key),
                            format!(
                                "{what}: run `tenants:prune --operation {id}`, or check the \
                                 scheduler runs `tenants:prune`"
                            ),
                        ));
                    }
                }
                Err(error) => findings.push(Finding::fail(
                    "deprovision-unreadable",
                    None,
                    scrub(&error.to_string()),
                )),
            }
            match crate::lifecycle::closed_ids().await {
                Ok(ids) => closed = ids,
                Err(error) => findings.push(Finding::fail(
                    "deprovision-unreadable",
                    None,
                    scrub(&error.to_string()),
                )),
            }
        }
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
                    usage,
                    findings,
                };
            }
        };

        let closed_ids =
            crate::scope::IdIndex::recorded(closed.iter().map(|row| row.tenant_id.as_str()));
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
            let mut sample = if resources && is_key(key) && keys[key] == 1 {
                usage.push(Usage {
                    tenant: key.to_owned(),
                    local_leases: self.local_leases(tenant),
                    storage_bytes: None,
                    database_sessions: None,
                    disks: scan.unmeasured(),
                });
                usage.last_mut()
            } else {
                None
            };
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
                // Nothing else here runs as a tenant with shared tables. Binding refuses one
                // that isn't ready, which leaves its disks unmeasured.
                if let Some(sample) = &mut sample
                    && !scan.is_empty()
                    && let Ok(bound) = self.bound(tenant).await
                {
                    sample.disks = crate::scope::enter(bound, scan.measure()).await;
                    crate::events::disk_scanned(tenant, &sample.disks).await;
                }
                continue;
            }
            let isolation = match self.isolation_of(tenant) {
                Ok(mode) => mode,
                Err(error) => {
                    findings.push(Finding::fail("isolation", Some(key), error.to_string()));
                    continue;
                }
            };
            // A torn-down tenant is closed for good, and isn't checked like an open one. A
            // finished teardown's database is checked to be gone, where the tenant still names
            // the database it dropped.
            if let Some(position) = closed_ids.first(&tenant.id, tenant.ulid) {
                let teardown = &closed[position];
                let named = self.database(tenant).ok();
                if teardown.completed
                    && teardown.isolation == isolation.as_str()
                    && named.as_deref() == Some(teardown.target.as_str())
                {
                    match self.target_exists(tenant).await {
                        Ok(false) => {}
                        Ok(true) => findings.push(Finding::fail(
                            "deprovision-leftover",
                            Some(key),
                            format!(
                                "the tenant was torn down, and a database named `{}`, as its \
                                 was, is there again: it's found by its name alone, so find out \
                                 what made it, such as a restored backup, before you drop it",
                                teardown.target
                            ),
                        )),
                        Err(error) => findings.push(Finding::warn(
                            "deprovision-unverified",
                            Some(key),
                            format!(
                                "whether the torn-down tenant's database is gone couldn't be \
                                 checked: {}",
                                scrub(&error.to_string())
                            ),
                        )),
                    }
                }
                continue;
            }
            let database = match self.database(tenant) {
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

            self.check_tenant(tenant, &database, &mut findings, sample, &mut scan)
                .await;
        }

        // The same name can also appear under a different server URL, or as a schema.
        let mut by_name: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for databases in claimed.values() {
            for (database, keys) in databases {
                by_name.entry(database).or_default().extend(keys);
            }
        }
        for (database, keys) in by_name {
            if keys.len() > 1 {
                let keys = keys
                    .iter()
                    .map(|key| format!("`{key}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                findings.push(Finding::fail(
                    "database-shared",
                    None,
                    format!(
                        "the tenants {keys} all have the database `{database}`, so the package refuses \
                         them until each has a name of its own"
                    ),
                ));
            }
        }
        drop(closed_ids);
        let current_ids = (!closed.is_empty()).then(|| {
            crate::scope::IdIndex::current(
                tenants
                    .iter()
                    .map(|tenant| (tenant.id.as_str(), tenant.ulid)),
            )
        });
        for isolation in [Isolation::Schema, Isolation::Database] {
            if !self.mixed() && isolation != self.config.isolation {
                continue;
            }
            // What finished teardowns dropped for tenants whose rows are gone since: found again,
            // it's reported as a leftover, not as a database no tenant has.
            let deleted: Vec<&crate::lifecycle::Closed> = closed
                .iter()
                .filter(|closed| {
                    closed.completed
                        && closed.isolation == isolation.as_str()
                        && !current_ids
                            .as_ref()
                            .is_some_and(|ids| ids.contains_recorded(&closed.tenant_id))
                })
                .collect();
            self.find_orphans(isolation, &claimed, &deleted, &mut findings)
                .await;
        }
        find_unowned_records(&tenants, &mut findings).await;
        find_attachments_under_other_keys(&tenants, &mut findings).await;
        find_case_blind_attachments(&mut findings).await;
        find_reused_primary_keys(self.catalog.table, &mut findings).await;

        Report {
            tenants: tenants.len(),
            usage,
            findings,
        }
    }

    /// Checks that the tenant's work can reach its database, that the database is its own and
    /// fully migrated, and that its own role, if it has one, can't reach the central database.
    async fn check_tenant(
        &self,
        tenant: &Entry,
        database: &str,
        findings: &mut Vec<Finding>,
        sample: Option<&mut Usage>,
        scan: &mut DiskScan,
    ) {
        let key = tenant.key.as_str();
        // A tenant that isn't ready yet has no work running as it, and its database is its
        // provisioning's to build, so there's nothing to check until it's ready.
        match crate::provisioning::readiness(self, tenant).await {
            Ok(crate::provisioning::Readiness::Ready) => {}
            Ok(crate::provisioning::Readiness::NeedsAdoption) => {
                findings.push(Finding::warn(
                    "needs-adoption",
                    Some(key),
                    "the tenant is set up, but not under the key or at the database its \
                     provisioning was recorded with, so nothing runs as it: check it as it is \
                     with `provisioning:adopt`",
                ));
                return;
            }
            Ok(crate::provisioning::Readiness::NotReady) => {
                findings.push(Finding::warn(
                    "not-ready",
                    Some(key),
                    "the tenant isn't ready, so nothing runs as it: its provisioning hasn't finished, \
                     or it was made before provisioning was turned on and needs `provisioning:adopt`",
                ));
                return;
            }
            // No tenant whose readiness can't be read can work, so it isn't a mere warning.
            Err(error) => {
                findings.push(Finding::fail(
                    "provisioning-unreadable",
                    Some(key),
                    format!(
                        "whether the tenant is ready can't be read, so nothing can run as it: {error}"
                    ),
                ));
                return;
            }
        }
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
        match self.bound(tenant).await {
            Ok(bound) => {
                if let Some(sample) = sample
                    && let Ok(isolation) = self.isolation_of(tenant)
                {
                    let connection = bound.connection.clone();
                    crate::scope::enter(bound, async {
                        let _ = sample.measure(&connection, isolation).await;
                        if !scan.is_empty() {
                            sample.disks = scan.measure().await;
                        }
                    })
                    .await;
                    crate::events::disk_scanned(tenant, &sample.disks).await;
                }
            }
            Err(error) => {
                findings.push(Finding::fail(
                    "database-unreachable",
                    Some(key),
                    format!("the tenant's work can't run: {error}"),
                ));
                return;
            }
        }
        match self.is_built(tenant).await {
            Ok(true) => {}
            Ok(false) => findings.push(Finding::warn(
                "migrations-pending",
                Some(key),
                "the tenant's database hasn't run every tenant migration: run `tenants:migrate`",
            )),
            // Kept apart from pending: running `tenants:migrate` can't fix a history that can't
            // be read.
            Err(error) => findings.push(Finding::warn(
                "migrations-unverified",
                Some(key),
                format!(
                    "which tenant migrations the tenant's database has run can't be read: {error}"
                ),
            )),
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
        if self.isolation_of(tenant)? != Isolation::Database {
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
                 ... FROM PUBLIC` there after granting `CONNECT` to your application's role and any schema logins"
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
        deleted: &[&crate::lifecycle::Closed],
        findings: &mut Vec<Finding>,
    ) {
        let prefix = self.config.database_prefix.as_str();
        if prefix.is_empty() {
            return;
        }
        let mut servers: BTreeSet<String> = claimed
            .keys()
            .filter(|server| server.is_empty() == (isolation == Isolation::Schema))
            .cloned()
            .collect();
        if isolation == Isolation::Schema {
            servers.insert(String::new());
        } else if let Ok(central) = self.central_url() {
            servers.insert(central.to_owned());
        }

        // Where each deleted tenant's database was, matched by the server it's found on too, not
        // only by its name: a database of the same name on another server is someone else's.
        let mut checked = vec![false; deleted.len()];
        for server in servers {
            // The schemas are in the central database, on the central server.
            let at = if server.is_empty() {
                self.central_url()
                    .map(ToOwned::to_owned)
                    .unwrap_or_default()
            } else {
                server.clone()
            };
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
            for (closed, checked) in deleted.iter().zip(checked.iter_mut()) {
                if self
                    .location_on(isolation, &closed.target, &at)
                    .ok()
                    .as_deref()
                    == Some(&closed.location)
                {
                    *checked = true;
                }
            }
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
                    let location = self.location_on(isolation, &name, &at).ok();
                    if let Some(closed) = deleted.iter().find(|closed| {
                        closed.target == name && location.as_deref() == Some(&closed.location)
                    }) {
                        findings.push(Finding::fail(
                            "deprovision-leftover",
                            Some(&closed.tenant_key),
                            format!(
                                "the tenant was torn down and deleted, and a {kind} named \
                                 `{name}`, as its was, is there again: it's found by its name \
                                 alone, so find out what made it, such as a restored backup, \
                                 before you drop it"
                            ),
                        ));
                        continue;
                    }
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
        for (closed, checked) in deleted.iter().zip(checked) {
            if !checked {
                findings.push(Finding::warn(
                    "deprovision-unverified",
                    Some(&closed.tenant_key),
                    format!(
                        "the tenant was torn down and deleted, and its {} `{}` was on a server no \
                         tenant uses now, so whether it's back couldn't be checked",
                        if isolation == Isolation::Schema {
                            "schema"
                        } else {
                            "database"
                        },
                        closed.target
                    ),
                ));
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
                let Some(directory) = crate::tenancy::sqlite_path(&file)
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
    for table in [
        crate::settings::TABLE,
        crate::sync::TABLE,
        crate::provisioning::TABLE,
    ] {
        let recorded = crate::scope::central(async {
            if !db::manager()
                .default_connection()?
                .schema()
                .has_table(table)
                .await?
            {
                return Ok(Vec::new());
            }
            // From the writer, like the tenants: a replica that's behind would still have rows
            // a tenant deleted a moment ago left.
            db::table(table)
                .use_write_connection()
                .pluck::<String>("tenant_id")
                .await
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

/// Warns about synced records' attachments recorded under a key their tenant doesn't have now:
/// left by a tenant removed without its model's events, whose primary key a later tenant was
/// given, or made before the tenant was renamed without `rename`. They reach no tenant.
async fn find_attachments_under_other_keys(tenants: &[Entry], findings: &mut Vec<Finding>) {
    let keys: std::collections::BTreeMap<&str, &str> = tenants
        .iter()
        .map(|tenant| (tenant.id.as_str(), tenant.key.as_str()))
        .collect();
    let recorded = crate::scope::central(async {
        if !db::manager()
            .default_connection()?
            .schema()
            .has_table(crate::sync::TABLE)
            .await?
        {
            return Ok(Vec::new());
        }
        db::table(crate::sync::TABLE)
            .select(["tenant_id", "tenant_key"])
            .use_write_connection()
            .get::<(String, String)>()
            .await
    })
    .await;
    let recorded = match recorded {
        Ok(recorded) => recorded,
        Err(error) => {
            findings.push(Finding::warn(
                "records-unreadable",
                None,
                format!("`{}` couldn't be read: {error}", crate::sync::TABLE),
            ));
            return;
        }
    };
    let elsewhere: BTreeSet<&str> = recorded
        .iter()
        .filter(|(id, key)| keys.get(id.as_str()).is_some_and(|now| now != key))
        .map(|(id, _)| id.as_str())
        .collect();
    for id in elsewhere {
        findings.push(Finding::warn(
            "attachments-under-another-key",
            keys.get(id).copied(),
            format!(
                "`{}` has attachments under this tenant's primary key made under another key, so \
                 they reach no one: left by a tenant removed without its model's events, or made \
                 before this tenant was renamed without `tenant.rename(..)`. Give it its old \
                 key back and then rename it, or delete them once you're sure they're no one's",
                crate::sync::TABLE
            ),
        ));
    }
}

/// Warns when SQLite can give a new tenant the primary key of a deleted one: a table whose
/// `INTEGER PRIMARY KEY` isn't `AUTOINCREMENT` hands out the highest primary key again once its
/// row is deleted. The package tells tenants apart by their primary keys.
async fn find_reused_primary_keys(table: &'static str, findings: &mut Vec<Finding>) {
    let reused = crate::scope::central(async {
        let central = db::manager().default_connection()?;
        if central.driver() != Driver::Sqlite {
            return Ok(false);
        }
        let made = central
            .query(
                // SQLite's names ignore case: a table made as `Tenants` is the `tenants` table.
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ? COLLATE NOCASE",
            )
            .bind(table)
            .use_write_connection()
            .select()
            .await?;
        let Some(sql) = made
            .first()
            .map(|row| row.try_get::<Option<String>>(0))
            .transpose()?
            .flatten()
        else {
            return Ok(false);
        };
        // SQLite hands a deleted row's primary key out again only when the key is the table's
        // rowid and isn't `AUTOINCREMENT`. A table without a rowid, or whose primary key isn't
        // its rowid, as one declared `DESC` isn't, keeps that key in an index of its own.
        if declares_autoincrement(&sql) {
            return Ok(false);
        }
        let indexed = central
            .query("SELECT COUNT(*) FROM pragma_index_list(?) WHERE origin = 'pk'")
            .bind(table)
            .use_write_connection()
            .select()
            .await?;
        let indexed: i64 = indexed.first().map_or(Ok(0), |row| row.try_get(0))?;
        if indexed > 0 {
            return Ok(false);
        }
        let keys = central
            .query("SELECT type FROM pragma_table_info(?) WHERE pk > 0")
            .bind(table)
            .use_write_connection()
            .select()
            .await?;
        let types = keys
            .iter()
            .map(|row| row.try_get::<String>(0))
            .collect::<laravel::Result<Vec<_>>>()?;

        Ok::<_, laravel::Error>(
            matches!(types.as_slice(), [only] if only.eq_ignore_ascii_case("INTEGER")),
        )
    })
    .await;
    if matches!(reused, Ok(true)) {
        findings.push(Finding::warn(
            "primary-keys-reused",
            None,
            format!(
                "the `{table}` table's primary key isn't `AUTOINCREMENT`, so SQLite gives a new \
                 tenant the primary key of the last tenant deleted. A tenant is told apart from the \
                 tenants before it by its primary key: make the column `AUTOINCREMENT`, as \
                 `table.id()` does, or use ULIDs"
            ),
        ));
    }
}

/// Whether the `CREATE TABLE` statement `sql` declares a column `AUTOINCREMENT`, as a keyword:
/// the word in a comment, a string, or a quoted name doesn't count.
fn declares_autoincrement(sql: &str) -> bool {
    let mut words = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '-' if chars.peek() == Some(&'-') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
                words.push(' ');
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
                words.push(' ');
            }
            '\'' | '"' | '`' | '[' => {
                let close = if c == '[' { ']' } else { c };
                for c in chars.by_ref() {
                    if c == close {
                        break;
                    }
                }
                words.push(' ');
            }
            c => words.push(c),
        }
    }

    // A name SQLite reads without quotes can hold `$` and any character outside ASCII, so
    // `name$AUTOINCREMENT` is one name, not the keyword.
    words
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$' || !c.is_ascii()))
        .any(|word| word.eq_ignore_ascii_case("AUTOINCREMENT"))
}

/// Fails when the table of synced records' attachments compares tenants' primary keys without
/// regard to case, as MySQL's default collation does in one made before 0.19. Then a tenant `abc`
/// shares a key in it with a deleted tenant `AbC`, and the package can't keep both of their
/// attachments.
async fn find_case_blind_attachments(findings: &mut Vec<Finding>) {
    let collations = crate::scope::central(async {
        let central = db::manager().default_connection()?;
        if !matches!(central.driver(), Driver::MySql | Driver::MariaDb) {
            return Ok(Vec::new());
        }
        let rows = central
            .query(
                "SELECT CAST(column_name AS CHAR), CAST(collation_name AS CHAR) \
                 FROM information_schema.columns \
                 WHERE table_schema = DATABASE() AND table_name = 'tenant_resources' \
                 AND column_name IN ('resource_id', 'tenant_id')",
            )
            .use_write_connection()
            .select()
            .await?;

        rows.iter()
            .map(|row| Ok((row.try_get::<String>(0)?, row.try_get::<Option<String>>(1)?)))
            .collect::<laravel::Result<Vec<_>>>()
    })
    .await;
    match collations {
        Ok(collations) => {
            let blind: Vec<&str> = collations
                .iter()
                .filter(|(_, collation)| !collation.as_deref().is_some_and(|c| c.ends_with("_bin")))
                .map(|(column, _)| column.as_str())
                .collect();
            if !blind.is_empty() {
                findings.push(Finding::fail(
                    "attachments-ignore-case",
                    None,
                    format!(
                        "`{}` compares {} without regard to case, so a tenant `abc` shares \
                         attachments with a deleted tenant `AbC`: give them the `utf8mb4_bin` \
                         collation (see the upgrade guide)",
                        crate::sync::TABLE,
                        blind
                            .iter()
                            .map(|column| format!("`{column}`"))
                            .collect::<Vec<_>>()
                            .join(" and ")
                    ),
                ));
            }
        }
        Err(error) => findings.push(Finding::warn(
            "records-unreadable",
            None,
            format!(
                "`{}`'s collation couldn't be read: {error}",
                crate::sync::TABLE
            ),
        )),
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

/// Whether `store` is one of the package's tenant stores.
pub(crate) fn is_tenant_store(store: &laravel::config::cache::StoreConfig) -> bool {
    matches!(store, laravel::config::cache::StoreConfig::Custom(_))
        && crate::cache::is_tenant_driver(store.driver())
}

/// The stores the cache store `name` keeps its entries in: itself, or, for a failover store,
/// every store it fails over to, however deeply nested.
pub(crate) fn cache_leaves<'a>(
    cache: &'a laravel::config::cache::Cache,
    name: &str,
) -> Vec<(String, &'a laravel::config::cache::StoreConfig)> {
    fn walk<'a>(
        cache: &'a laravel::config::cache::Cache,
        name: &str,
        seen: &mut Vec<String>,
        leaves: &mut Vec<(String, &'a laravel::config::cache::StoreConfig)>,
    ) {
        if seen.iter().any(|visited| visited == name) {
            return;
        }
        seen.push(name.to_owned());
        match cache.stores.get(name) {
            Some(laravel::config::cache::StoreConfig::Failover(failover)) => {
                for member in &failover.stores {
                    walk(cache, member, seen, leaves);
                }
            }
            Some(store) => leaves.push((name.to_owned(), store)),
            None => {}
        }
    }

    let mut leaves = Vec::new();
    walk(cache, name, &mut Vec::new(), &mut leaves);

    leaves
}

/// What `tenants:check` says about the default cache store: whether every tenant shares its
/// keys, as a Redis, memory or custom store does, and a database store does in rows isolation or
/// when it's pinned to one connection or schema. A failover store is looked at through each store
/// it uses, and its locks through its first store, the only one Laravel keeps locks in.
fn cache_findings(
    cache: &laravel::config::cache::Cache,
    isolation: Isolation,
    strict: bool,
    worker_cache: Option<laravel::Result<()>>,
) -> Vec<Finding> {
    use laravel::config::cache::StoreConfig;

    let mut walk = CacheWalk {
        cache,
        isolation,
        findings: Vec::new(),
        seen: BTreeSet::new(),
        apart_before: false,
        queue_uses_default: worker_cache.is_none(),
    };
    walk.store(&cache.default, None, true);

    if let Some(checked) = worker_cache {
        if let Err(error) = checked {
            walk.findings.push(Finding::fail(
                "cache-queue-signals",
                None,
                format!(
                    "the selected queue cache could not be read ({error:#}). Check its Redis \
                     value and lock connections. Stop workers with your supervisor until you \
                     can verify pause and continue"
                ),
            ));
        }
        return walk.findings;
    }

    let leaves = cache_leaves(cache, &cache.default);
    // Workers read signals before they have a job. These are values, so a named lock
    // connection makes no difference, even when it lets unique jobs release their locks.
    if strict
        && !leaves.is_empty()
        && leaves.iter().all(|(_, store)| {
            is_tenant_store(store)
                || matches!(store, StoreConfig::Database(database) if database.connection.is_none())
        })
    {
        walk.findings.push(Finding::warn(
            "cache-queue-signals",
            None,
            format!(
                "with `TENANCY_STRICT`, queue workers can't read `{}` outside a tenant. \
                 `queue:restart`, `queue:pause`, `queue:continue` and `max_errors` won't work, \
                 even on Redis queues. Keep the tenant cache isolated. Use your process \
                 supervisor to stop workers and set `tries` or `retry_for`. \
                 https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/cache#strict-mode",
                cache.default
            ),
        ));
    }

    // Laravel takes a unique job's lock as the tenant and releases it outside the tenant.
    if !leaves.is_empty() && leaves.iter().all(|(_, store)| is_tenant_store(store)) {
        walk.findings.push(Finding::warn(
            "cache-tenant-queue-locks",
            None,
            format!(
                "a `unique` job a tenant queues outside a batch stays locked for good once it \
                 has run, since the default cache store `{}` is a tenant store: `unique_for` \
                 stays locked until it expires, and `debounce_for` holds nothing back. See \
                 https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/cache#queued-jobs",
                cache.default
            ),
        ));
    }

    walk.findings
}

/// The walk `cache_findings` takes through the cache stores.
struct CacheWalk<'a> {
    cache: &'a laravel::config::cache::Cache,
    isolation: Isolation,
    findings: Vec<Finding>,
    seen: BTreeSet<String>,
    /// Whether a store an earlier failover member tried first keeps each tenant apart.
    apart_before: bool,
    queue_uses_default: bool,
}

impl CacheWalk<'_> {
    /// Looks at the store `name`, which the failover store `through` leads to, if it isn't the
    /// default store itself. `locks` says whether it's the store that holds the default store's
    /// locks.
    fn store(&mut self, name: &str, through: Option<&str>, locks: bool) {
        use laravel::config::cache::StoreConfig;

        if !self.seen.insert(name.to_owned()) {
            return;
        }
        let Some(store) = self.cache.stores.get(name) else {
            return;
        };
        let which = match through {
            None => format!("the default cache store `{name}`"),
            Some(failover) => format!("the cache store `{name}`, which `{failover}` fails over to"),
        };
        let shared = match store {
            StoreConfig::Discard => false,
            StoreConfig::Failover(failover) => {
                for (index, member) in failover.stores.iter().enumerate() {
                    self.store(member, Some(name), locks && index == 0);
                }
                return;
            }
            StoreConfig::Database(_) if self.isolation == Isolation::Rows => true,
            StoreConfig::Database(database) => {
                self.database(name, &which, database, locks);
                false
            }
            // The package's own stores name every entry and lock after their owner.
            StoreConfig::Custom(custom) if crate::cache::is_tenant_driver(&custom.driver) => {
                self.apart_before = true;
                false
            }
            _ => true,
        };
        if !shared {
            return;
        }
        // Laravel keeps unique-job locks in the store that holds locks, and its password reset
        // tokens and login and two-factor throttles with the values.
        let built_ins = if locks && self.queue_uses_default {
            "Laravel's own password reset tokens, login and two-factor throttles, and unique-job \
             locks are kept there too, under keys that don't name the tenant"
        } else {
            "Laravel's own password reset tokens, and login and two-factor throttles, are kept \
             there too, under keys that don't name the tenant"
        };
        let (code, message) = if through.is_some() && self.apart_before {
            (
                "cache-failover-shared",
                format!(
                    "{which} keeps one set of keys for every tenant, so values written while the \
                     stores before it are down are shared between tenants: prefix your keys with \
                     `tenancy::cache::key`, or fail over to another database store. {built_ins}"
                ),
            )
        } else if let StoreConfig::Custom(custom) = store {
            (
                "cache-shared",
                format!(
                    "{which} uses the `{}` driver, which tenancy could not verify keeps tenants \
                     apart: if it wraps its store in `tenancy::cache::TenantStore`, check that \
                     the store has a namespace of its own; otherwise use `tenant-database` or \
                     `tenant-redis`, or prefix your keys with `tenancy::cache::key`. {built_ins}",
                    custom.driver
                ),
            )
        } else {
            let instead = match store {
                StoreConfig::Redis(_) => "use `tenant-redis`, with tenancy's `redis` feature, or ",
                StoreConfig::Database(_) => "use `tenant-database`, or ",
                StoreConfig::Memory => "use `tenant-memory`, or ",
                _ => "",
            };
            (
                "cache-shared",
                format!(
                    "{which} ({}) keeps one set of keys for every tenant: {instead}prefix your \
                     keys with `tenancy::cache::key`. {built_ins}",
                    store.driver()
                ),
            )
        };
        self.findings.push(Finding::warn(code, None, message));
    }

    /// Looks at a database store in database or schema isolation, where it's each tenant's own
    /// unless a connection, or in schema isolation a table's schema, pins it in one place.
    fn database(
        &mut self,
        name: &str,
        which: &str,
        database: &laravel::config::cache::DatabaseStore,
        locks: bool,
    ) {
        // Laravel reads the `DB_CACHE_*` variables for its `database` store only. A store the
        // application defines, or one it sets up again under that name, is set up in code.
        let built_in = name == "database";
        // A table named with its schema is that schema's, whatever the search path.
        let in_one_schema =
            |table: &str| self.isolation == Isolation::Schema && table.contains('.');
        // Every place the entries are pinned, and what to change for each, so following the
        // advice leaves no second warning behind.
        let mut pinned = Vec::new();
        let mut fixes = Vec::new();
        if let Some(connection) = &database.connection {
            pinned.push(format!("on the connection `{connection}`"));
            fixes.push(if built_in {
                format!(
                    "unset `DB_CACHE_CONNECTION`, or remove `.connection(\"{connection}\")` if you \
                     set the store up in code"
                )
            } else {
                format!("remove `.connection(\"{connection}\")` from the `{name}` store")
            });
        }
        if in_one_schema(&database.table) {
            pinned.push(format!(
                "in the table `{}`, which names its schema",
                database.table
            ));
            fixes.push(if built_in {
                "set `DB_CACHE_TABLE` to a name without a schema, or give the store such a \
                 `.table(..)` if you set it up in code"
                    .to_owned()
            } else {
                format!("give the `{name}` store a `.table(..)` without a schema")
            });
        }
        if !pinned.is_empty() {
            // Only stock queues depend on the default store's lock connection.
            let queue_locks = locks && self.queue_uses_default;
            let locks_follow = match &database.connection {
                Some(connection) if queue_locks && database.lock_connection.is_none() => {
                    format!(
                        " Its locks are kept there too: once it's removed, keep unique jobs' locks \
                     there with {}",
                        if built_in {
                            format!(
                                "`DB_CACHE_LOCK_CONNECTION={connection}`, or \
                             `.lock_connection(\"{connection}\")` in code"
                            )
                        } else {
                            format!("`.lock_connection(\"{connection}\")`")
                        }
                    )
                }
                _ => String::new(),
            };
            self.findings.push(Finding::warn(
                "cache-pinned",
                None,
                format!(
                    "{which} keeps every tenant's entries {}: {}, so each tenant's cache stays \
                     in its own database or schema, or use `tenant-database`, which keeps \
                     tenants apart in one set of tables.{locks_follow}",
                    pinned.join(" and "),
                    fixes.join(", and ")
                ),
            ));
        }
        if locks {
            let unique = if self.queue_uses_default {
                ", and put the tenant in each unique job's `unique_id` the same way"
            } else {
                ""
            };
            if let Some(connection) = &database.lock_connection {
                self.findings.push(Finding::warn(
                    "cache-locks-pinned",
                    None,
                    format!(
                        "{which} keeps every tenant's cache locks on the connection \
                         `{connection}`, under one set of names: name your locks with \
                         `tenancy::cache::key`{unique}"
                    ),
                ));
            } else if database.connection.is_none() && in_one_schema(&database.lock_table) {
                self.findings.push(Finding::warn(
                    "cache-locks-pinned",
                    None,
                    format!(
                        "{which} keeps every tenant's cache locks in the table `{}`, which names \
                         its schema, under one set of names: name your locks with \
                         `tenancy::cache::key`{unique}{}",
                        database.lock_table,
                        if self.queue_uses_default {
                            let setting = if name == "database" {
                                "`DB_CACHE_LOCK_CONNECTION`, or `.lock_connection(..)` in code"
                            } else {
                                "`.lock_connection(..)`"
                            };
                            format!(". Naming the schema doesn't pick a connection, so keep unique jobs' locks on your central connection with {setting}")
                        } else {
                            String::new()
                        }
                    ),
                ));
            }
        }
        self.apart_before |= database.connection.is_none() && !in_one_schema(&database.table);
    }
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

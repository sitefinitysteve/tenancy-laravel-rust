use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use hmac::{Hmac, KeyInit, Mac};
use laravel::Result;
use laravel::config::database::{ConnectionConfig, Host, Source};
use laravel::container::Inject;
use laravel::context::Context;
use laravel::db::AssertSqlSafe;
use laravel::db::{self, Migrations};
use sha2::Sha256;

pub(crate) use crate::config::Isolation;
use crate::config::TenancyConfig;
use crate::framework;
use crate::scope::{Bound, Lease};
use crate::tenant::{Catalog, Entry, Selection};

#[derive(Clone, PartialEq, Eq)]
struct Destination {
    isolation: Isolation,
    name: String,
    server: Option<String>,
}

/// A tenant's registered connection.
struct Open {
    /// The name the connection is registered under. Each pool gets a name no pool had before, so
    /// work still bound to a pool that has since been closed fails, instead of finding the
    /// tenant's next pool, which may be another tenant's after the key is reused.
    connection: String,
    /// The primary key of the tenant the pool was opened for. Another tenant with the key gets a
    /// pool of its own.
    id: String,
    /// The database and server it points at.
    place: Destination,
    /// How much work is bound to the tenant right now.
    leased: Arc<AtomicUsize>,
    /// When it was last used, as a count of uses.
    used: u64,
    /// The primary key of the tenant it was last checked for, and when: that its database isn't
    /// the central one, a copy of it, or another tenant's. `None` after a check fails, until one
    /// passes.
    checked: Option<(String, Instant)>,
}

/// When each tenant key was last distrusted, as a count of uses, so a check that started before
/// then doesn't count. Kept apart from the pools, which come and go, and only ever read or written
/// with the pools' lock held.
#[derive(Default)]
struct Distrusted {
    keys: HashMap<String, u64>,
    /// Every key counts as distrusted up to here, once `keys` has been emptied to stay small.
    floor: u64,
}

/// Per-process pool counts. Connections within a pool are not counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolCounts {
    /// Pools registered for reuse.
    pub registered: usize,
    /// Registered pools held by at least one piece of work.
    pub leased: usize,
    /// Places held for pools being opened.
    pub reserved: usize,
}

/// Samples the current application's tenant pools without naming tenants.
pub async fn pool_counts() -> PoolCounts {
    let tenancy = Tenancy::resolve().await;
    let pools = tenancy
        .connected
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    PoolCounts {
        registered: pools.len(),
        leased: pools
            .values()
            .filter(|pool| pool.leased.load(Ordering::SeqCst) != 0)
            .count(),
        reserved: tenancy.reserved.load(Ordering::SeqCst),
    }
}

/// Expiry is checked on every read. Sweeping the whole map on every insertion would make
/// filling the cache quadratic and hold up every other request trying to identify a tenant.
#[derive(Default)]
struct Lookups {
    entries: HashMap<String, (Entry, Instant)>,
    swept: Option<Instant>,
}

impl Lookups {
    fn insert(&mut self, name: &str, tenant: &Entry, lifetime: Duration) {
        let now = Instant::now();
        if self.entries.len() >= REMEMBERED
            || self
                .swept
                .is_none_or(|at| now.duration_since(at) >= lifetime)
        {
            self.entries
                .retain(|_, (_, at)| now.duration_since(*at) < lifetime);
            self.swept = Some(now);
            // Even if every host is still fresh, the cache has to stay bounded.
            if self.entries.len() >= REMEMBERED {
                self.entries.clear();
            }
        }
        self.entries.insert(name.to_owned(), (tenant.clone(), now));
    }
}

/// The package's service: the application's tenants, and the database connection of each.
pub struct Tenancy {
    pub(crate) config: TenancyConfig,
    postgres: crate::PostgresConfig,
    pub(crate) catalog: Catalog,
    pub(crate) migrations: Migrations,
    pub(crate) migration_locks: Option<std::path::PathBuf>,
    /// The central connection's name and settings, which each tenant's connection starts from.
    pub(crate) central: (String, ConnectionConfig),
    /// Each registered tenant connection, by tenant key.
    connected: Mutex<HashMap<String, Open>>,
    /// Counts the pools opened, to give each one a connection name of its own.
    generations: AtomicU64,
    /// The pools of tenants being dropped that may still have work using them, by tenant key.
    /// Kept until that work is done, so a drop that's tried again waits for it too.
    closing: Mutex<HashMap<String, Vec<Closing>>>,
    /// The tenant keys being dropped, each with how many drops of it are under way. No new work
    /// binds to a key while it's here, so nothing starts writing while the tenant's data goes.
    /// Added to only with `connected` held, so work is either bound already, and counted in its
    /// pool's leases, or sees the mark.
    dropping: Mutex<HashMap<String, usize>>,
    /// One lock for each tenant key whose check is under way, so work that arrives meanwhile
    /// waits for that check instead of running one of its own.
    checking: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// When each tenant key was last distrusted. Locked only with `connected` held.
    distrusted: Mutex<Distrusted>,
    /// Counts the uses of tenants' connections, to tell which has gone unused longest.
    uses: AtomicU64,
    /// The room under `TENANCY_MAX_OPEN_TENANTS` held for pools that are about to open, with
    /// `TENANCY_OPEN_TENANT_WAIT`. Raised only with `connected` locked.
    reserved: Arc<AtomicUsize>,
    /// The tenants that requests named lately, for `TENANCY_LOOKUP_CACHE`.
    found: Mutex<Lookups>,
    /// Counts the times a tenant was forgotten, so a lookup that was under way meanwhile isn't
    /// remembered: it may have read a tenant that's gone now. Written with `found` locked.
    forgotten: AtomicU64,
    /// Set once the connections tenants may open have been compared with the server's limit.
    budget_checked: OnceLock<()>,
    /// The schemas on the central connection's search path, once it has been asked. They hold
    /// the central application's tables, so none of them can be a tenant's.
    central_schemas: OnceLock<Vec<String>>,
    pub(crate) isolation_checked: OnceLock<()>,
    /// In tests, the database the central connection is really on, once it has been asked.
    test_database: OnceLock<String>,
    /// With `TENANCY_SCHEMA_USERS`, the central database's name as the server spells it, which
    /// each tenant's own sign-in names.
    central_name: OnceLock<String>,
    pub(crate) testing: bool,
    /// In tests, `TENANCY_DATABASE_PREFIX` as it's configured. The prefix in `config` is the
    /// test's own there, and this is the one the names in a tenant's column are compared under.
    pub(crate) configured: Option<String>,
    /// In tests, the prefix whose leftover test databases are dropped before the first is created.
    pub(crate) sweep: Mutex<Option<String>>,
    pub(crate) sweep_schemas: Mutex<Option<String>>,
    /// Set once the central connection's role is known to be one row-level security applies to.
    role_checked: OnceLock<()>,
    /// The central models whose records are copied into tenants, from `TenancyServiceProvider::sync`.
    pub(crate) synced: Vec<crate::sync::Resource>,
    /// The tenant connections' copy tables found to have a unique index on their link column.
    pub(crate) linked: Mutex<std::collections::HashSet<String>>,
    /// The application's commands `tenants:run` may run, from `TenancyServiceProvider::tenant_command`.
    pub(crate) tenant_commands: Vec<crate::run::TenantCommand>,
    /// Whether tenants have settings, from `TenancyServiceProvider::settings`.
    pub(crate) settings: bool,
    pub(crate) public_slugs: Option<String>,
    /// How new tenants are set up, from `TenancyServiceProvider::provision_with`. With one, no
    /// tenant runs until its provisioning has made it ready.
    pub(crate) provisioning: Option<crate::provisioning::Recipe>,
    /// The events about pending tenants' databases made in this application, for telling them
    /// when their tenant is handed out.
    pub(crate) pool_events: crate::events::PoolEvents,
    /// When the central lifecycle tables the provider's options need were last found, so entry
    /// looks for them again once `TENANCY_CHECK_INTERVAL` has passed.
    pub(crate) lifecycle_checked: Mutex<Option<Instant>>,
}

impl std::fmt::Debug for Tenancy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Tenancy")
            .field("tenants", &self.catalog.model)
            .field("central", &self.central.0)
            .finish_non_exhaustive()
    }
}

impl Tenancy {
    pub(crate) fn new(
        config: TenancyConfig,
        postgres: crate::PostgresConfig,
        catalog: Catalog,
        migrations: Migrations,
        central: (String, ConnectionConfig),
        sweep: Option<String>,
    ) -> Self {
        let testing = sweep.is_some();
        Self {
            config,
            postgres,
            catalog,
            migrations,
            migration_locks: None,
            central,
            connected: Mutex::default(),
            generations: AtomicU64::new(0),
            checking: Mutex::default(),
            closing: Mutex::default(),
            dropping: Mutex::default(),
            distrusted: Mutex::default(),
            uses: AtomicU64::new(0),
            reserved: Arc::default(),
            found: Mutex::default(),
            forgotten: AtomicU64::new(0),
            budget_checked: OnceLock::new(),
            central_schemas: OnceLock::new(),
            isolation_checked: OnceLock::new(),
            test_database: OnceLock::new(),
            central_name: OnceLock::new(),
            testing,
            configured: sweep.clone(),
            sweep_schemas: Mutex::new(sweep.clone()),
            sweep: Mutex::new(sweep),
            role_checked: OnceLock::new(),
            synced: Vec::new(),
            linked: Mutex::default(),
            tenant_commands: Vec::new(),
            settings: false,
            public_slugs: None,
            provisioning: None,
            pool_events: crate::events::PoolEvents::default(),
            lifecycle_checked: Mutex::default(),
        }
    }

    /// The synced model whose records the table of attachments names `name`.
    ///
    /// # Errors
    ///
    /// Returns an error when no synced model is registered under that name, as for a job queued
    /// before the model stopped being synced.
    pub(crate) fn resource(&self, name: &str) -> Result<crate::sync::Resource> {
        self.synced
            .iter()
            .find(|resource| resource.name == name)
            .copied()
            .ok_or_else(|| {
                laravel::Error::msg(format!("no synced model's records are kept in `{name}`: register it with `.sync::<..>()`"),
                )
            })
    }

    /// # Panics
    ///
    /// Panics when the application doesn't register the package's provider.
    pub(crate) async fn resolve() -> Inject<Self> {
        match laravel::resolve::<Self>().await {
            Ok(tenancy) => tenancy,
            Err(_) => panic!(
                "tenancy isn't installed: add `tenancy::TenancyServiceProvider` to `with_providers` in `src/app.rs`"
            ),
        }
    }

    pub(crate) fn local_leases(&self, tenant: &Entry) -> usize {
        self.connected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&tenant.key)
            .filter(|pool| pool.id == tenant.id)
            .map_or(0, |pool| pool.leased.load(Ordering::SeqCst))
    }

    pub(crate) fn central_domains(&self) -> Vec<String> {
        central_domains(&self.config)
    }

    /// The tenant key `host` names: what comes before a central domain.
    ///
    /// With central domains inside one another, such as `example.com` and `app.example.com`, the
    /// longest that `host` ends with is the one it's under, whichever order they're listed in.
    pub(crate) fn subdomain(&self, host: &str) -> Option<String> {
        let host = host.to_ascii_lowercase();

        subdomain_roots(&self.config)
            .iter()
            .filter_map(|central| host.strip_suffix(central.as_str())?.strip_suffix('.'))
            .min_by_key(|key| key.len())
            .map(str::to_owned)
    }

    /// The tenant a request names with `key`, or a `404`. A key that can't be a tenant's, such as
    /// one with a capital letter, is a `404` without a query.
    pub(crate) async fn find_or_404(&self, key: &str) -> Result<Entry> {
        self.find_named(key, key, &self.catalog.find).await
    }

    /// The tenant a request's path names with `segment`, or a `404`, by the same rules as a key.
    pub(crate) async fn find_by_path(&self, segment: &str) -> Result<Entry> {
        // Remembered apart from keys: one tenant's path can be another's key.
        self.find_named(
            segment,
            &format!("path:{segment}"),
            &self.catalog.find_by_path,
        )
        .await
    }

    /// The tenant `find` finds for `key`, remembered as `name`, or a `404`.
    async fn find_named(&self, key: &str, name: &str, find: &crate::tenant::Find) -> Result<Entry> {
        // A reserved key names your platform, never a tenant, even one that has it already.
        if !is_key(key) || reserved(&self.config, key) {
            return Err(laravel::Error::from(crate::http::TenantNotFound));
        }

        let tenant = match self.remembered(name) {
            Some(tenant) => tenant,
            None => {
                let since = self.forgotten.load(Ordering::SeqCst);
                let tenant = find(key.to_owned())
                    .await?
                    .ok_or_else(|| laravel::Error::from(crate::http::TenantNotFound))?;
                self.remember(name, &tenant, since);

                tenant
            }
        };
        // A torn-down tenant is gone for good, which a `404` says, and maintenance doesn't.
        if tenant.down {
            Box::pin(crate::lifecycle::admit(self, &tenant)).await?;
        }

        tenant.open()
    }

    /// Whether `key` is reserved.
    pub(crate) fn is_reserved(&self, key: &str) -> bool {
        reserved(&self.config, key)
    }

    /// Refuses a new tenant whose key is reserved.
    ///
    /// # Errors
    ///
    /// Returns an error when `key` is one of `TENANCY_RESERVED_KEYS`, or names a central domain.
    pub(crate) fn refuse_reserved(&self, key: &str) -> Result<()> {
        if reserved(&self.config, key) {
            return Err(laravel::Error::msg(format!(
                "`{key}` is a reserved tenant key, which your platform keeps for itself: choose another, and \
                     check keys at sign-up with `tenancy::is_reserved` or the `TenantKey` rule. \
                     `TENANCY_RESERVED_KEYS` lists them"
            )));
        }

        Ok(())
    }

    /// The tenant `host` belongs to, by its subdomain or a domain of its own, or a `404`.
    ///
    /// A host is a central domain, a tenant's, or nobody's, and nobody's host reaches nothing: it
    /// never falls through to the central application. Ask about a host only once it's known not
    /// to be central.
    pub(crate) async fn find_by_host(&self, host: &str) -> Result<Entry> {
        if let Some(slug) = crate::slugs::from_host(self, host) {
            return crate::slugs::resolve(self, &slug).await;
        }
        match self.subdomain(host) {
            Some(key) => self.find_or_404(&key).await,
            None => self
                .find_by_domain(host)
                .await?
                .ok_or_else(|| laravel::Error::from(crate::http::TenantNotFound)),
        }
    }

    /// The tenant that owns the domain `host`, when one does and it takes requests.
    pub(crate) async fn find_by_domain(&self, host: &str) -> Result<Option<Entry>> {
        let name = format!("domain:{host}");
        let tenant = match self.remembered(&name) {
            Some(tenant) => Some(tenant),
            None => {
                let since = self.forgotten.load(Ordering::SeqCst);
                let tenant = (self.catalog.find_by_domain)(host.to_owned()).await?;
                if let Some(tenant) = &tenant {
                    self.remember(&name, tenant, since);
                }

                tenant
            }
        };

        if let Some(tenant) = tenant.as_ref().filter(|tenant| tenant.down) {
            Box::pin(crate::lifecycle::admit(self, tenant)).await?;
        }

        tenant.map(Entry::open).transpose()
    }

    /// The tenant a request named with `name` within the last `TENANCY_LOOKUP_CACHE`.
    fn remembered(&self, name: &str) -> Option<Entry> {
        let lifetime = Duration::from(self.config.lookup_cache);
        if lifetime.is_zero() {
            return None;
        }
        let found = self.found.lock().unwrap_or_else(PoisonError::into_inner);

        found
            .entries
            .get(name)
            .filter(|(_, at)| at.elapsed() < lifetime)
            .map(|(tenant, _)| tenant.clone())
    }

    /// Remembers the tenant a lookup that started at `since`, a count of the tenants forgotten,
    /// found. Not when a tenant has been forgotten since: what it found may be gone.
    fn remember(&self, name: &str, tenant: &Entry, since: u64) {
        let lifetime = Duration::from(self.config.lookup_cache);
        if lifetime.is_zero() || self.isolation_of(tenant).is_err() {
            return;
        }
        let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        if self.forgotten.load(Ordering::SeqCst) != since {
            return;
        }
        found.insert(name, tenant, lifetime);
    }

    /// The name of the tenant's database.
    ///
    /// # Errors
    ///
    /// Returns an error when the key can't be a tenant's, or the name can't be a database's. Both
    /// become part of a connection's name and URL, so neither may hold anything but the characters
    /// that are safe there.
    pub(crate) fn database(&self, tenant: &Entry) -> Result<String> {
        let key = tenant.key.as_str();
        let database = tenant.database.as_deref();
        let isolation = self.isolation_of(tenant)?;
        if !is_key(key) {
            return Err(laravel::Error::msg(format!(
                "`{key}` can't be a tenant key: a key is made of lowercase letters, digits, `-`, and `_`, \
                     and is at most 48 characters long"
            )));
        }
        if isolation == Isolation::Rows {
            // Tenants share the central database, so a tenant has no database to name.
            return Ok(key.to_owned());
        }
        let prefix = &self.config.database_prefix;
        let name = match (database, self.configured.as_deref()) {
            (None, _) => format!("{prefix}{key}"),
            (Some(stored), None) => stored.to_owned(),
            // In a test, the name in a tenant's column is the test's own too, like the names
            // keys give, so two tests never share a database and later runs clean both up. The
            // name is checked as it's stored first: what's refused outside tests is refused here.
            (Some(stored), Some(configured)) => {
                self.check_database(isolation, key, stored, stored)?;
                crate::testing::databases::named(prefix, configured, stored)
            }
        };
        self.check_database(isolation, key, &name, database.unwrap_or(&name))?;
        if isolation == Isolation::Schema && self.config.schema_roles {
            self.check_role_name(&name)?;
        }

        Ok(name)
    }

    /// Checks that `name` can name the database, or schema, of the tenant `key`, whose column
    /// holds `stored`: that it's safe in a connection's name and URL, and doesn't hold the
    /// central application's data.
    fn check_database(
        &self,
        isolation: Isolation,
        key: &str,
        name: &str,
        stored: &str,
    ) -> Result<()> {
        if !is_database(name) {
            // In a test the name is longer than the one stored, by the test's own prefix.
            let stored = if name == stored {
                String::new()
            } else {
                format!(", which is what `{stored}` is called in tests")
            };
            return Err(laravel::Error::msg(format!(
                "`{name}`{stored} can't be the database of the tenant `{key}`: a database name is made \
                     of lowercase letters, digits, `-`, and `_`, and is at most 63 characters long"
            )));
        }
        // Checked here, where creating, connecting to, and dropping a tenant's database all get
        // the name, so none of them can be pointed at the central application's own data.
        let reserved = match isolation {
            Isolation::Schema => {
                name == "public"
                    || name == "information_schema"
                    || name.starts_with("pg_")
                    || self.search_path()?.contains(&name)
                    || self.central_schema()? == Some(name)
                    || self
                        .central_schemas
                        .get()
                        .is_some_and(|schemas| schemas.iter().any(|schema| schema == name))
            }
            _ => {
                central_database(self.central_url()?) == name
                    || self
                        .central_endpoints()
                        .any(|url| central_database(url) == name)
                    || SYSTEM_DATABASES.contains(&name)
            }
        };
        if reserved {
            return Err(laravel::Error::msg(format!(
                "`{name}` holds the central application's data, so it can't be a tenant's"
            )));
        }

        Ok(())
    }

    /// The name other tenants are asked about to learn whether any shares the tenant's
    /// `database`: the one in the tenant's column, or the one its key gives.
    ///
    /// Outside tests that's `database` itself. In a test, `database` has the test's own prefix,
    /// and the tenants' columns hold the names as they're stored, so those are what's compared:
    /// two tenants share a database in a test exactly when they would outside one.
    fn stored_database<'a>(
        &'a self,
        tenant: &'a Entry,
        database: &'a str,
    ) -> (Cow<'a, str>, &'a str) {
        match self.configured.as_deref() {
            None => (
                Cow::Borrowed(database),
                self.config.database_prefix.as_str(),
            ),
            Some(configured) => (
                tenant.database.as_deref().map_or_else(
                    || Cow::Owned(format!("{configured}{}", tenant.key)),
                    Cow::Borrowed,
                ),
                configured,
            ),
        }
    }

    /// How the application keeps its tenants apart.
    ///
    /// # Errors
    ///
    /// Returns an error when the central database can't provide the kind `TENANCY_ISOLATION`
    /// names.
    pub(crate) fn validate_isolation(&self) -> Result<()> {
        if self.mixed()
            && (self.config.isolation == Isolation::Rows
                || crate::database::driver_of(self.central_url()?)?
                    != laravel::db::Driver::Postgres)
        {
            return Err(laravel::Error::msg(
                "an isolation column needs PostgreSQL and cannot be used with `TENANCY_ISOLATION=rows`",
            ));
        }
        let isolation = self.config.isolation;
        if isolation != Isolation::Database && !self.central_url()?.starts_with("postgres") {
            return Err(laravel::Error::msg(format!(
                "`TENANCY_ISOLATION={isolation}` needs a PostgreSQL central database: \
                 it relies on PostgreSQL's schemas and row-level security"
            )));
        }

        Ok(())
    }

    pub(crate) fn mixed(&self) -> bool {
        self.catalog.isolation_column.is_some()
    }

    pub(crate) fn uses_schemas(&self) -> bool {
        self.mixed() || self.config.isolation == Isolation::Schema
    }

    /// A schema-qualified cache table is shared as soon as one tenant uses a schema.
    pub(crate) fn cache_isolation(&self) -> Isolation {
        if self.mixed() {
            Isolation::Schema
        } else {
            self.config.isolation
        }
    }

    /// The pending pool hands out only usable tenants in the application's default mode.
    pub(crate) fn uses_default_isolation(&self, tenant: &Entry) -> bool {
        self.isolation_of(tenant)
            .is_ok_and(|mode| mode == self.config.isolation)
    }

    pub(crate) fn isolation_of(&self, tenant: &Entry) -> Result<Isolation> {
        match (self.mixed(), tenant.isolation) {
            (false, Selection::Configured) => Ok(self.config.isolation),
            (true, Selection::Stored(Isolation::Schema)) if tenant.server.is_none() => {
                Ok(Isolation::Schema)
            }
            (true, Selection::Stored(Isolation::Schema)) => Err(laravel::Error::msg(
                "a schema tenant cannot have its own database server",
            )),
            (true, Selection::Stored(Isolation::Database)) => {
                if let Some(server) = &tenant.server
                    && !matches!(
                        crate::database::driver_of(server),
                        Ok(laravel::db::Driver::Postgres)
                    )
                {
                    return Err(laravel::Error::msg(
                        "a tenant with an isolation column needs a PostgreSQL server",
                    ));
                }
                Ok(Isolation::Database)
            }
            _ => Err(laravel::Error::msg(format!(
                "the tenant `{}` needs an isolation of `schema` or `database`",
                tenant.key
            ))),
        }
    }

    /// With `TENANCY_SCHEMA_ROLES`, what each tenant's PostgreSQL role starts with.
    ///
    /// # Errors
    ///
    /// Returns an error when `TENANCY_DATABASE_PREFIX` is empty, which would leave nothing to
    /// tell the package's roles from every other.
    pub(crate) fn role_prefix(&self) -> Result<&str> {
        let prefix = self.config.database_prefix.as_str();
        if prefix.is_empty() {
            return Err(laravel::Error::msg(
                "`TENANCY_SCHEMA_ROLES` names each tenant's PostgreSQL role after its schema, so it needs a \
                 `TENANCY_DATABASE_PREFIX` to keep those roles apart from every other role",
            ));
        }

        Ok(prefix)
    }

    /// With `TENANCY_SCHEMA_ROLES`, checks that `name` can name a tenant's role: it's in the
    /// namespace of `TENANCY_DATABASE_PREFIX`, and isn't the role your application signs in as.
    ///
    /// A tenant's connection becomes its role, and dropping the tenant drops the role and all it
    /// owns, so the package may only name roles of its own. A tenant whose schema were called
    /// `postgres` would otherwise run as that role.
    fn check_role_name(&self, name: &str) -> Result<()> {
        let prefix = self.role_prefix()?;
        let central = self.central_url()?;
        let signed_in = if self.config.schema_users {
            self.application_role(central)?.as_deref() == Some(name)
        } else {
            user_of(central) == Some(name)
        };
        if !name.starts_with(prefix) || signed_in {
            return Err(laravel::Error::msg(format!(
                "`{name}` can't name a tenant's PostgreSQL role: with `TENANCY_SCHEMA_ROLES`, a tenant's \
                     schema starts with `TENANCY_DATABASE_PREFIX` (`{prefix}`), and isn't the role your \
                     application signs in as"
            )));
        }

        Ok(())
    }

    /// The schema the central application's tables are in, when `TENANCY_CENTRAL_SCHEMA` names
    /// one other than `public`.
    ///
    /// # Errors
    ///
    /// Returns an error when the name can't be a schema's, or the central database isn't
    /// PostgreSQL.
    pub(crate) fn central_schema(&self) -> Result<Option<&str>> {
        let Some(schema) = central_schema(&self.config) else {
            return Ok(None);
        };
        if !is_database(schema) || schema == "information_schema" || schema.starts_with("pg_") {
            return Err(laravel::Error::msg(format!(
                "`{schema}` in `TENANCY_CENTRAL_SCHEMA` can't be your central schema: a name is made of \
                     lowercase letters, digits, `-`, and `_`, and can't be one of PostgreSQL's own"
            )));
        }
        if !self.central_url()?.starts_with("postgres") {
            return Err(laravel::Error::msg(
                "`TENANCY_CENTRAL_SCHEMA` needs a PostgreSQL central database: other databases have no schemas",
            ));
        }

        Ok(Some(schema))
    }

    /// The schemas a tenant's connection sees after its own, with `schema` isolation.
    ///
    /// # Errors
    ///
    /// Returns an error when `TENANCY_SEARCH_PATH` names a schema that can't be named safely, or
    /// one that holds the central application's tables.
    pub(crate) fn search_path(&self) -> Result<Vec<&str>> {
        let mut path = Vec::new();
        for schema in &self.config.search_path {
            let schema = schema.trim();
            if schema.is_empty() {
                continue;
            }
            // Whichever schema holds the central tables can't be on a tenant's path: a tenant
            // that's missing a table would read the central table of the same name.
            let central = self.central_schema()?.unwrap_or("public");
            if schema == central {
                return Err(laravel::Error::msg(format!(
                    "`TENANCY_SEARCH_PATH` can't include `{central}`, which holds your central tables: a \
                         tenant that's missing a table would read your central table of the same name. Put \
                         your extensions in a schema of their own, or your central tables in one with \
                         `TENANCY_CENTRAL_SCHEMA`"
                )));
            }
            if !is_database(schema) {
                return Err(laravel::Error::msg(format!(
                    "`{schema}` in `TENANCY_SEARCH_PATH` can't be a schema: a name is made of lowercase \
                         letters, digits, `-`, and `_`"
                )));
            }
            path.push(schema);
        }

        Ok(path)
    }

    /// The search path of the tenant whose schema is `schema`, quoted: its own schema, then those
    /// of `TENANCY_SEARCH_PATH`.
    ///
    /// # Errors
    ///
    /// Returns an error when `TENANCY_SEARCH_PATH` names a schema that can't be on it.
    pub(crate) fn schema_path(&self, schema: &str) -> Result<String> {
        let mut path = vec![quote(schema, '"')];
        path.extend(self.search_path()?.iter().map(|extra| quote(extra, '"')));

        Ok(path.join(", "))
    }

    /// The URLs the central connection's writer and readers are given, such as `DB_WRITE_URL`'s.
    /// Each may name another database than the central connection's source, and that database
    /// holds the central application's data too.
    fn central_endpoints(&self) -> impl Iterator<Item = &str> {
        let config = &self.central.1;
        [&config.write, &config.read]
            .into_iter()
            .flatten()
            .flat_map(|endpoint| &endpoint.hosts)
            .filter_map(|host| match host {
                Host::Url(url) => Some(url.as_str()),
                Host::Address(_) => None,
            })
    }

    /// Whether `id`, a tenant's primary key as text, can't be told apart in the package's own
    /// central tables from the same key without its trailing spaces. On MySQL and MariaDB those
    /// tables compare with `utf8mb4_bin`, which ignores trailing spaces, while a tenants table with
    /// a `NO PAD` collation, as MySQL 8's default is, tells `abc` and `abc ` apart.
    pub(crate) fn pads_away(&self, id: &str) -> bool {
        id.ends_with(' ') && self.central_ignores_trailing_spaces()
    }

    /// Refuses `to` for a tenant whose primary key, as text, is longer than the 191 characters the
    /// package's central tables hold for it. PostgreSQL and MySQL cut trailing spaces past the
    /// limit instead of refusing them, and the record would then name another key.
    pub(crate) fn refuse_long_id(tenant: &Entry, to: &str) -> Result<()> {
        if tenant.id.chars().count() > MAX_TENANT_ID {
            return Err(laravel::Error::msg(format!(
                "the tenant `{}` can't {to}: its primary key is longer than the \
                 {MAX_TENANT_ID} characters the package's tables hold",
                tenant.key
            )));
        }

        Ok(())
    }

    /// Whether the central database is MySQL or MariaDB, whose `utf8mb4_bin` ignores trailing
    /// spaces.
    fn central_ignores_trailing_spaces(&self) -> bool {
        self.central_url().is_ok_and(|url| {
            matches!(
                crate::database::driver_of(url),
                Ok(laravel::db::Driver::MySql | laravel::db::Driver::MariaDb)
            )
        })
    }

    /// The condition that a package table's `tenant_id` is `id` byte for byte: on MySQL and
    /// MariaDB, where `utf8mb4_bin` ignores trailing spaces, compared as bytes too, so a statement
    /// for `abc` never reaches a row of `abc `, even one written while it runs.
    pub(crate) fn is_tenant_id(&self, id: &str) -> laravel::db::Condition {
        let id = id.to_owned();
        let equal = laravel::db::col("tenant_id").eq(id.as_str());
        if self.central_ignores_trailing_spaces() {
            equal & laravel::db::raw!("CAST(tenant_id AS BINARY) = CAST({id} AS BINARY)")
        } else {
            equal
        }
    }

    /// The central connection's URL, which each tenant's connection starts from.
    pub(crate) fn central_url(&self) -> Result<&str> {
        match &self.central.1.source {
            Source::Url(url) => Ok(url),
            _ => Err(laravel::Error::msg(format!(
                "the `{}` connection must be configured with a URL for tenants to connect",
                self.central.0
            ))),
        }
    }

    /// Whether the central connection may write through a SQLite connection opened read-only:
    /// `mode=ro` in its URL or in a write endpoint's, spelled however Laravel decodes it.
    pub(crate) fn central_is_read_only_sqlite(&self) -> bool {
        let read_only = |url: &str| {
            url.starts_with("sqlite:")
                && url.split_once('?').is_some_and(|(_, query)| {
                    query.split('&').any(|pair| {
                        pair.split_once('=').is_some_and(|(key, value)| {
                            percent_decoded(key) == "mode" && percent_decoded(value) == "ro"
                        })
                    })
                })
        };
        let writers = self
            .central
            .1
            .write
            .iter()
            .flat_map(|endpoint| &endpoint.hosts)
            .filter_map(|host| match host {
                Host::Url(url) => Some(url.as_str()),
                Host::Address(_) => None,
            });

        self.central_url().is_ok_and(read_only) || writers.into_iter().any(read_only)
    }

    /// Learns what only the central database can say, the first time a tenant is about to be
    /// named: the schemas the central application's own tables are in, and, in a test, the
    /// database the central connection is really on.
    ///
    /// A test that uses `refresh_database` runs on a numbered copy of the central database, and
    /// tenants that share the central database have to share that copy.
    pub(crate) async fn prepare(&self, tenant: &Entry) -> Result<()> {
        let isolation = self.isolation_of(tenant)?;
        if self.mixed() && self.isolation_checked.get().is_none() {
            self.check_isolation_column().await?;
        }
        // Mixed administration also locks database names on central. In a refreshed test
        // that must be the test's copy, even if the first tenant has a dedicated database.
        let need_test_database = self.testing && self.test_database.get().is_none();
        if isolation == Isolation::Database && !(self.mixed() && need_test_database) {
            return Ok(());
        }
        let central = db::connection(&self.central.0)?;
        if isolation == Isolation::Schema && self.central_schemas.get().is_none() {
            // The central connection's own search path: `public`, unless your central tables
            // live in a schema of their own.
            let rows = central
                .query("select unnest(current_schemas(false))::text")
                .select()
                .await?;
            let mut schemas = Vec::new();
            for row in rows.iter() {
                schemas.push(row.try_get::<String>(0)?);
            }
            let _ = self.central_schemas.set(schemas);
        }
        if need_test_database {
            let rows = central.query("select current_database()").select().await?;
            if let Some(row) = rows.first() {
                let _ = self.test_database.set(row.try_get(0)?);
            }
        }
        // Asked of the server, not read from the URL: a name in a URL can be spelled in other
        // cases or encoded, and a tenant that signed in to another database would be in the
        // wrong place.
        let logins = self.config.schema_roles && self.config.schema_users;
        if logins && isolation == Isolation::Schema && self.central_name.get().is_none() {
            let rows = central
                .query("select current_database()::text")
                .select()
                .await?;
            let row = rows.first().ok_or_else(|| {
                laravel::Error::msg("the central database didn't say what it's called")
            })?;
            let _ = self.central_name.set(row.try_get(0)?);
        }

        Ok(())
    }

    /// The central connection's settings, for the tenants that share its database. In a test, they
    /// point at the copy of the database the test runs on.
    pub(crate) fn shared_database(&self) -> Result<ConnectionConfig> {
        let mut config = self.central.1.clone();
        // What puts the central connection in its own schema isn't for a tenant's connection,
        // which is put in the tenant's. With `rows` isolation, tenants share the central tables,
        // so their connections stay in the central schema.
        if self.config.isolation != Isolation::Rows {
            let central = central_schema_statements(&self.config);
            config
                .init_sql
                .retain(|sql| !central.iter().any(|statement| statement == sql.as_str()));
        }
        if let Some(database) = self.test_database.get() {
            config.source = Source::Url(tenant_url(self.central_url()?, database)?);
        }

        Ok(config)
    }

    /// The central connection's password provider, for a connection of the package's own to the
    /// server at `url`, when that's the central server. A tenant's server of its own is signed in
    /// to with the credentials in its URL, and never given the central login's password.
    pub(crate) fn password_provider_for(
        &self,
        url: &str,
    ) -> Result<Option<laravel::config::database::PasswordProvider>> {
        if url == self.central_url()? {
            return Ok(self.central.1.password_provider.clone());
        }

        Ok(None)
    }

    /// The URL of the server the tenant's database is on: the tenant's own, or the central one.
    pub(crate) fn server_url<'a>(&'a self, tenant: &'a Entry) -> Result<&'a str> {
        match &tenant.server {
            Some(server) if self.isolation_of(tenant)? == Isolation::Database => Ok(server),
            _ => self.central_url(),
        }
    }

    /// Where the tenant's data is, as a digest of the isolation mode, its database's name, and the
    /// server it's on, the central one when it has none of its own. The digest leaves the server's
    /// password out, so a rotated password doesn't stop a provisioning, and the table never holds it.
    pub(crate) fn location(&self, tenant: &Entry) -> Result<String> {
        let database = self.database(tenant)?;

        self.location_on(
            self.isolation_of(tenant)?,
            &database,
            self.server_url(tenant)?,
        )
    }

    /// [`location`](Self::location) for the database or schema `database` on the server at
    /// `server`.
    pub(crate) fn location_on(
        &self,
        isolation: Isolation,
        database: &str,
        server: &str,
    ) -> Result<String> {
        use sha2::Digest as _;

        let mut digest = Sha256::new();
        digest.update(format!("{isolation:?}").as_bytes());
        digest.update([0]);
        digest.update(database.as_bytes());
        digest.update([0]);
        digest.update(without_password(server).as_bytes());

        Ok(digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect())
    }

    /// With `TENANCY_DATABASE_USERS`, the MySQL user or PostgreSQL role that the tenant's database
    /// `database`, on the server at `url`, is reached as, and its password. `None` without the
    /// setting. `id` is the tenant's primary key.
    ///
    /// The user is named after the database. Its password is a signature under `APP_KEY`, so it's
    /// the same every time it's worked out, and nothing has to store it. A PostgreSQL role's is a
    /// signature of the tenant's primary key too, so a later tenant given the key gets another.
    ///
    /// # Errors
    ///
    /// Returns an error for a server that isn't MySQL, MariaDB, or PostgreSQL, a name longer than
    /// a user name may be, or an application without `APP_KEY`.
    pub(crate) fn database_user(
        &self,
        url: &str,
        database: &str,
        id: &str,
    ) -> Result<Option<(String, String)>> {
        if !self.config.database_users {
            return Ok(None);
        }
        let postgres = is_postgres(url);
        if !(postgres || url.starts_with("mysql:") || url.starts_with("mariadb:")) {
            return Err(laravel::Error::msg(format!(
                "`TENANCY_DATABASE_USERS` gives each tenant a MySQL, MariaDB, or PostgreSQL user of \
                     its own, and the database `{database}` is on another kind of server"
            )));
        }
        // The package resets the password of the user it names, and drops it with the database, so
        // it may only name users of its own: never one an application signs in as, and only in
        // the namespace of `TENANCY_DATABASE_PREFIX`. A tenant whose database were called `root`
        // would otherwise take that account over.
        let prefix = &self.config.database_prefix;
        if prefix.is_empty() {
            return Err(laravel::Error::msg(
                "`TENANCY_DATABASE_USERS` names each tenant's MySQL user or PostgreSQL role after its database, so it \
                 needs a `TENANCY_DATABASE_PREFIX` to keep those apart from every other account",
            ));
        }
        let signed_in = [
            self.application_role(url)?,
            self.application_role(self.central_url()?)?,
        ];
        if !database.is_empty()
            && (!database.starts_with(prefix.as_str())
                || database == "root"
                || signed_in
                    .iter()
                    .any(|user| user.as_deref() == Some(database)))
        {
            return Err(laravel::Error::msg(format!(
                "`{database}` can't name a tenant's MySQL user or PostgreSQL role: with `TENANCY_DATABASE_USERS`, a tenant's \
                     database starts with `TENANCY_DATABASE_PREFIX` (`{prefix}`), and isn't an account \
                     your application signs in as"
            )));
        }
        if postgres {
            // PostgreSQL's limit on the length of a name, which a tenant's database already keeps to.
            if database.len() > 63 {
                return Err(laravel::Error::msg(format!(
                    "`{database}` is too long to name a PostgreSQL role, which has 63 characters at most"
                )));
            }
            let password = derived_password(
                "TENANCY_DATABASE_USERS",
                b"tenancy database role:",
                &[database, id],
            )?;

            return Ok(Some((database.to_owned(), password)));
        }
        // MySQL's limit on the length of a user name.
        if database.len() > 32 {
            return Err(laravel::Error::msg(format!(
                "`{database}` is too long to name a MySQL user, which has 32 characters at most: \
                     shorten `TENANCY_DATABASE_PREFIX`, or the tenant's key"
            )));
        }
        let password = derived_password(
            "TENANCY_DATABASE_USERS",
            b"tenancy database user:",
            &[database],
        )?;

        Ok(Some((database.to_owned(), password)))
    }

    /// With `TENANCY_SCHEMA_USERS`, the password of the PostgreSQL role `role` of the tenant
    /// whose primary key is `id`: a signature of both under `APP_KEY`, so it's the same every time
    /// it's worked out, nothing has to store it, and a later tenant given the key gets another.
    ///
    /// # Errors
    ///
    /// Returns an error when the application has no `APP_KEY`.
    pub(crate) fn schema_password(&self, role: &str, id: &str) -> Result<String> {
        derived_password(
            "TENANCY_SCHEMA_USERS",
            b"tenancy schema login:",
            &[role, id],
        )
    }

    pub(crate) fn validate_postgres_logins(&self) -> Result<()> {
        self.postgres.validate()?;
        let central = self.central_url()?;
        if self.postgres.username_suffix.is_none()
            || !(self.config.schema_users || self.config.database_users)
        {
            return Ok(());
        }
        self.application_role(central)?;
        // A routed username isn't the default database name PostgreSQL would
        // infer from the underlying role. Reserve the actual central database.
        for url in std::iter::once(central)
            .chain(self.central_endpoints())
            .filter(|url| is_postgres(url))
        {
            if !url::Url::parse(url).is_ok_and(|url| !url.path().trim_matches('/').is_empty()) {
                return Err(laravel::Error::msg(
                    "with TENANCY_POSTGRES_USERNAME_SUFFIX, name the central database in each PostgreSQL connection URL",
                ));
            }
        }
        Ok(())
    }

    /// A separate server must explicitly use the same route. Otherwise a tenant
    /// could connect to a different branch from the one we provisioned.
    fn application_role<'a>(&self, url: &'a str) -> Result<Option<Cow<'a, str>>> {
        let user = user_of(url);
        let Some(suffix) = self
            .postgres
            .username_suffix
            .as_deref()
            .filter(|_| is_postgres(url))
        else {
            return Ok(user.map(Cow::Borrowed));
        };
        let username = percent_decoded(user.unwrap_or_default());
        let role = postgres_role(&username, suffix, url == self.central_url()?)?;
        Ok(Some(Cow::Owned(role.to_owned())))
    }

    /// The settings of the tenant's connection: the central connection's, pointed at the tenant's
    /// database or schema, with a pool of the tenant's own.
    pub(crate) fn connection_config(&self, tenant: &Entry) -> Result<ConnectionConfig> {
        let database = self.database(tenant)?;
        let isolation = self.isolation_of(tenant)?;
        let mut config = self.shared_database()?;
        config.max_connections = self.config.max_connections;
        // A tenant has one database, so the central connection's read replicas don't apply to it.
        config.read = None;
        config.write = None;

        match isolation {
            Isolation::Rows => {
                // Every connection in the tenant's pool names the tenant to PostgreSQL, whose
                // row-level security policies then show it the tenant's rows and no others.
                let tenant = format!("SET {SETTING} = {}", quote(&database, '\''));

                Ok(config.initialize(AssertSqlSafe(tenant)))
            }
            Isolation::Schema => {
                let schema = quote(&database, '"');
                let logins = self.config.schema_roles && self.config.schema_users;
                if logins {
                    // The connection signs in as the tenant's role, which can use the tenant's
                    // schema and no other, and has no other role to go back to. The database is
                    // named outright: a URL that names none connects to the one named after its
                    // user, which is now the tenant's role. Options that would name another
                    // database or user are refused.
                    let central = self.central_name.get().ok_or_else(|| {
                        laravel::Error::msg(
                            "the central database's name wasn't learned before a tenant connected",
                        )
                    })?;
                    let url = tenant_url(self.central_url()?, central)?;
                    let password = self.schema_password(&database, &tenant.id)?;
                    config.source = Source::Url(with_credentials(
                        &url,
                        &database,
                        &password,
                        &self.postgres,
                    )?);
                    // The tenant's role signs in with its own password, never the central one.
                    config.password_provider = None;
                    // Every connection makes sure it's the tenant's role, in the central database,
                    // before it's used, so a connection that signed in as anyone else, or to
                    // another database, never runs the tenant's work.
                    let role = quote(&database, '\'');
                    let home = quote(central, '\'');
                    config = config.initialize(AssertSqlSafe(format!(
                        "DO $tenancy$BEGIN IF session_user <> {role} OR current_user <> {role} \
                         OR current_database() <> {home} THEN \
                         RAISE EXCEPTION 'this connection signed in as % to %, not as the tenant''s role \
                         to its database', session_user, current_database(); END IF; END$tenancy$"
                    )));
                }
                // Every connection in the tenant's pool sees the tenant's schema, then the schemas
                // of `TENANCY_SEARCH_PATH`, and no other. A table name with no schema in front of
                // it can only be the tenant's, or one you put in those schemas on purpose.
                let config = config.initialize(AssertSqlSafe(format!(
                    "SET search_path TO {}",
                    self.schema_path(&database)?
                )));
                if !self.config.schema_roles || logins {
                    return Ok(config);
                }

                // The tenant's own role can use the tenant's schema and no other tenant's, so a
                // statement that names another schema outright is refused by PostgreSQL.
                Ok(config.initialize(AssertSqlSafe(format!("SET ROLE {schema}"))))
            }
            Isolation::Database => {
                let url = tenant_url(self.server_url(tenant)?, &database)?;
                if url == self.central_url()? {
                    return Err(laravel::Error::msg(format!(
                        "`{database}` is the central database, so it can't be a tenant's too"
                    )));
                }
                let url =
                    match self.database_user(self.server_url(tenant)?, &database, &tenant.id)? {
                        Some((user, password)) => {
                            // The tenant's user signs in with its own password, never the
                            // central one.
                            config.password_provider = None;
                            with_credentials(&url, &user, &password, &self.postgres)?
                        }
                        // A server of the tenant's own is signed in to with the credentials in
                        // its URL. The central connection's password provider would be asked for
                        // a password there, and could hand the central one to another server, so
                        // it's kept only for a server that's the central one, as the package's
                        // own connections to it are.
                        None => {
                            if let Some(server) = &tenant.server {
                                config.password_provider = self.password_provider_for(server)?;
                            }
                            url
                        }
                    };
                config.source = Source::Url(url);

                Ok(config)
            }
        }
    }

    /// Only an export holding the specific tenant’s active administrative hold may enter.
    pub(crate) async fn bound_for_export(
        &self,
        tenant: &Entry,
        hold: &crate::lifecycle::Hold,
    ) -> Result<Bound> {
        Box::pin(self.bind_entry(tenant, false, Some(Instant::now()), Some(hold))).await
    }

    /// The tenant's binding, with its connection registered.
    ///
    /// The work of making one is kept on the heap. It would otherwise be part of every future
    /// that runs as a tenant, and futures that nest a few tenants deep outgrow a thread's stack.
    ///
    /// # Errors
    ///
    /// Returns an error when the tenant's key or database name isn't one a tenant may have.
    pub(crate) async fn bound(&self, tenant: &Entry) -> Result<Bound> {
        Box::pin(self.bind_entry(tenant, false, None, None)).await
    }

    /// The tenant's binding, with its pool checked after this call started, even when it's warm:
    /// a warm pool says where the tenant was a moment ago, not that the database there is still
    /// its own. A check that only this work wanted casts no doubt on anyone else's, so many of
    /// these at once don't keep failing each other.
    pub(crate) async fn bound_checked(&self, tenant: &Entry) -> Result<Bound> {
        Box::pin(self.bind_entry(tenant, false, Some(Instant::now()), None)).await
    }

    /// The tenant's binding for the drop that's deleting its rows, which binds while the tenant
    /// is marked as being dropped, when no other work may.
    pub(crate) async fn bound_to_drop(&self, tenant: &Entry) -> Result<Bound> {
        Box::pin(self.bind_entry(tenant, true, None, None)).await
    }

    /// The tenant's binding, with its connection registered. The connection opens on its first
    /// query, and closes again once it's idle.
    ///
    /// # Errors
    ///
    /// Returns an error when the tenant's key or database name isn't one a tenant may have.
    ///
    /// With `checked_after`, a pool counts as checked only by a check that started at or after it.
    async fn bind_entry(
        &self,
        tenant: &Entry,
        dropping: bool,
        checked_after: Option<Instant>,
        export: Option<&crate::lifecycle::Hold>,
    ) -> Result<Bound> {
        crate::tenant::refuse_mid_rename(tenant)?;
        let key = &tenant.key;
        self.prepare(tenant).await?;
        let database = self.database(tenant)?;
        // The tables lifecycle events are kept in, checked before any work runs as a tenant, so
        // a missing migration is found on the first request rather than lost with an event.
        crate::lifecycle::require(self).await?;
        // With provisioning, no work runs as a tenant until it's ready, however it's reached.
        // The drop that deletes a tenant's rows is the one exception: it ends the tenant.
        // Read in the caller's central transaction when there is one, as the event's own checks
        // are: it sees what that transaction changed, and needs no second central connection.
        if !dropping {
            Box::pin(crate::scope::central_read(crate::provisioning::admit(
                self, tenant,
            )))
            .await??;
        }
        if self.isolation_of(tenant)? == Isolation::Rows && self.role_checked.get().is_none() {
            // Row-level security doesn't apply to every role. With one it doesn't apply to, every
            // tenant would see every row, so no tenant runs until the role has been checked.
            // Checked on the credentials tenants' connections use: the central connection's own,
            // and never a read replica's, which may sign in as someone else.
            let mut config = self.shared_database()?;
            config.max_connections = 1;
            config.read = None;
            config.write = None;
            let connection = db::manager().connect(config)?;
            let checked = crate::rows::check_role(&connection).await;
            connection.close().await;
            checked?;
            let _ = self.role_checked.set(());
        }
        let configured = format!("tenant_{key}");
        if laravel::config()
            .database
            .connections
            .contains_key(&configured)
        {
            return Err(laravel::Error::msg(format!(
                "the tenant `{key}` would use the connection `{configured}`, which your application \
                     already configures: rename that connection"
            )));
        }
        if self.budget_checked.set(()).is_ok() {
            self.warn_when_over_budget().await;
        }
        let place = Destination {
            isolation: self.isolation_of(tenant)?,
            name: database,
            server: tenant.server.clone(),
        };
        // With `TENANCY_OPEN_TENANT_WAIT`, a new pool only opens in room held for it. Work that
        // runs as a tenant already doesn't wait, since the room may be its own.
        let wait = Duration::from(self.config.open_tenant_wait);
        let waits =
            self.config.max_open_tenants > 0 && !wait.is_zero() && !crate::scope::holds_tenant();
        let deadline = tokio::time::Instant::now() + wait;
        // A tenant with a teardown is closed for good, whatever its provisioning says. Checked
        // last before the binding, so a warm pool is leased with nothing awaited in between.
        if let Some(hold) = export {
            hold.verify(self, tenant).await?;
        } else if !dropping {
            Box::pin(crate::lifecycle::admit(self, tenant)).await?;
        }
        let mut attempt = Attempt::default();
        loop {
            if let Some(bound) = self
                .bind_at(tenant, &place, waits, dropping, checked_after, &mut attempt)
                .await?
            {
                // A binding that waited on the way, for room, its turn or a check of the
                // database, is checked again once it holds its lease: a teardown claimed
                // meanwhile, in any process, drained the tenant's pools without this work, so
                // it's refused, and the lease goes back with the binding.
                if attempt.slow && !dropping && export.is_none() {
                    Box::pin(crate::lifecycle::admit(self, tenant)).await?;
                }
                return Ok(bound);
            }
            self.wait_for_room(tenant, &place, deadline).await?;
            attempt.slow = true;
        }
    }

    /// The tenant's binding at `place`, with its connection registered, or `None` when a new pool
    /// has to open and there's no room for it, and `waits` says to wait for some. `room` is the
    /// room held for a new pool, which is used up when one opens.
    ///
    /// Nothing is held when it returns `None`, neither the pools' lock nor the key's turn to be
    /// checked, so the wait for room can't hold up the work that would make some.
    async fn bind_at(
        &self,
        tenant: &Entry,
        place: &Destination,
        waits: bool,
        dropping: bool,
        checked_after: Option<Instant>,
        attempt: &mut Attempt,
    ) -> Result<Option<Bound>> {
        let key = &tenant.key;
        let place = place.clone();
        let interval = Duration::from(self.config.check_interval);
        let mut attempts = 0;
        // Held from the start of this work's check until its pool is registered.
        let mut turn = None;
        // When the check that approves the pool started: what it saw is from then on.
        let mut started;
        let mut connected = loop {
            // The pool registered for this place, read together with the pool itself under one
            // lock. `since` marks the moment, so a distrust that lands while the check runs is
            // seen afterwards.
            let (pool, since) = {
                let mut connected = self
                    .connected
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if !dropping {
                    self.refuse_while_dropping(key)?;
                }
                let since = self.uses.fetch_add(1, Ordering::Relaxed) + 1;
                let open = connected
                    .get_mut(key.as_str())
                    .filter(|open| open.place == place && open.id == tenant.id);
                // Checked before a pool's first use, and again once `TENANCY_CHECK_INTERVAL` has
                // passed, so a busy tenant pays for it once in a while and not on every request.
                // A tenant whose database or server changes gets a new pool, checked before it's
                // used. A tenant that isn't the one the pool was last checked for, as with two
                // rows that have one key, is checked whatever the time, and so is a pool whose
                // last check failed.
                match open {
                    Some(open)
                        if open.checked.as_ref().is_some_and(|(id, at)| {
                            *id == tenant.id
                                && at.elapsed() < interval
                                && checked_after.is_none_or(|after| *at >= after)
                        }) =>
                    {
                        // Not due: leased under the same lock it was looked at under, so it can't
                        // be closed, replaced or distrusted in between.
                        open.used = since;
                        return Ok(Some(Bound {
                            key: key.to_owned(),
                            id: tenant.id.clone(),
                            ulid: tenant.ulid,
                            _lease: Lease::of(&open.leased),
                            connection: open.connection.clone(),
                        }));
                    }
                    Some(open) => (db::connection(&open.connection).ok(), since),
                    None => {
                        // A new pool will open, so room is held for it before the check, which
                        // opens a connection of its own to look at the database. Only with the
                        // key's turn, so work for one tenant holds room for one pool at most.
                        if waits
                            && attempt.room.is_none()
                            && turn.is_some()
                            && grows(&connected, key, tenant, &place)
                        {
                            match self.reserve(&mut connected) {
                                Some(held) => attempt.room = Some(held),
                                None => return Ok(None),
                            }
                        }

                        (None, since)
                    }
                }
            };
            // One check of a key at a time. Work that waited for another's check looks again, and
            // finds the pool that check approved.
            // Past a pool that's leased as it is: what follows waits.
            attempt.slow = true;
            if turn.is_none() {
                turn = Some(self.turn(key).lock_owned().await);
                continue;
            }
            attempts += 1;
            started = Instant::now();
            if let Err(error) = self.verify(tenant, &place.name, pool).await {
                self.distrust(key);
                return Err(error);
            }
            let connected = self
                .connected
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            // A pool distrusted while the check ran, because another check of the key failed,
            // isn't trusted on the strength of this one: it's checked again.
            let distrusted = {
                let distrusted = self
                    .distrusted
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                distrusted
                    .keys
                    .get(key.as_str())
                    .copied()
                    .unwrap_or_default()
                    .max(distrusted.floor)
                    > since
            };
            if !distrusted {
                if !dropping {
                    self.refuse_while_dropping(key)?;
                }
                break connected;
            }
            drop(connected);
            if attempts >= 3 {
                return Err(laravel::Error::msg(format!(
                    "the database of the tenant `{key}` kept failing checks while it was being \
                         checked, so the tenant can't run"
                )));
            }
        };
        // The place has just been checked, so whichever pool is registered for it now may be
        // used. A tenant whose database has moved since it was last seen connects to the new one,
        // and a tenant that isn't the one the pool was opened for, as after its key is reused,
        // gets a pool of its own. The old pool's name is never used again, so work still bound
        // to it fails rather than reaching this tenant's database.
        if connected
            .get(key.as_str())
            .is_none_or(|open| open.place != place || open.id != tenant.id)
        {
            let config = self.pool_config(tenant, &place.name)?;
            // The same tenant under the key it had before, as after a pending tenant is claimed
            // and renamed, keeps the pool that already reaches its database. In a test that uses
            // `refresh_database`, each pool is one transaction that never commits, so a new pool
            // wouldn't see what the old one wrote. Only a pool opened for this tenant, at this
            // place, moves, so no other tenant's pool can be taken over.
            let renamed = connected
                .iter()
                .find(|(_, open)| open.id == tenant.id && open.place == place)
                .map(|(other, _)| other.clone());
            match connected.remove(key.as_str()) {
                Some(old) => self.forget(&old),
                None if renamed.is_none() => match attempt.room.take() {
                    // The room held for this pool becomes the pool.
                    Some(held) => held.use_up(),
                    // Without held room, as when the pool this work found has been closed
                    // since, room is made now, or waited for.
                    None => {
                        if !self.make_room(&mut connected) && waits {
                            return Ok(None);
                        }
                    }
                },
                None => {}
            }
            let open = match renamed.and_then(|other| connected.remove(&other)) {
                Some(open) => open,
                None => {
                    let generation = self.generations.fetch_add(1, Ordering::Relaxed) + 1;
                    let connection = format!("tenant_{key}#{generation}");
                    db::manager().add_connection(&connection, config);
                    Open {
                        connection,
                        id: tenant.id.clone(),
                        place,
                        leased: Arc::default(),
                        used: 0,
                        checked: None,
                    }
                }
            };
            connected.insert(key.clone(), open);
            // Work waiting for room to open this same pool can use it now.
            crate::scope::freed().notify_waiters();
        }
        let open = connected
            .get_mut(key.as_str())
            .expect("the connection was just registered");
        open.checked = Some((tenant.id.clone(), started));
        open.used = self.uses.fetch_add(1, Ordering::Relaxed) + 1;
        // Leased while the lock is held, so the connection can't be closed in between.
        let lease = Lease::of(&open.leased);

        Ok(Some(Bound {
            key: key.to_owned(),
            id: tenant.id.clone(),
            ulid: tenant.ulid,
            connection: open.connection.clone(),
            _lease: lease,
        }))
    }

    /// Holds room for one more pool under `TENANCY_MAX_OPEN_TENANTS`, closing idle pools to make
    /// it, or returns `None` when every open pool is in use.
    fn reserve(&self, connected: &mut HashMap<String, Open>) -> Option<Room> {
        if !self.make_room(connected) {
            return None;
        }
        self.reserved.fetch_add(1, Ordering::SeqCst);

        Some(Room {
            reserved: Arc::clone(&self.reserved),
            used: false,
        })
    }

    /// Waits until the tenant's pool may be opened or used: other work has opened it, or there's
    /// room for it. The room isn't held here: it's held under the key's turn, so that work for
    /// one tenant never holds room for more than one pool.
    ///
    /// # Errors
    ///
    /// Returns a `503` when there's neither by `deadline`.
    async fn wait_for_room(
        &self,
        tenant: &Entry,
        place: &Destination,
        deadline: tokio::time::Instant,
    ) -> Result<()> {
        let key = tenant.key.as_str();
        loop {
            // Listened for before looking, so room made in between isn't missed.
            let mut freed = std::pin::pin!(crate::scope::freed().notified());
            freed.as_mut().enable();
            {
                let connected = self
                    .connected
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if !grows(&connected, key, tenant, place) || self.has_room(&connected) {
                    return Ok(());
                }
            }
            if tokio::time::timeout_at(deadline, freed).await.is_err() {
                let wait = Duration::from(self.config.open_tenant_wait);
                // The details are for the log only. Clients see a plain 503: the key may be
                // another tenant's, when central work ran as it and passed the error on. A client
                // that has just waited the whole wait is asked back soon, not after another one.
                return Err(laravel::abort(503)
                    .with_header("retry-after", wait.as_secs().clamp(1, 5).to_string())
                    .context(format!(
                        "all {} tenant connection pools that `TENANCY_MAX_OPEN_TENANTS` allows were in use for \
                         the whole of `TENANCY_OPEN_TENANT_WAIT` ({}s), so the tenant `{key}` couldn't get one: \
                         try again shortly, or raise the limit",
                        self.config.max_open_tenants,
                        wait.as_secs_f32()
                    )));
            }
        }
    }

    /// The lock that lets one check of `key` run at a time.
    fn turn(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut checking = self.checking.lock().unwrap_or_else(PoisonError::into_inner);
        if checking.len() >= 1024 && !checking.contains_key(key) {
            // Kept small: a lock nobody holds or waits on is only held by this map.
            checking.retain(|_, turn| Arc::strong_count(turn) > 1);
        }

        Arc::clone(checking.entry(key.to_owned()).or_default())
    }

    /// Has the tenant's pool checked again before it's next used, as when a check has just
    /// failed for a tenant with its key.
    pub(crate) fn distrust(&self, key: &str) {
        let mut connected = self
            .connected
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(open) = connected.get_mut(key) {
            open.checked = None;
        }
        // Recorded by key, whether or not the key has a pool, so a check of it that's already
        // under way, on a pool or before one exists, doesn't count. Under the pools' lock, so that
        // check took its mark either before this or after it.
        let at = self.uses.fetch_add(1, Ordering::Relaxed) + 1;
        let mut distrusted = self
            .distrusted
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if distrusted.keys.len() >= 1024 && !distrusted.keys.contains_key(key) {
            // Kept small: every check under way is done again, which is safe, if slower.
            distrusted.keys.clear();
            distrusted.floor = at;
        }
        distrusted.keys.insert(key.to_owned(), at);
    }

    /// Refuses a tenant whose database is another tenant's too: one that has the same key, or,
    /// when tenants keep their database names in a column, one whose database has the same name.
    ///
    /// The tenants are read from the central database's writer, in two or three queries. The
    /// same name is refused even for a tenant on another server, since one server can be written
    /// many ways. Run before a tenant's pool is first used, every `TENANCY_CHECK_INTERVAL` after
    /// that, and before its database is created or dropped.
    ///
    /// # Errors
    ///
    /// Returns an error when another tenant has the key or the database, or the tenants can't be
    /// read.
    pub(crate) async fn refuse_shared(&self, tenant: &Entry, database: &str) -> Result<()> {
        // Read in the caller's central transaction when there is one, whatever tenant or
        // connection the caller is on: it sees the tenants that transaction made or changed, and
        // needs no second central connection, which a pool of one would never have to spare.
        //
        // Nothing is locked. Inside a transaction at repeatable read, MySQL's default, the reads
        // answer from the transaction's snapshot, which can leave out a tenant committed since.
        // The database's own record of whose it is still refuses every tenant but its owner, and
        // locks would make sign-ups that check tenants and then claim one wait for each other.
        Box::pin(crate::scope::central_read(
            self.refuse_shared_here(tenant, database, false),
        ))
        .await?
    }

    /// A pending tenant's row is intentionally deleted before its storage is removed.
    pub(crate) async fn refuse_shared_on_drop(&self, tenant: &Entry, database: &str) -> Result<()> {
        Box::pin(crate::scope::central_read(
            self.refuse_shared_here(tenant, database, true),
        ))
        .await?
    }

    /// [`refuse_shared`](Self::refuse_shared), in the context it's called in.
    async fn refuse_shared_here(
        &self,
        tenant: &Entry,
        database: &str,
        dropping: bool,
    ) -> Result<()> {
        let (keyed, named) = (&self.catalog.keyed, self.catalog.named.as_ref());
        // Everything a tenant has is named after its key: its connection, and its database
        // unless a column names it. Two tenants with one key would be one tenant.
        let twins = keyed(tenant.key.clone()).await?;
        if twins.iter().any(|other| other.id != tenant.id) {
            // Whichever of them has a pool open doesn't use it again unchecked.
            self.distrust(&tenant.key);
            return Err(laravel::Error::msg(format!(
                "more than one tenant has the key `{}`, so none of them can run: a tenant's key \
                     has to be its own. Give the key's column a unique index",
                tenant.key
            )));
        }
        if self.mixed()
            && (twins.iter().any(|current| !tenant.same_target(current))
                || (twins.is_empty()
                    && (!dropping
                        || (self.catalog.fresh_by_id)(tenant.id.clone())
                            .await?
                            .is_some())))
        {
            self.distrust(&tenant.key);
            // A change committed elsewhere doesn't reach this process's lookup cache.
            // Refuse the stale request and read the row again on the next one.
            self.forget_lookups_of(&tenant.id);
            return Err(laravel::Error::msg(
                "the tenant changed since it was loaded",
            ));
        }
        let Some(named) = named else {
            return Ok(());
        };
        if self.isolation_of(tenant)? == Isolation::Rows {
            // Tenants share the central database by design, and have no database to name.
            return Ok(());
        }
        let (stored, prefix) = self.stored_database(tenant, database);
        let mut others = named(stored.clone().into_owned()).await?;
        // A tenant whose column is empty uses the name its key gives it.
        if let Some(key) = stored.strip_prefix(prefix)
            && is_key(key)
        {
            // The tenant's own key was read above already.
            let keyed = if key == tenant.key {
                twins
            } else {
                keyed(key.to_owned()).await?
            };
            others.extend(keyed.into_iter().filter(|other| other.database.is_none()));
        }
        if let Some(other) = others.iter().find(|other| other.id != tenant.id) {
            return Err(laravel::Error::msg(format!(
                "`{database}` is already the database of the tenant `{}`, so the tenant `{}` \
                     can't use it too",
                other.key, tenant.key
            )));
        }

        Ok(())
    }

    /// Checks that a tenant's database is its own: that no other tenant uses it, and that it
    /// isn't your central database or a copy of it, reached by a second name for its server, a
    /// symlinked SQLite file, or a restored backup.
    ///
    /// The database is looked at through `pool`, the tenant's open pool, or else through a
    /// connection made for the check and closed after it.
    ///
    /// # Errors
    ///
    /// Returns an error when another tenant uses the database, when it has a table with your
    /// tenants table's name, or when either can't be found out: a tenant whose database can't
    /// be checked doesn't run.
    async fn verify(
        &self,
        tenant: &Entry,
        database: &str,
        pool: Option<db::Connection>,
    ) -> Result<()> {
        let isolation = self.isolation_of(tenant)?;
        // A pool the caller has a transaction open on may have no connection to spare: with
        // `TENANCY_MAX_CONNECTIONS=1` the transaction holds the only one, and a check waiting for
        // it would wait for the caller. The check makes a connection of its own instead.
        let pool = pool.filter(|pool| !pool.in_transaction());
        // First, since it only reads the central database.
        self.refuse_shared(tenant, database).await?;
        if isolation == Isolation::Schema && self.config.schema_roles {
            // The tenant's connection becomes its role, so the role is looked at before any
            // connection becomes it, the check's own included, and again with every check. A role
            // that's anyone else's is refused here too, not only when the tenant's schema is
            // created or dropped, so a tenant row that names one can't run as it.
            let central = self.schemas()?;
            let checked = crate::database::tenant_role(&central, database, &tenant.id).await;
            central.close().await;
            checked?;
        }
        if isolation == Isolation::Rows {
            // Tenants share the central database by design, and row-level security keeps them
            // apart there.
            return Ok(());
        }
        self.refuse_central(tenant, database, pool.as_ref()).await?;
        // Last, once the database is known not to be the central one: it has to say it's this
        // tenant's, and not a database a deleted tenant with the key left behind.
        self.confirm(tenant, database, pool.as_ref()).await
    }

    /// Refuses a tenant whose database has a table, or a view, with your tenants table's name:
    /// your central database, or a copy of it.
    ///
    /// The database is looked at through `pool`, the tenant's open pool, or else through a
    /// connection made for the check and closed after it.
    ///
    /// # Errors
    ///
    /// Returns an error when the database has the table, or it can't be found out whether it
    /// does.
    pub(crate) async fn refuse_central(
        &self,
        tenant: &Entry,
        database: &str,
        pool: Option<&db::Connection>,
    ) -> Result<()> {
        let isolation = self.isolation_of(tenant)?;
        let found = if let Some(pool) = pool {
            // In a context of its own, so the check never joins a transaction the caller has
            // open on the tenant's connection.
            let check = crate::scope::inspecting(
                pool.name(),
                self.has_tenants_table(pool, isolation, database),
            );
            match Context::current() {
                Some(context) => Box::pin(framework::fresh(&context).scope(check)).await,
                None => check.await,
            }
        } else {
            let mut config = self.connection_config(tenant)?;
            config.max_connections = 1;
            let connection = db::manager().connect(config)?;
            let found = self
                .has_tenants_table(&connection, isolation, database)
                .await;
            connection.close().await;
            found
        };
        let found = found.map_err(|error| {
            error.context(format!(
                "the database of the tenant `{}` couldn't be checked, so the tenant can't run",
                tenant.key
            ))
        })?;
        if found {
            return Err(self.central_copy(tenant));
        }

        Ok(())
    }

    /// The error for a tenant whose database has a table with your tenants table's name.
    pub(crate) fn central_copy(&self, tenant: &Entry) -> laravel::Error {
        let table = self.catalog.table;
        laravel::Error::msg(format!(
            "the database of the tenant `{}` has a `{table}` table, which is where your central \
                 database keeps its tenants: it's the central database, or a copy of it, so no \
                 tenant may use it. If a tenant migration made that table, give it, or your \
                 central `{table}` table, another name",
            tenant.key
        ))
    }

    /// Whether the database `connection` is on has a table, or a view, with your tenants
    /// table's name. The catalog is asked, so it's found whatever it holds. On PostgreSQL and
    /// SQLite it's found whether or not the connection may read it. MySQL and MariaDB only list
    /// the tables a connection has some privilege on, which, for the users the package makes and
    /// for one that may use the whole database, is every table in it.
    ///
    /// In a schema, only the tenant's own schema counts, since the central tables share its
    /// database. Otherwise every schema counts, so a central schema other than `public` is seen
    /// too.
    async fn has_tenants_table(
        &self,
        connection: &db::Connection,
        isolation: Isolation,
        database: &str,
    ) -> Result<bool> {
        let table = quote(self.catalog.table, '\'');
        let sql = match connection.driver() {
            db::Driver::Postgres => {
                let schemas = if isolation == Isolation::Schema {
                    format!("= {}", quote(database, '\''))
                } else {
                    "NOT IN ('pg_catalog', 'information_schema')".to_owned()
                };
                format!(
                    "SELECT count(*) FROM pg_catalog.pg_class AS c \
                     JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace \
                     WHERE c.relname = {table} AND c.relkind IN ('r', 'p', 'v', 'm', 'f') \
                     AND n.nspname {schemas}"
                )
            }
            db::Driver::MySql | db::Driver::MariaDb => format!(
                "SELECT count(*) FROM information_schema.tables \
                 WHERE table_schema = DATABASE() AND table_name = {table}"
            ),
            db::Driver::Sqlite => format!("SELECT count(*) FROM pragma_table_info({table})"),
        };
        let rows = connection.query(AssertSqlSafe(sql)).select().await?;
        let row = rows.first().ok_or_else(|| {
            laravel::Error::msg("the database's catalog gave no answer about its tables")
        })?;

        Ok(row.try_get::<i64>(0)? > 0)
    }

    /// Warns, once, when tenants may open more connections than the central PostgreSQL server
    /// accepts. Every tenant's pool is on that server unless the tenant has one of its own.
    async fn warn_when_over_budget(&self) {
        if !self
            .central_url()
            .is_ok_and(|url| url.starts_with("postgres"))
        {
            return;
        }
        let limit = async {
            let rows = db::connection(&self.central.0)?
                .query("select current_setting('max_connections')")
                .select()
                .await?;
            let limit: Option<String> = rows.first().map(|row| row.try_get(0)).transpose()?;

            Ok::<_, laravel::Error>(limit.and_then(|limit| limit.parse::<u64>().ok()))
        };
        let Ok(Some(limit)) = limit.await else {
            return;
        };
        let most = connection_budget(
            self.config.max_open_tenants,
            self.config.max_connections,
            self.central.1.max_connections,
        );
        match most {
            Some(most) if most <= limit => {}
            Some(most) => tracing::warn!(
                most,
                limit,
                "this process may open {most} database connections, and PostgreSQL accepts {limit} in all: \
                 lower `TENANCY_MAX_OPEN_TENANTS` or `TENANCY_MAX_CONNECTIONS`, or raise `max_connections`",
            ),
            None => tracing::warn!(
                limit,
                "`TENANCY_MAX_OPEN_TENANTS=0` sets no limit on tenants' connection pools, and PostgreSQL \
                 accepts {limit} connections in all",
            ),
        }
    }

    /// Closes the connections of the tenants that have gone unused longest, until there's room for
    /// one more under `TENANCY_MAX_OPEN_TENANTS`, counting the room held for pools about to open.
    /// A tenant that any work is bound to keeps its connection, so when every tenant is busy
    /// there's no room, and it returns `false`. Without `TENANCY_OPEN_TENANT_WAIT` a pool opens
    /// anyway, and the limit is passed for a while.
    /// Whether `make_room` would find room, without closing anything.
    fn has_room(&self, connected: &HashMap<String, Open>) -> bool {
        let limit = self.config.max_open_tenants;
        limit == 0
            || connected.len() + self.reserved.load(Ordering::SeqCst) < limit
            || connected
                .values()
                .any(|open| open.leased.load(Ordering::SeqCst) == 0)
    }

    fn make_room(&self, connected: &mut HashMap<String, Open>) -> bool {
        let limit = self.config.max_open_tenants;
        while limit > 0 && connected.len() + self.reserved.load(Ordering::SeqCst) >= limit {
            let idle = connected
                .iter()
                .filter(|(_, open)| open.leased.load(Ordering::SeqCst) == 0)
                .min_by_key(|(_, open)| open.used)
                .map(|(key, _)| key.clone());
            let Some(open) = idle.and_then(|key| connected.remove(&key)) else {
                return false;
            };
            self.forget(&open);
        }

        true
    }

    /// Closes a pool that's no longer registered for its tenant, and forgets what was learned
    /// about its connection.
    fn forget(&self, open: &Open) {
        db::manager().remove_connection(&open.connection);
        crate::scope::freed().notify_waiters();
        let prefix = format!("{}.", open.connection);
        self.linked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|checked| !checked.starts_with(&prefix));
    }

    /// Closes the pool and waits up to `TENANCY_DROP_WAIT` for work still bound to it, even
    /// between queries. No new work starts on the pool. Its name is never used again.
    ///
    /// # Errors
    ///
    /// Returns an error when work is still using the pool once the wait is over.
    pub(crate) async fn release(&self, key: &str) -> Result<()> {
        self.release_waiting(key, None).await
    }

    /// As [`release`](Self::release), including pools the tenant opened under an earlier key,
    /// before a rename. A teardown finds those by the tenant's primary key.
    pub(crate) async fn release_all(&self, tenant: &Entry) -> Result<()> {
        self.release_waiting(&tenant.key, Some(&tenant.id)).await
    }

    async fn release_waiting(&self, key: &str, id: Option<&str>) -> Result<()> {
        let pools = {
            let mut connected = self
                .connected
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut closing = self.closing.lock().unwrap_or_else(PoisonError::into_inner);
            // Pools an earlier drop gave up waiting on, kept under the key the tenant had then,
            // are still waited on: their work may still be running.
            let mut kept = Vec::new();
            if let Some(id) = id {
                for (other, waiting) in closing.iter_mut() {
                    if other != key {
                        kept.extend(waiting.iter().filter(|pool| pool.id == id).cloned());
                        waiting.retain(|pool| pool.id != id);
                    }
                }
                closing.retain(|_, waiting| !waiting.is_empty());
            }
            let pools = closing.entry(key.to_owned()).or_default();
            pools.extend(kept);
            if let Some(open) = connected.remove(key) {
                if let Ok(pool) = db::connection(&open.connection) {
                    pools.push(Closing {
                        pool,
                        leased: Arc::clone(&open.leased),
                        id: open.id.clone(),
                    });
                }
                self.forget(&open);
            }
            if let Some(id) = id {
                let earlier: Vec<String> = connected
                    .iter()
                    .filter(|(_, open)| open.id == id)
                    .map(|(name, _)| name.clone())
                    .collect();
                for name in earlier {
                    if let Some(open) = connected.remove(&name) {
                        if let Ok(pool) = db::connection(&open.connection) {
                            pools.push(Closing {
                                pool,
                                leased: Arc::clone(&open.leased),
                                id: open.id.clone(),
                            });
                        }
                        self.forget(&open);
                    }
                }
            }

            pools.clone()
        };
        self.disconnect(key);
        if let Some(id) = id {
            self.forget_lookups_of(id);
        }

        // Laravel can give back a connection, then reconnect to retry the same query. Waiting
        // for the pool alone could let the retry reach a new database under the old name.
        let wait = Duration::from(self.config.drop_wait);
        let closed = async {
            for closing in &pools {
                closing.pool.close().await;
            }
            unleased(&pools).await;
        };
        if tokio::time::timeout(wait, closed).await.is_err() {
            return Err(laravel::Error::msg(format!(
                "work as the tenant `{key}` was still using its database after `TENANCY_DROP_WAIT` \
                     ({}s), so its database was left as it is: try again once that work is done",
                wait.as_secs()
            )));
        }
        self.closing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);

        Ok(())
    }

    /// Marks the tenant's key as being dropped until the returned guard is dropped. Work that
    /// isn't bound to the tenant already is refused meanwhile.
    pub(crate) fn mark_dropping(&self, key: &str) -> DroppingMark<'_> {
        let _connected = self
            .connected
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *self
            .dropping
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.to_owned())
            .or_default() += 1;

        DroppingMark {
            tenancy: self,
            key: key.to_owned(),
        }
    }

    /// Refuses work for a tenant whose key is being dropped.
    fn refuse_while_dropping(&self, key: &str) -> Result<()> {
        if self
            .dropping
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(key)
        {
            // A request gets a `503`, as it would while the tenant is down for maintenance.
            return Err(laravel::abort_with(
                503,
                format!("the tenant `{key}` is being deleted, so it can't run"),
            ));
        }

        Ok(())
    }

    /// Forgets the tenant's connection and closes its pool, as after its database is dropped.
    pub(crate) fn disconnect(&self, key: &str) {
        // Held until the framework has forgotten the connection too, so a tenant that's bound
        // meanwhile can't be left registered here and missing there.
        let mut connected = self
            .connected
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(open) = connected.remove(key) {
            self.forget(&open);
        }
        drop(connected);
        self.forget_lookups(key);
    }

    /// Forgets the tenants found for `key`, so the next request or job looks the tenant up again,
    /// and a lookup under way now isn't remembered. Its pools stay, for a drop to wait on.
    pub(crate) fn forget_lookups(&self, key: &str) {
        let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        found.entries.retain(|_, (tenant, _)| tenant.key != key);
        self.forgotten.fetch_add(1, Ordering::SeqCst);
    }

    /// As [`forget_lookups`](Self::forget_lookups), for the tenant whose primary key is `id`,
    /// under whatever key it was found: one renamed since is still remembered under its old one.
    pub(crate) fn forget_lookups_of(&self, id: &str) {
        let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        found.entries.retain(|_, (tenant, _)| tenant.id != id);
        self.forgotten.fetch_add(1, Ordering::SeqCst);
    }
}

/// How far one binding got: the room held for the pool it opens, and whether it waited on the way.
#[derive(Default)]
struct Attempt {
    room: Option<Room>,
    slow: bool,
}

/// A pool of a tenant being dropped, and the count of the work still bound to it.
#[derive(Clone)]
struct Closing {
    pool: db::Connection,
    leased: Arc<AtomicUsize>,
    /// The primary key of the tenant the pool was opened for.
    id: String,
}

/// Returns once no work is bound to any of `pools`.
async fn unleased(pools: &[Closing]) {
    loop {
        // Listened for before looking, so a lease let go of in between still wakes it.
        let freed = crate::scope::freed().notified();
        let mut freed = std::pin::pin!(freed);
        freed.as_mut().enable();
        if pools
            .iter()
            .all(|closing| closing.leased.load(Ordering::SeqCst) == 0)
        {
            return;
        }
        freed.await;
    }
}

/// Keeps a tenant's key marked as being dropped, from [`Tenancy::mark_dropping`].
pub(crate) struct DroppingMark<'a> {
    tenancy: &'a Tenancy,
    key: String,
}

impl Drop for DroppingMark<'_> {
    fn drop(&mut self) {
        let mut dropping = self
            .tenancy
            .dropping
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = dropping.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                dropping.remove(&self.key);
            }
        }
    }
}

/// Room held under `TENANCY_MAX_OPEN_TENANTS` for a pool that's about to open. Given back when
/// it's dropped without a pool opening in it.
struct Room {
    reserved: Arc<AtomicUsize>,
    used: bool,
}

impl Room {
    /// The pool has opened, and takes the room's place in the count.
    fn use_up(mut self) {
        self.used = true;
        self.reserved.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        if !self.used {
            self.reserved.fetch_sub(1, Ordering::SeqCst);
            crate::scope::freed().notify_waiters();
        }
    }
}

/// Whether binding `tenant` at `place` adds a pool: the key has none, and no pool already opened
/// for the tenant at the place moves over to it.
fn grows(
    connected: &HashMap<String, Open>,
    key: &str,
    tenant: &Entry,
    place: &Destination,
) -> bool {
    !connected.contains_key(key)
        && !connected
            .values()
            .any(|open| open.id == tenant.id && open.place == *place)
}

/// The first eligible root is also the canonical root for generated URLs.
pub(crate) fn subdomain_roots(config: &TenancyConfig) -> Vec<String> {
    laravel::config()
        .get::<crate::config::TenantRoots>()
        .map_or_else(|| central_domains(config), |roots| roots.0.clone())
}

/// The hosts that serve the central application.
pub(crate) fn central_domains(config: &TenancyConfig) -> Vec<String> {
    if config.central_domains.is_empty() {
        return vec![host_of(&laravel::config().app.url).to_ascii_lowercase()];
    }

    config
        .central_domains
        .iter()
        .map(|domain| domain.trim().to_ascii_lowercase())
        .collect()
}

/// Returns whether `key` is reserved, so no tenant may have it: it's in `TENANCY_RESERVED_KEYS`,
/// or it's the first label of a central domain that's a subdomain of another, such as `admin`
/// with `admin.example.com` and `example.com`.
///
/// Check a key a customer picks at sign-up before you create the tenant:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # use laravel::validation::invalid;
/// # struct Form {slug: String}
/// # async fn example(form: Form) -> laravel::Result<()> {
/// if tenancy::is_reserved(&form.slug) {
///     invalid!(slug => "That name is taken.");
/// }
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
///
/// The [`TenantKey`](crate::validation::TenantKey) rule checks this, and that the key is one a
/// tenant can have.
///
/// # Panics
///
/// Panics outside the application.
#[must_use]
pub fn is_reserved(key: &str) -> bool {
    reserved(laravel::config().section::<TenancyConfig>(), key)
}

/// Whether `key` is reserved under `config`.
pub(crate) fn reserved(config: &TenancyConfig, key: &str) -> bool {
    let key = key.trim().to_ascii_lowercase();
    let key = key.as_str();
    if config
        .reserved_keys
        .iter()
        .any(|reserved| reserved.trim().eq_ignore_ascii_case(key))
    {
        return true;
    }
    // A tenant with the key couldn't be reached by subdomain: the host is central.
    let central = central_domains(config);

    central.iter().any(|domain| {
        domain
            .strip_prefix(key)
            .and_then(|parent| parent.strip_prefix('.'))
            .is_some_and(|parent| central.iter().any(|other| other == parent))
    })
}

/// The host of a URL such as `https://example.com:8000/path`.
pub(crate) fn host_of(url: &str) -> &str {
    let authority = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);

    host.rsplit_once(':')
        .filter(|(_, port)| port.bytes().all(|byte| byte.is_ascii_digit()))
        .map_or(host, |(host, _)| host)
}

/// The port of a URL such as `http://localhost:8000`, when it names one.
pub(crate) fn port_of(url: &str) -> Option<&str> {
    let authority = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();

    authority
        .rsplit_once(':')
        .map(|(_, port)| port)
        .filter(|port| !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()))
}

/// The schema `TENANCY_CENTRAL_SCHEMA` names, when it names one other than `public`.
fn central_schema(config: &TenancyConfig) -> Option<&str> {
    config
        .central_schema
        .as_deref()
        .map(str::trim)
        .filter(|schema| !schema.is_empty() && *schema != "public")
}

/// The statements that put the central connection in the schema `TENANCY_CENTRAL_SCHEMA` names:
/// one that makes sure the schema exists, so a new database can be migrated, and one that sets the
/// search path to it and the schemas of `TENANCY_SEARCH_PATH`. Empty without the setting, and when
/// a name isn't one that's safe to write into a statement, which stops the application at boot.
pub(crate) fn central_schema_statements(config: &TenancyConfig) -> Vec<String> {
    let Some(schema) = central_schema(config).filter(|schema| is_database(schema)) else {
        return Vec::new();
    };
    let extras: Vec<_> = config
        .search_path
        .iter()
        .map(|extra| extra.trim())
        .filter(|extra| !extra.is_empty())
        .collect();
    if !extras.iter().all(|extra| is_database(extra)) {
        return Vec::new();
    }
    let path: Vec<_> = std::iter::once(schema)
        .chain(extras)
        .map(|schema| quote(schema, '"'))
        .collect();

    vec![
        format!("CREATE SCHEMA IF NOT EXISTS {}", quote(schema, '"')),
        format!("SET search_path TO {}", path.join(", ")),
    ]
}

/// The estimated connections at the target pool count, plus central. Bursts and nested work
/// can exceed it. Unlimited pools have no estimate.
pub(crate) fn connection_budget(open_tenants: usize, each: u32, central: u32) -> Option<u64> {
    (open_tenants > 0).then(|| open_tenants as u64 * u64::from(each) + u64::from(central))
}

/// Whether `key` can be a tenant's key.
///
/// Capital letters are out because a key becomes a subdomain and a connection name, where `Acme`
/// and `acme` would be the same tenant.
pub(crate) fn is_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 48
        && key.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

/// Whether `name` can be a tenant's database. PostgreSQL cuts longer names short, which could make
/// two tenants' names the same, and some servers and file systems ignore the case of a name,
/// which could do the same.
pub(crate) fn is_database(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

/// The name of the database a URL points at, in lowercase: the last part of its path, without a
/// SQLite file's extension.
pub(crate) fn central_database(url: &str) -> String {
    let location = url.split(['?', '#']).next().unwrap_or_default();
    if location.starts_with("sqlite") {
        let file = location
            .rsplit(['/', ':'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();

        return [".sqlite3", ".sqlite", ".db"]
            .into_iter()
            .find_map(|extension| file.strip_suffix(extension))
            .unwrap_or(&file)
            .to_owned();
    }

    let rest = location
        .split_once("://")
        .map_or(location, |(_, rest)| rest);
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let database = path.trim_matches('/');
    if !database.is_empty() {
        return database.to_ascii_lowercase();
    }

    // A URL with no database, such as `postgres://app@host:5432`, connects to the database named
    // after its user.
    let user = authority.rsplit_once('@').map_or("", |(user, _)| user);

    user.split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// The most tenants a process remembers at once, for `TENANCY_LOOKUP_CACHE`.
const REMEMBERED: usize = 10_000;

/// The longest primary key, in characters, the package's central tables hold for a tenant.
pub(crate) const MAX_TENANT_ID: usize = 191;

/// The databases every server has for itself, which no tenant can be given.
const SYSTEM_DATABASES: [&str; 7] = [
    "postgres",
    "template0",
    "template1",
    "mysql",
    "information_schema",
    "performance_schema",
    "sys",
];

/// The file a SQLite URL opens, worked out as Laravel works it out: after `sqlite:` and an
/// optional `//`, up to the query, with percent escapes decoded, under the application's base
/// path when it's relative. What's checked and what's removed is then the file Laravel opens.
pub(crate) fn sqlite_path(url: &str) -> std::path::PathBuf {
    let rest = url.strip_prefix("sqlite:").unwrap_or(url);
    let path = rest.split_once('?').map_or(rest, |(path, _)| path);
    let path = path.strip_prefix("//").unwrap_or(path);

    laravel::config().app.base_path.join(percent_decoded(path))
}

/// `text` with each `%` and two hex digits decoded to its byte, read as UTF-8 with anything
/// invalid replaced, as Laravel decodes a SQLite URL's path.
pub(crate) fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = |byte: u8| char::from(byte).to_digit(16);
        if bytes[at] == b'%'
            && let (Some(high), Some(low)) = (
                bytes.get(at + 1).copied().and_then(hex),
                bytes.get(at + 2).copied().and_then(hex),
            )
        {
            decoded.push(u8::try_from(high * 16 + low).unwrap_or(b'%'));
            at += 3;
            continue;
        }
        decoded.push(bytes[at]);
        at += 1;
    }

    String::from_utf8_lossy(&decoded).into_owned()
}

/// The central connection's URL, pointed at the database `database` instead.
///
/// A SQLite tenant's file sits beside the central database's file.
pub(crate) fn tenant_url(url: &str, database: &str) -> Result<String> {
    let (location, query) = match url.split_once('?') {
        Some((location, query)) => (location, Some(query)),
        None => (url, None),
    };
    // The tenant's database is named in the URL's path. Laravel lets some options name another
    // database instead, or sign in as someone else, and SQLite's `mode=memory` leaves the file
    // out altogether, so every tenant would open one shared in-memory database.
    for (option, value) in query.map(options).unwrap_or_default() {
        let names_another = matches!(option.as_str(), "dbname" | "user" | "password")
            || (location.starts_with("sqlite:") && option == "mode" && value == "memory");
        if names_another {
            return Err(laravel::Error::msg(format!(
                "a database URL that tenants' URLs are made from can't set `{option}`: \
                     the package names each tenant's database, and signs in as the URL's user. Put \
                     the database and user in the URL itself"
            )));
        }
    }
    let location = if let Some(path) = location.strip_prefix("sqlite:") {
        let path = path.strip_prefix("//").unwrap_or(path);
        if path.is_empty() || path == ":memory:" {
            return Err(laravel::Error::msg(
                "tenants can't live beside an in-memory SQLite database: point `DATABASE_URL` at a file",
            ));
        }
        let directory = path.rsplit_once('/').map_or("", |(directory, _)| directory);
        if directory.is_empty() {
            format!("sqlite://{database}.sqlite")
        } else {
            format!("sqlite://{directory}/{database}.sqlite")
        }
    } else {
        let Some((scheme, rest)) = location.split_once("://") else {
            return Err(laravel::Error::msg(
                "the central database URL has no scheme",
            ));
        };
        let authority = rest
            .split_once('/')
            .map_or(rest, |(authority, _)| authority);

        // A schema login uses the name PostgreSQL reported. Keep its URL spelling
        // so an encoded delimiter in the database name stays in the path.
        let database = rest
            .split_once('/')
            .map(|(_, path)| path)
            .filter(|path| is_postgres(url) && percent_decoded(path) == database)
            .unwrap_or(database);
        format!("{scheme}://{authority}/{database}")
    };

    Ok(match query {
        Some(query) => format!("{location}?{query}"),
        None => location,
    })
}

/// The options in a URL's query, decoded as Laravel reads them.
fn options(query: &str) -> Vec<(String, String)> {
    let decode = |text: &str| {
        let bytes = text.as_bytes();
        let mut decoded = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            let byte = bytes[index];
            let escaped = (byte == b'%')
                .then(|| text.get(index + 1..index + 3))
                .flatten()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok());
            match (byte, escaped) {
                (_, Some(escaped)) => {
                    decoded.push(escaped);
                    index += 3;
                }
                (b'+', None) => {
                    decoded.push(b' ');
                    index += 1;
                }
                (byte, None) => {
                    decoded.push(byte);
                    index += 1;
                }
            }
        }

        String::from_utf8_lossy(&decoded).into_owned()
    };

    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (option, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(option), decode(value))
        })
        .collect()
}

/// The user a database URL signs in as, such as `root` in `mysql://root:secret@db/app`.
fn user_of(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?']).next()?;
    let (userinfo, _) = authority.rsplit_once('@')?;

    Some(userinfo.split(':').next().unwrap_or(userinfo))
}

fn postgres_role<'a>(username: &'a str, suffix: &str, central: bool) -> Result<&'a str> {
    username
        .strip_suffix(suffix)
        .or_else(|| central.then_some(username))
        .filter(|role| !role.is_empty() && !role.contains('.'))
        .ok_or_else(|| {
            laravel::Error::msg(
                "the PostgreSQL server username doesn't match TENANCY_POSTGRES_USERNAME_SUFFIX",
            )
        })
}

fn is_postgres(url: &str) -> bool {
    url.starts_with("postgres:") || url.starts_with("postgresql:")
}

/// Only the connection username carries the route. The role has already been
/// validated as a database name and the generated password is hexadecimal.
fn with_credentials(
    url: &str,
    role: &str,
    password: &str,
    postgres: &crate::PostgresConfig,
) -> Result<String> {
    let suffix = postgres
        .username_suffix
        .as_deref()
        .filter(|_| is_postgres(url))
        .unwrap_or_default();
    let username = if suffix.is_empty() {
        Cow::Borrowed(role)
    } else {
        Cow::Owned(format!("{role}{suffix}"))
    };
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| laravel::Error::msg("the central database URL has no scheme"))?;
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);

    Ok(format!("{scheme}://{username}:{password}@{host}{path}"))
}

/// A password worked out from `APP_KEY`: a signature of `parts` under it, after `label`, which
/// keeps the passwords of one setting apart from another's. `setting` names what needs it, for the
/// error without a key.
fn derived_password(setting: &str, label: &[u8], parts: &[&str]) -> Result<String> {
    signature(
        || format!("`{setting}` works out each tenant's password from `APP_KEY`: set it"),
        label,
        parts,
    )
}

/// A signature of `parts` under `APP_KEY`, after `label`, which keeps the signatures of one use
/// apart from another's. `missing` says what needs the key, for the error without one.
pub(crate) fn signature(
    missing: impl FnOnce() -> String,
    label: &[u8],
    parts: &[&str],
) -> Result<String> {
    let config = laravel::config();
    let key = config
        .app
        .key
        .as_deref()
        .filter(|key| !key.is_empty())
        .ok_or_else(|| laravel::Error::msg(missing()))?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes())
        .map_err(|error| laravel::Error::msg(error.to_string()))?;
    mac.update(label);
    for (index, part) in parts.iter().enumerate() {
        // Kept apart, so `ab` and `c` don't sign the same as `a` and `bc`.
        if index > 0 {
            mac.update(b"\0");
        }
        mac.update(part.as_bytes());
    }

    Ok(mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// The PostgreSQL setting that names a connection's tenant to the row-level security policies.
pub(crate) const SETTING: &str = "tenancy.tenant";

/// Quotes `name` as an identifier, or as a string.
pub(crate) fn quote(name: &str, quote: char) -> String {
    let doubled = name.replace(quote, &format!("{quote}{quote}"));

    format!("{quote}{doubled}{quote}")
}

/// `url` with the password in its user information, if it has one, left out.
fn without_password(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    let Some((user_info, host)) = authority.rsplit_once('@') else {
        return url.to_owned();
    };
    let user = user_info
        .split_once(':')
        .map_or(user_info, |(user, _)| user);

    format!("{scheme}://{user}@{host}{path}")
}

#[cfg(test)]
mod tests {
    use super::{central_database, connection_budget, is_database, is_key, tenant_url};

    #[test]
    fn a_full_lookup_cache_makes_room_for_new_hosts_without_losing_fresh_entries_unnecessarily() {
        use super::{Entry, Lookups, REMEMBERED, Selection};
        use std::time::{Duration, Instant};

        let tenant = Entry {
            key: "acme".to_owned(),
            id: "1".to_owned(),
            ulid: false,
            database: None,
            server: None,
            isolation: Selection::Configured,
            down: false,
            pending: false,
            permit: None,
        };
        let mut cache = Lookups::default();
        let lifetime = Duration::from_secs(60);
        for i in 0..REMEMBERED {
            cache.insert(&i.to_string(), &tenant, lifetime);
        }
        // Only one has expired. Reclaim it even though a sweep isn't due yet.
        cache.entries.get_mut("0").unwrap().1 = Instant::now() - lifetime;
        cache.insert("new", &tenant, lifetime);
        assert!(!cache.entries.contains_key("0"));
        assert!(cache.entries.contains_key("new"));
        assert_eq!(cache.entries.len(), REMEMBERED);

        cache.insert("next", &tenant, lifetime);
        assert!(cache.entries.contains_key("next"));
        assert!(cache.entries.len() <= REMEMBERED);
    }

    #[test]
    fn routing_changes_only_the_connection_username() {
        let login = |url: &str, role: &str, suffix: Option<&str>| {
            let config = crate::PostgresConfig {
                username_suffix: suffix.map(str::to_owned),
            };
            config.validate().unwrap();
            super::with_credentials(url, role, "a09f", &config).unwrap()
        };
        let central = "postgresql://postgres%2Eabc123xyz:p%40ss%3Aword@[::1]:5440/app%3Fdb?sslmode=verify-full&sslrootcert=system&application_name=a%20b";
        let url = tenant_url(central, "app?db").unwrap();
        for (role, suffix, expected) in [
            ("bluefinch", None, "bluefinch"),
            ("bluefinch", Some(".abc123xyz"), "bluefinch.abc123xyz"),
            ("globex", Some(".abc123xyz"), "globex.abc123xyz"),
        ] {
            assert_eq!(
                login(&url, role, suffix),
                format!(
                    "postgresql://{expected}:a09f@[::1]:5440/app%3Fdb?sslmode=verify-full&sslrootcert=system&application_name=a%20b"
                )
            );
        }
        for scheme in ["mysql", "mariadb"] {
            assert_eq!(
                login(
                    &format!("{scheme}://root@db/app"),
                    "bluefinch",
                    Some(".abc123xyz")
                ),
                format!("{scheme}://bluefinch:a09f@db/app")
            );
        }
        let error =
            tenant_url("postgres://app:private@db/app?pass%77ord=secret", "tenant").unwrap_err();
        assert!(!format!("{error:#}").contains("secret"));
    }

    #[test]
    fn the_application_role_is_reserved_and_another_servers_route_is_never_guessed() {
        let username = super::percent_decoded("tenant_admin%2Ebranch");
        assert_eq!(
            super::postgres_role(&username, ".branch", true).unwrap(),
            "tenant_admin"
        );
        assert_eq!(
            super::postgres_role(&username, ".branch", false).unwrap(),
            "tenant_admin"
        );
        assert!(super::postgres_role("tenant_admin", ".branch", false).is_err());
        for bad in ["", ".branch", "admin.other", "admin.branch.branch"] {
            assert!(super::postgres_role(bad, ".branch", true).is_err());
        }
    }

    #[test]
    fn a_tenant_url_points_at_the_tenants_database() {
        let url = |url| tenant_url(url, "tenant_acme").unwrap();

        assert_eq!(
            url("postgres://app:secret@db.internal:5432/laravel"),
            "postgres://app:secret@db.internal:5432/tenant_acme"
        );
        assert_eq!(
            url("postgres://postgres@127.0.0.1/laravel?sslmode=require"),
            "postgres://postgres@127.0.0.1/tenant_acme?sslmode=require"
        );
        assert_eq!(
            url("mysql://root@127.0.0.1"),
            "mysql://root@127.0.0.1/tenant_acme"
        );
        assert_eq!(
            url("sqlite://storage/app/database.sqlite?mode=rwc"),
            "sqlite://storage/app/tenant_acme.sqlite?mode=rwc"
        );
        assert_eq!(
            url("sqlite:///var/data/central.sqlite"),
            "sqlite:///var/data/tenant_acme.sqlite"
        );
        assert_eq!(
            url("sqlite://database.sqlite"),
            "sqlite://tenant_acme.sqlite"
        );
    }

    #[test]
    fn an_in_memory_database_cant_hold_tenants() {
        assert!(tenant_url("sqlite::memory:", "tenant_acme").is_err());
        // Laravel opens one shared in-memory database for every such URL, whatever its file.
        for url in [
            "sqlite://storage/central.sqlite?mode=memory&cache=shared",
            "sqlite://storage/central.sqlite?mode=memory",
            "sqlite://storage/central.sqlite?%6Dode=%6Demory",
        ] {
            assert!(tenant_url(url, "tenant_acme").is_err(), "{url}");
        }
    }

    #[test]
    fn a_tenant_url_cant_name_another_database_or_user_in_its_options() {
        for url in [
            "postgres://app@db/laravel?dbname=central",
            "postgres://app@db/laravel?sslmode=require&dbname=central",
            "postgres://app@db/laravel?db%6Eame=central",
            "postgres://app@db/laravel?user=postgres",
            "postgres://app@db/laravel?password=secret",
            "mysql://root@db/laravel?user=admin",
        ] {
            assert!(tenant_url(url, "tenant_acme").is_err(), "{url}");
        }
        // Other options are kept.
        assert!(
            tenant_url(
                "postgres://app@db/laravel?sslmode=require&application_name=app",
                "tenant_acme"
            )
            .is_ok()
        );
        assert!(
            tenant_url(
                "sqlite://storage/central.sqlite?mode=rwc&cache=shared",
                "tenant_acme"
            )
            .is_ok()
        );
    }

    #[test]
    fn keys_are_safe_to_use_in_database_names() {
        assert!(is_key("acme"));
        assert!(is_key("acme-eu_2"));
        assert!(!is_key(""));
        assert!(!is_key("acme.example"));
        assert!(!is_key("acme\"; DROP DATABASE central; --"));
        assert!(!is_key("../acme"));
    }

    #[test]
    fn the_central_databases_name_is_found_however_its_url_is_written() {
        for url in [
            "sqlite://storage/central.sqlite?mode=rwc",
            "sqlite:storage/central.sqlite",
            "sqlite:/var/data/Central.sqlite",
            "sqlite:central.sqlite",
            "postgres://user:secret@localhost:5432/central",
            "postgres://user:secret@localhost/central/",
            "mysql://root@127.0.0.1:3306/CENTRAL?ssl-mode=disabled",
            "sqlite:///var/data/central.SQLITE?mode=rwc",
            "sqlite:central.db",
            // With no database named, PostgreSQL uses the one named after the user.
            "postgres://central:secret@127.0.0.1:5433",
            "postgres://central@localhost",
        ] {
            assert_eq!(central_database(url), "central", "{url}");
        }
    }

    #[test]
    fn a_database_name_has_no_capitals_to_be_confused_by() {
        assert!(is_database("tenant_acme"));
        assert!(!is_database("Tenant_Acme"));
        assert!(!is_database("tenant acme"));
        assert!(!is_database(&"a".repeat(64)));
    }

    #[test]
    fn a_process_may_hold_every_open_tenants_pool_and_the_central_one() {
        assert_eq!(connection_budget(20, 3, 10), Some(70));
        assert_eq!(connection_budget(100, 5, 10), Some(510));
        // No limit on open tenants is no limit on connections.
        assert_eq!(connection_budget(0, 3, 10), None);
    }
}

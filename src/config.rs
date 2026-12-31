use std::fmt;
use std::str::FromStr;

use laravel::config::{Env, Section};
use laravel::time::ExactDuration;

// A separate section preserves existing TenancyConfig struct literals.
#[derive(Clone)]
pub(crate) struct TenantRoots(pub Vec<String>);

/// Connection routing for PostgreSQL tenant logins.
///
/// In `with_config`, set
/// `config.section_mut::<tenancy::PostgresConfig>().username_suffix = Some(".abc123xyz".into());`.
#[derive(Clone, Section)]
pub struct PostgresConfig {
    /// The routing suffix appended to a tenant's connection username, such as `.abc123xyz`.
    /// Omit it for ordinary PostgreSQL. It never becomes part of the SQL role.
    #[env("TENANCY_POSTGRES_USERNAME_SUFFIX")]
    pub username_suffix: Option<String>,
}

impl PostgresConfig {
    pub(crate) fn validate(&self) -> laravel::Result<()> {
        if let Some(suffix) = &self.username_suffix
            && !suffix.strip_prefix('.').is_some_and(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
        {
            return Err(laravel::Error::msg(
                "TENANCY_POSTGRES_USERNAME_SUFFIX needs a dot followed by ASCII letters, digits, hyphens or underscores",
            ));
        }
        Ok(())
    }
}

/// The package's settings, each read from the environment.
///
/// An application may change them in `with_config`:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # async fn example(config: &mut laravel::config::Config) -> laravel::Result<()> {
/// config.section_mut::<tenancy::TenancyConfig>().database_prefix = "customer_".into();
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
#[derive(Debug, Clone, Section)]
pub struct TenancyConfig {
    /// How tenants' data is kept apart: a database each, a schema each inside your central
    /// PostgreSQL database, or shared tables with PostgreSQL's row-level security.
    /// With [`Tenantable::isolation_column`](crate::Tenantable::isolation_column), each row
    /// chooses its own mode and this setting selects the supply of pending tenants.
    #[env("TENANCY_ISOLATION", default = Isolation::Database)]
    pub isolation: Isolation,

    /// Whether work has to say where it runs. With this on, a query that's neither a tenant's nor
    /// inside [`tenancy::central`](crate::central) fails, where it would otherwise read your
    /// central database.
    #[env("TENANCY_STRICT", default = false)]
    pub strict: bool,

    /// With PostgreSQL, the schema your central application's tables are in, when it isn't
    /// `public`. The provider creates it, and puts your central connection in it.
    #[env("TENANCY_CENTRAL_SCHEMA")]
    pub central_schema: Option<String>,

    /// What a tenant's database or schema name starts with. The tenant's key follows it.
    #[env("TENANCY_DATABASE_PREFIX", default = "tenant_")]
    pub database_prefix: String,

    /// With `schema` isolation, the schemas a tenant's connection sees after its own, such as one
    /// that holds your PostgreSQL extensions: `TENANCY_SEARCH_PATH=extensions`.
    #[env("TENANCY_SEARCH_PATH", separator = ",")]
    pub search_path: Vec<String>,

    /// With `schema` isolation, whether each tenant's connection runs as a PostgreSQL role of the
    /// tenant's own, which can use the tenant's schema and no other tenant's.
    #[env("TENANCY_SCHEMA_ROLES", default = false)]
    pub schema_roles: bool,

    /// With `TENANCY_SCHEMA_ROLES`, whether each tenant's connection signs in as the tenant's role
    /// itself, instead of signing in as your application's role and switching to the tenant's.
    /// A connection that signs in as your application's role can switch back with `RESET ROLE`,
    /// so a statement injected into one tenant's work could reach every tenant's schema. One that
    /// signs in as the tenant's role has no other role to go back to. Each role's password is
    /// worked out from `APP_KEY`, so nothing has to store it.
    #[env("TENANCY_SCHEMA_USERS", default = false)]
    pub schema_users: bool,

    /// With `database` isolation on MySQL, MariaDB, or PostgreSQL 15 or later, whether each
    /// tenant's connection signs in as a user of the tenant's own, which can use the tenant's
    /// database and no other. Its password is worked out from `APP_KEY`, so nothing has to store
    /// it.
    #[env("TENANCY_DATABASE_USERS", default = false)]
    pub database_users: bool,

    /// How long the tenant a request names is remembered before it's looked up again, read from
    /// `TENANCY_LOOKUP_CACHE` in seconds. Zero, the default, looks it up on every request.
    /// `TENANCY_CACHE_SECONDS`, its name before 0.11, is still read.
    #[env("TENANCY_LOOKUP_CACHE", "TENANCY_CACHE_SECONDS", seconds, default = 0)]
    pub lookup_cache: ExactDuration,

    /// How long an impersonation token can be redeemed for, read from
    /// `TENANCY_IMPERSONATION_LIFETIME` in seconds. A minute by default.
    #[env("TENANCY_IMPERSONATION_LIFETIME", seconds, default = 60)]
    pub impersonation_lifetime: ExactDuration,

    /// How long a tenant's database goes between checks that it isn't your central database, a
    /// copy of it, or another tenant's, read from `TENANCY_CHECK_INTERVAL` in seconds. A minute
    /// by default. A database is always checked before its first use. With `0`, it's checked
    /// again every time work starts as the tenant, for the price of a query or two each time.
    #[env("TENANCY_CHECK_INTERVAL", seconds, default = 60)]
    pub check_interval: ExactDuration,

    /// How long `drop_database` waits for work that's still using the tenant's database, such as
    /// a transaction or a streamed export, read from `TENANCY_DROP_WAIT` in seconds. Half a
    /// minute by default. The tenant's connection pool is closed first, so no new work starts on
    /// it, and nothing is deleted until the work under way has finished. Past the wait, the
    /// database is left as it is and `drop_database` returns an error: try again later.
    #[env("TENANCY_DROP_WAIT", seconds, default = 30)]
    pub drop_wait: ExactDuration,

    /// The hosts that serve the central application. Without any, the host of `APP_URL` is the
    /// only central host.
    #[env("TENANCY_CENTRAL_DOMAINS", separator = ",")]
    pub central_domains: Vec<String>,

    /// Keys no tenant may have, because your platform uses them for itself, such as `www`, `api`,
    /// or `admin`. A request that names one by subdomain, path, or header gets a `404`, and
    /// `create_database` refuses a tenant that has one. The first label of a central domain that's
    /// a subdomain of another, such as `admin` for `admin.example.com`, is reserved as well.
    ///
    /// The keys in `TENANCY_RESERVED_KEYS` are reserved as well as the built-in ones, so naming a
    /// few of your own never frees `www` or `admin` by accident. To free a built-in key, or to
    /// reserve nothing, change the list in `with_config`.
    #[env(with = reserved_keys_from_env, default = reserved_keys())]
    pub reserved_keys: Vec<String>,

    /// A request header that names the tenant, such as `X-Tenant`, for API clients that call a
    /// central domain on your `api` routes. Without one, headers never identify a tenant.
    #[env("TENANCY_HEADER")]
    pub header: Option<String>,

    /// Whether the `Origin` header names the tenant on your `api` routes, for a frontend on a
    /// tenant's domain that calls an API on a central domain. The page's host is matched like a
    /// request's: a tenant's subdomain, or a domain of its own.
    #[env("TENANCY_ORIGIN", default = false)]
    pub origin: bool,

    /// Target number of registered tenant pools per process. Past it, the pool of the tenant that
    /// has gone unused longest, and that nothing is using, is closed, and opens again the next
    /// time that tenant is used. `0` sets no limit.
    #[env("TENANCY_MAX_OPEN_TENANTS", default = 20)]
    pub max_open_tenants: usize,

    /// How long work waits for room under `TENANCY_MAX_OPEN_TENANTS` when every open pool is in
    /// use, read from `TENANCY_OPEN_TENANT_WAIT` in seconds. Zero, the default, doesn't wait: a
    /// new pool opens past the target. Idle pools are evicted only when another pool needs
    /// room. With a positive wait, ordinary work waits for a pool to be free, and fails with a
    /// `503` when the wait runs out. Work that already runs as a tenant never waits, so a
    /// tenant's work that runs as another tenant can't end up waiting for itself.
    #[env("TENANCY_OPEN_TENANT_WAIT", seconds, default = 0)]
    pub open_tenant_wait: ExactDuration,

    /// Jobs that a tenant may dispatch and that run in the central context on purpose, by the
    /// name `#[job]` registers them under, so workers don't warn when they do. Laravel's own mail,
    /// SMS, Slack and broadcast deliveries are listed out of the box: they send what was rendered when the tenant
    /// queued them. The one thing they read while they run is an email's storage attachments, from
    /// the path given when it was queued, so build that path with `tenancy::storage::path`.
    /// `TENANCY_CENTRAL_JOBS`, split at its commas, adds to them. To take one off, change the
    /// list in `with_config`.
    #[env(with = central_jobs_from_env, default = central_jobs())]
    pub central_jobs: Vec<String>,

    /// The most connections each tenant's pool may open. A tenant that's idle holds none.
    #[env("TENANCY_MAX_CONNECTIONS", default = 3)]
    pub max_connections: u32,
}

/// The keys reserved out of the box: names a platform commonly uses for its own hosts, mail, and
/// marketing.
fn reserved_keys() -> Vec<String> {
    [
        "www",
        "api",
        "app",
        "admin",
        "console",
        "portal",
        "dashboard",
        "mail",
        "email",
        "webmail",
        "smtp",
        "imap",
        "pop",
        "pop3",
        "ftp",
        "mx",
        "mta-sts",
        "ns",
        "ns1",
        "ns2",
        "ns3",
        "ns4",
        "autodiscover",
        "autoconfig",
        "cdn",
        "static",
        "assets",
        "media",
        "files",
        "ws",
        "reverb",
        "blog",
        "docs",
        "help",
        "support",
        "status",
        "auth",
        "login",
        "sso",
        "signup",
        "register",
        "account",
        "billing",
        "marketing",
        "dev",
        "staging",
        "test",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The built-in keys, and those in `TENANCY_RESERVED_KEYS`, split at its commas.
fn reserved_keys_from_env(env: &Env) -> Option<Vec<String>> {
    let list = env.get::<String>("TENANCY_RESERVED_KEYS")?;
    let mut keys = reserved_keys();
    keys.extend(
        list.split(',')
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_owned),
    );

    Some(keys)
}

/// Laravel's jobs that deliver mail and text messages rendered when they were queued.
fn central_jobs() -> Vec<String> {
    [
        "laravel.mail.deliver.v1",
        "laravel.sms.deliver.v1",
        "laravel.slack.deliver.v1",
        "laravel.broadcast.deliver.v1",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Laravel's delivery jobs, and those in `TENANCY_CENTRAL_JOBS`, split at its commas.
fn central_jobs_from_env(env: &Env) -> Option<Vec<String>> {
    let list = env.get::<String>("TENANCY_CENTRAL_JOBS")?;
    let mut jobs = central_jobs();
    jobs.extend(
        list.split(',')
            .map(str::trim)
            .filter(|job| !job.is_empty())
            .map(str::to_owned),
    );

    Some(jobs)
}

/// How tenants' data is kept apart, from `TENANCY_ISOLATION`.
///
/// ```
/// use tenancy::Isolation;
///
/// assert_eq!("schema".parse::<Isolation>(), Ok(Isolation::Schema));
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Isolation {
    /// Each tenant has a database of its own: `database`.
    #[default]
    Database,
    /// Each tenant has a schema in the central PostgreSQL database: `schema`.
    Schema,
    /// Every tenant's rows share the central PostgreSQL database's tables, and row-level security
    /// shows each tenant its own: `rows`.
    Rows,
}

impl Isolation {
    /// The isolation's name, as `TENANCY_ISOLATION` gives it.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Database => "database",
            Self::Schema => "schema",
            Self::Rows => "rows",
        }
    }
}

impl FromStr for Isolation {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "database" => Ok(Self::Database),
            "schema" => Ok(Self::Schema),
            "rows" => Ok(Self::Rows),
            _ => Err(format!(
                "`{value}` isn't a kind of isolation: it can be `database`, `schema`, or `rows`"
            )),
        }
    }
}

impl fmt::Display for Isolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Database => "database",
            Self::Schema => "schema",
            Self::Rows => "rows",
        })
    }
}

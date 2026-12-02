use laravel::config::{Env, Section};

/// The package's settings, each read from the environment.
///
/// An application may change them in `with_config`:
///
/// ```ignore
/// config.section_mut::<tenancy::TenancyConfig>().database_prefix = "customer_".into();
/// ```
#[derive(Debug, Clone, Section)]
pub struct TenancyConfig {
    /// How tenants' data is kept apart: `database` for a database each, or `schema` for a schema
    /// each inside your central PostgreSQL database.
    #[env("TENANCY_ISOLATION", default = "database")]
    pub isolation: String,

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

    /// With `database` isolation on MySQL or MariaDB, whether each tenant's connection signs in
    /// as a user of the tenant's own, which can use the tenant's database and no other. Its
    /// password is worked out from `APP_KEY`, so nothing has to store it.
    #[env("TENANCY_DATABASE_USERS", default = false)]
    pub database_users: bool,

    /// How long, in seconds, the tenant a request names is remembered before it's looked up
    /// again. `0`, the default, looks it up on every request.
    #[env("TENANCY_CACHE_SECONDS", default = 0)]
    pub cache_seconds: u64,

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

    /// The most tenants that keep a connection pool at once. Past it, the pool of the tenant that
    /// has gone unused longest, and that nothing is using, is closed, and opens again the next
    /// time that tenant is used. `0` sets no limit.
    #[env("TENANCY_MAX_OPEN_TENANTS", default = 20)]
    pub max_open_tenants: usize,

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

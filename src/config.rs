use laravel::config::Section;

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

    /// What a tenant's database or schema name starts with. The tenant's key follows it.
    #[env("TENANCY_DATABASE_PREFIX", default = "tenant_")]
    pub database_prefix: String,

    /// The hosts that serve the central application. Without any, the host of `APP_URL` is the
    /// only central host.
    #[env("TENANCY_CENTRAL_DOMAINS", separator = ",")]
    pub central_domains: Vec<String>,

    /// A request header that names the tenant, such as `X-Tenant`, for API clients that call a
    /// central domain. Without one, headers never identify a tenant.
    #[env("TENANCY_HEADER")]
    pub header: Option<String>,

    /// The most tenants that keep a connection pool at once. Past it, the pool of the tenant that
    /// has gone unused longest, and that nothing is using, is closed, and opens again the next
    /// time that tenant is used. `0` sets no limit.
    #[env("TENANCY_MAX_OPEN_TENANTS", default = 100)]
    pub max_open_tenants: usize,

    /// The most connections each tenant's pool may open. A tenant that's idle holds none.
    #[env("TENANCY_MAX_CONNECTIONS", default = 5)]
    pub max_connections: u32,
}

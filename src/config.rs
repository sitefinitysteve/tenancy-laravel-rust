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
    /// What a tenant's database name starts with. The tenant's key follows it.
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

    /// The most connections each tenant's pool may open. A tenant that's idle holds none.
    #[env("TENANCY_MAX_CONNECTIONS", default = 5)]
    pub max_connections: u32,
}

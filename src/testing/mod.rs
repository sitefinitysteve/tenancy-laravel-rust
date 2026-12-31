//! Helpers for testing a tenant-aware application.
//!
//! ```no_run
//! # use laravel::prelude::*;
//! # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
//! # impl Tenantable for Tenant {}
//! use tenancy::testing::prelude::*;
//!
//! #[laravel::test]
//! async fn tenants_only_see_their_own_projects(app: Application) -> laravel::Result<()> {
//!     let acme = create!(Tenant { slug: "acme", name: "Acme" }).await?;
//!     acme.create_database().await?;
//!
//!     app.get("/projects").for_tenant(&acme).await.assert_ok();
//!
//!     Ok(())
//! }
//! # fn main() {}
//! ```

pub(crate) mod databases;

use laravel::testing::TestRequest;

use serde::Serialize;

use crate::tenancy::subdomain_roots;
use crate::tenant::Entry;
use crate::{TenancyConfig, Tenantable};

/// Returns the owner's namespace for a cooperating test worker's `TENANCY_TEST_NAMESPACE`.
/// Keep the owner alive until all workers have stopped.
pub async fn namespace() -> laravel::Result<String> {
    let tenancy = crate::tenancy::Tenancy::resolve().await;
    let configured = tenancy
        .configured
        .as_ref()
        .ok_or_else(|| laravel::Error::msg("namespace needs a testing application"))?;
    tenancy
        .config
        .database_prefix
        .strip_prefix(configured)
        .and_then(|suffix| suffix.strip_prefix("test_"))
        .and_then(|suffix| suffix.strip_suffix('_'))
        .map(str::to_owned)
        .ok_or_else(|| laravel::Error::msg("missing test namespace"))
}

/// Resolves the database or schema name before creation, without connecting to it.
/// Only available in the testing environment with separate databases or schemas.
pub async fn storage_name(tenant: &impl Tenantable) -> laravel::Result<String> {
    let tenancy = crate::tenancy::Tenancy::resolve().await;
    let entry = Entry::of(tenant);
    if !tenancy.testing || tenancy.isolation_of(&entry)? == crate::Isolation::Rows {
        return Err(laravel::Error::msg(
            "storage_name needs a testing application with tenant databases or schemas",
        ));
    }
    tenancy.database(&entry)
}

/// Everything a tenant-aware test needs: Laravel's own testing prelude, and this module's helpers.
pub mod prelude {
    pub use laravel::testing::prelude::*;

    pub use super::ForTenant;
    pub use crate::TenantOperations as _;
}

/// Sends a test request to a tenant.
pub trait ForTenant {
    /// Sends the request to the tenant's own domain, or its subdomain of your first central
    /// domain, the way the tenant's own browser would.
    #[must_use]
    fn for_tenant(self, tenant: &impl Tenantable) -> Self;

    /// Seeds the request's session with `values`, as a session that began at `tenant`:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # use tenancy::testing::prelude::*;
    /// # use serde_json::json;
    /// # async fn example(app: Application, acme: Tenant) -> laravel::Result<()> {
    /// app.get("/projects")
    ///     .for_tenant(&acme)
    ///     .with_tenant_session(&acme, json!({ "locale": "fr" }))
    ///     .await;
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// A session seeded with Laravel's `with_session` began nowhere, so a tenant's request starts
    /// a new, empty one in its place.
    #[must_use]
    fn with_tenant_session(self, tenant: &impl Tenantable, values: impl Serialize) -> Self;
}

impl ForTenant for TestRequest {
    fn for_tenant(self, tenant: &impl Tenantable) -> Self {
        if let Some(domain) = tenant.domain() {
            return self.header("host", domain);
        }
        let config = laravel::config();
        let central = subdomain_roots(config.section::<TenancyConfig>())
            .into_iter()
            .next()
            .unwrap_or_default();

        self.header("host", format!("{}.{central}", tenant.tenant_key()))
    }

    fn with_tenant_session(self, tenant: &impl Tenantable, values: impl Serialize) -> Self {
        let tenant = Entry::of(tenant);

        self.with_session(values)
            .with_session(crate::http::began_at(&tenant.key, &tenant.id))
    }
}

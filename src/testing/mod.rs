//! Helpers for testing a tenant-aware application.
//!
//! ```ignore
//! use tenancy::testing::prelude::*;
//!
//! #[laravel::test]
//! async fn tenants_only_see_their_own_projects(app: Application) -> laravel::Result<()> {
//!     let acme = Tenant::factory().create().await?;
//!     acme.create_database().await?;
//!
//!     app.get("/projects").for_tenant(&acme).await.assert_ok();
//!
//!     Ok(())
//! }
//! ```

pub(crate) mod databases;

use laravel::testing::TestRequest;

use crate::tenancy::central_domains;
use crate::{TenancyConfig, Tenantable};

/// Everything a tenant-aware test needs: Laravel's own testing prelude, and this module's helpers.
pub mod prelude {
    pub use laravel::testing::prelude::*;

    pub use super::ForTenant;
    pub use crate::Tenantable;
}

/// Sends a test request to a tenant.
pub trait ForTenant {
    /// Sends the request to the tenant's own domain, or its subdomain of your first central
    /// domain, the way the tenant's own browser would.
    #[must_use]
    fn for_tenant(self, tenant: &impl Tenantable) -> Self;
}

impl ForTenant for TestRequest {
    fn for_tenant(self, tenant: &impl Tenantable) -> Self {
        if let Some(domain) = tenant.domain() {
            return self.header("host", domain);
        }
        let config = laravel::config();
        let central = central_domains(config.section::<TenancyConfig>())
            .into_iter()
            .next()
            .unwrap_or_default();

        self.header("host", format!("{}.{central}", tenant.tenant_key()))
    }
}

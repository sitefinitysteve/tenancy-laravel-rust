//! Keeping tenants' files apart.

use crate::scope;

/// Returns `path` inside the current tenant's own directory, and unchanged in the central context.
///
/// Every tenant shares your disks, so two tenants that store `logo.png` would overwrite each
/// other. Give each tenant a directory:
///
/// ```ignore
/// use laravel::storage;
///
/// storage::put(&tenancy::storage::path("logo.png"), bytes).await?;
/// ```
///
/// Inside the `acme` tenant, the path is `tenants/acme/logo.png`.
///
/// # Panics
///
/// Panics outside the application, such as in a task spawned with `tokio::spawn`, where there's
/// no telling which tenant the work belongs to.
#[must_use]
pub fn path(path: &str) -> String {
    match scope::key_in("tenancy::storage::path()") {
        Some(tenant) => format!("tenants/{tenant}/{}", path.trim_start_matches('/')),
        None => path.to_owned(),
    }
}

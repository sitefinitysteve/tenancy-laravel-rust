//! Keeping tenants' files apart.

use laravel::routing::Params;
use laravel::storage::FileResponse;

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
/// Inside the `acme` tenant whose primary key is `7`, the path is `tenants/acme/7/logo.png`. The
/// primary key keeps a later tenant given the key `acme` out of the files the first one left.
///
/// # Panics
///
/// Panics outside the application, such as in a task spawned with `tokio::spawn`, where there's
/// no telling which tenant the work belongs to, and when the tenant's primary key has anything
/// but ASCII letters, digits, `-`, and `_` in it.
#[must_use]
pub fn path(path: &str) -> String {
    match scope::tenant_in("tenancy::storage::path()") {
        Some((tenant, id)) => format!("tenants/{tenant}/{id}/{}", path.trim_start_matches('/')),
        None => path.to_owned(),
    }
}

/// The route parameter that names the file: `{*path}`. It's read by name, so the route may have
/// other parameters, such as the `{tenant}` of path identification.
#[doc(hidden)]
#[derive(Debug, serde::Deserialize)]
pub struct Asset {
    pub path: String,
}

/// Serves a file from the `public` folder of the current tenant's directory on your default disk,
/// as a route handler, for files such as a tenant's logo:
///
/// ```ignore
/// route.get("/tenancy/assets/{*path}", tenancy::storage::asset);
/// ```
///
/// Name the wildcard `path`. It may sit inside a `/{tenant}` prefix too.
///
/// On `acme`'s domain, `/tenancy/assets/logo.png` is `tenants/acme/7/public/logo.png`, which
/// `path("public/logo.png")` names. Only that folder is served: the tenant's other files, such as
/// its invoices, aren't anyone's to download by guessing their names. A request on a central
/// domain gets a `404`, as does a path that tries to leave the folder.
///
/// # Errors
///
/// Returns a `404` when there's no tenant or no such file.
pub async fn asset(Params(Asset { path: file }): Params<Asset>) -> laravel::Result<FileResponse> {
    // Laravel refuses `..` in a disk's paths, but with a `500`, since it takes it for a mistake
    // in the code. Here it comes from the request, so it's refused as a file that isn't there.
    // Names Laravel keeps for files it's still writing are refused in the same way.
    let leaves = file
        .split('/')
        .any(|part| matches!(part, "" | "." | "..") || part.starts_with(".laravel-storage-"))
        || file.contains('\\')
        || file.chars().any(char::is_control);
    if scope::key().is_none() || leaves {
        return Err(laravel::abort(404));
    }

    laravel::storage::response(&path(&format!("public/{file}")))
}

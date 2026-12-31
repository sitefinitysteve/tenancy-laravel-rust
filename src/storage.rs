//! Keeping tenants' files apart.

use laravel::routing::Params;
use laravel::storage::FileResponse;

use crate::scope;

/// Returns `path` inside the current tenant's own directory, and unchanged in the central context.
///
/// Every tenant shares your disks, so two tenants that store `logo.png` would overwrite each
/// other. Give each tenant a directory:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # async fn example(bytes: Vec<u8>) -> laravel::Result<()> {
/// use laravel::storage;
///
/// storage::put(&tenancy::storage::path("logo.png"), bytes).await?;
/// # Ok(())
/// # }
/// # fn main() {}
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
/// ```no_run
/// # use laravel::prelude::*;
/// # async fn example(route: &mut Router) -> laravel::Result<()> {
/// route.get("/tenancy/assets/{*path}", tenancy::storage::asset);
/// # Ok(())
/// # }
/// # fn main() {}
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

/// A configured filesystem disk restricted to the tenant scope that opened it.
pub struct Disk {
    guard: scope::Guard,
    inner: laravel::storage::Disk,
    root: String,
}

/// Open a named Laravel disk in the current tenant's directory.
pub fn disk(name: &str) -> laravel::Result<Disk> {
    Ok(Disk {
        guard: scope::Guard::capture()?,
        inner: laravel::storage::disk(name)?,
        root: path(""),
    })
}

impl Disk {
    fn file(&self, name: &str) -> laravel::Result<String> {
        if name.contains(['\\', ':'])
            || name.chars().any(char::is_control)
            || name.split('/').any(|part| {
                matches!(part, "" | "." | "..")
                    || part.starts_with(".laravel-storage-")
                    || part.ends_with([' ', '.'])
            })
        {
            return Err(laravel::Error::msg("expected a relative tenant file name"));
        }
        Ok(format!("{}{name}", self.root))
    }

    /// Store a file, replacing it if it exists.
    pub async fn put(
        &self,
        name: &str,
        contents: impl laravel::storage::Contents,
    ) -> laravel::Result<()> {
        self.guard
            .run(async { self.inner.put(&self.file(name)?, contents).await })
            .await
    }

    /// Stream a file into this tenant's directory.
    pub async fn write_stream<S, E>(&self, name: &str, stream: S) -> laravel::Result<()>
    where
        S: futures_util::Stream<Item = Result<laravel::storage::Bytes, E>> + Send + 'static,
        E: Into<laravel::Error> + 'static,
    {
        self.guard
            .run(async { self.inner.write_stream(&self.file(name)?, stream).await })
            .await
    }

    /// Read the file's contents.
    pub async fn get(&self, name: &str) -> laravel::Result<laravel::storage::Bytes> {
        self.guard
            .run(async { self.inner.get(&self.file(name)?).await })
            .await
    }

    /// Whether the file exists.
    pub async fn exists(&self, name: &str) -> laravel::Result<bool> {
        self.guard
            .run(async { self.inner.exists(&self.file(name)?).await })
            .await
    }

    /// Delete a file from this tenant's directory.
    pub async fn delete(&self, name: &str) -> laravel::Result<()> {
        self.guard
            .run(async { self.inner.delete(&self.file(name)?).await })
            .await
    }

    /// Copy a file within this tenant's directory.
    pub async fn copy(&self, from: &str, to: &str) -> laravel::Result<()> {
        self.guard
            .run(async { self.inner.copy(&self.file(from)?, &self.file(to)?).await })
            .await
    }

    /// List files directly under a directory. Pass an empty string for the tenant root.
    pub async fn files(&self, directory: &str) -> laravel::Result<Vec<String>> {
        use futures_util::TryStreamExt;
        self.guard
            .run(async {
                let prefix = if directory.is_empty() {
                    self.root.trim_end_matches('/').to_owned()
                } else {
                    self.file(directory)?
                };
                let mut stream = self.inner.files(&prefix);
                let mut files = Vec::new();
                while let Some(path) = stream.try_next().await? {
                    let name = path.strip_prefix(&self.root).ok_or_else(|| {
                        laravel::Error::msg("the disk returned a file outside the tenant directory")
                    })?;
                    self.file(name)?;
                    files.push(name.to_owned());
                }
                Ok(files)
            })
            .await
    }

    /// Return the public URL when the underlying disk has one.
    pub async fn url(&self, name: &str) -> laravel::Result<String> {
        self.guard
            .run(async { self.inner.url(&self.file(name)?).await })
            .await
    }

    /// Issue a time-limited URL on disks that support signed downloads.
    pub async fn temporary_url(
        &self,
        name: &str,
        expiration: impl Into<laravel::time::Moment>,
    ) -> laravel::Result<String> {
        self.guard
            .run(async {
                self.inner
                    .temporary_url(&self.file(name)?, expiration)
                    .await
            })
            .await
    }
}

//! Keeping tenants' files apart.

use std::time::Duration;

use laravel::http::UploadedFile;
use laravel::routing::Params;
use laravel::storage::{FileResponse, Metadata, NotFound};
use tokio::time::Instant;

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

    /// The disk's own path of a directory, where an empty name is the tenant's root.
    fn directory(&self, name: &str) -> laravel::Result<String> {
        if name.is_empty() {
            Ok(self.root.trim_end_matches('/').to_owned())
        } else {
            self.file(name)
        }
    }

    /// The tenant's name for a path the disk returned, refused when it isn't in `directory`.
    fn returned(&self, directory: &str, path: &str) -> laravel::Result<String> {
        let name = path
            .strip_prefix(directory)
            .filter(|rest| rest.starts_with('/'))
            .and_then(|_| path.strip_prefix(&self.root))
            .ok_or_else(|| {
                laravel::Error::msg("the disk returned a file outside the tenant directory")
            })?;
        self.file(name)?;
        Ok(name.to_owned())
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

    /// Store an upload in `directory` under a random name, and return its name in this tenant's
    /// directory. The name ends with the extension of the upload's content, when it has one. Pass
    /// an empty `directory` for the tenant root.
    ///
    /// ```no_run
    /// # async fn example(contract: laravel::http::UploadedFile) -> laravel::Result<()> {
    /// let files = tenancy::storage::disk("local")?;
    /// let name = files.put_file("contracts", &contract).await?;
    /// let contents = files.get(&name).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn put_file(&self, directory: &str, file: &UploadedFile) -> laravel::Result<String> {
        self.guard
            .run(async {
                let directory = self.directory(directory)?;
                let path = self.inner.put_file(&directory, file).await?;
                self.returned(&directory, &path)
            })
            .await
    }

    /// Store an upload as `directory/name`, replacing any file there, and return its name in this
    /// tenant's directory. Don't pass the upload's `client_name`, which the user chooses.
    pub async fn put_file_as(
        &self,
        directory: &str,
        file: &UploadedFile,
        name: &str,
    ) -> laravel::Result<String> {
        self.guard
            .run(async {
                let directory = self.directory(directory)?;
                // Checked on its own, before anything is written.
                self.file(name)?;
                let path = self.inner.put_file_as(&directory, file, name).await?;
                self.returned(&directory, &path)
            })
            .await
    }

    /// Read the file's contents, up to 8 MiB.
    pub async fn get(&self, name: &str) -> laravel::Result<laravel::storage::Bytes> {
        self.guard
            .run(async { self.inner.get(&self.file(name)?).await })
            .await
    }

    /// Read a file of up to `limit` bytes. A larger one fails with
    /// [`TooLarge`](laravel::storage::TooLarge).
    pub async fn get_with_limit(
        &self,
        name: &str,
        limit: u64,
    ) -> laravel::Result<laravel::storage::Bytes> {
        self.guard
            .run(async { self.inner.get_with_limit(&self.file(name)?, limit).await })
            .await
    }

    /// The file's size in bytes.
    pub async fn size(&self, name: &str) -> laravel::Result<u64> {
        self.guard
            .run(async { self.inner.size(&self.file(name)?).await })
            .await
    }

    /// The file's size, MIME type, and modification time.
    pub async fn metadata(&self, name: &str) -> laravel::Result<Metadata> {
        self.guard
            .run(async { self.inner.metadata(&self.file(name)?).await })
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
                let directory = self.directory(directory)?;
                let mut stream = self.inner.files(&directory);
                let mut files = Vec::new();
                while let Some(path) = stream.try_next().await? {
                    files.push(self.returned(&directory, &path)?);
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

    /// Counts the tenant's files and their bytes, looking up at most `limit` files and stopping at
    /// `deadline`. What it counted before it stopped is kept.
    async fn measure(&self, limit: u64, deadline: Instant) -> (u64, u64, Option<DiskScanGap>) {
        use futures_util::StreamExt;
        let (mut files, mut bytes) = (0_u64, 0_u64);
        if Instant::now() >= deadline {
            return (files, bytes, Some(DiskScanGap::Timeout));
        }
        let scan = self.guard.run(async {
            let mut looked_up = 0;
            let mut gap = None;
            // Validate in listing order before admitting a lookup. Stop polling the listing
            // at the first bad path, even if there is room left in the buffer.
            let listed = self.inner.all_files(self.root.trim_end_matches('/'));
            let mut sizes = listed
                .take_while(|item| {
                    gap = match item {
                        Err(_) => Some(DiskScanGap::Error),
                        Ok(_) if looked_up == limit => Some(DiskScanGap::FileLimit),
                        // Raw storage::path names count too, but Laravel would read a//b as a/b.
                        Ok(path)
                            if !path.strip_prefix(&self.root).is_some_and(|name| {
                                name.split('/').all(|part| !matches!(part, "" | "." | ".."))
                            }) =>
                        {
                            Some(DiskScanGap::Error)
                        }
                        Ok(_) => {
                            looked_up += 1;
                            None
                        }
                    };
                    std::future::ready(gap.is_none())
                })
                .map(|item| async move { self.inner.metadata(&item?).await })
                // Keep results in order so a fast failure never hides an earlier file.
                // No task can outlive the deadline or escape the guard.
                .buffered(16);
            while let Some(result) = sizes.next().await {
                match result {
                    Ok(metadata) => {
                        files += 1;
                        bytes = bytes.saturating_add(metadata.size);
                    }
                    // Deleted since it was listed.
                    Err(error) if error.is::<NotFound>() => {}
                    Err(error) => return Err(error),
                }
            }
            drop(sizes);
            Ok(gap)
        });
        let gap = match tokio::time::timeout_at(deadline, scan).await {
            Ok(Ok(gap)) => gap,
            // The error can name the disk's root, bucket or endpoint, so it isn't kept.
            Ok(Err(_)) => Some(DiskScanGap::Error),
            Err(_) => Some(DiskScanGap::Timeout),
        };
        (files, bytes, gap)
    }
}

/// Why a disk's numbers aren't the whole of the tenant's files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum DiskScanGap {
    /// Nothing ran as the tenant, such as one that isn't ready or has been torn down.
    NotChecked,
    /// The tenant has more files than the scan may look up.
    FileLimit,
    /// The time for every scan of the run was used up.
    Timeout,
    /// Only the primary of a read-through disk can be listed.
    ReadThrough,
    /// The disk refused or failed a listing or a lookup.
    Error,
}

impl DiskScanGap {
    fn label(self) -> &'static str {
        match self {
            Self::NotChecked => "not-checked",
            Self::FileLimit => "file-limit",
            Self::Timeout => "timeout",
            Self::ReadThrough => "read-through",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum DiskScanStatus {
    Complete,
    /// The counts are what was found before the scan stopped, so the tenant has at least these.
    Incomplete,
    /// Nothing was counted, which isn't the same as no files.
    Unavailable,
}

/// A tenant's files on one disk.
#[derive(Debug, serde::Serialize)]
pub(crate) struct DiskUsage {
    pub disk: String,
    pub status: DiskScanStatus,
    pub files: Option<u64>,
    pub bytes: Option<u64>,
    pub reason: Option<DiskScanGap>,
}

impl DiskUsage {
    fn new(disk: &str, files: u64, bytes: u64, reason: Option<DiskScanGap>) -> Self {
        let status = match reason {
            None => DiskScanStatus::Complete,
            Some(_) if files > 0 => DiskScanStatus::Incomplete,
            Some(_) => DiskScanStatus::Unavailable,
        };
        let counted = status != DiskScanStatus::Unavailable;
        Self {
            disk: disk.to_owned(),
            status,
            files: counted.then_some(files),
            bytes: counted.then_some(bytes),
            reason,
        }
    }
}

impl std::fmt::Display for DiskUsage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "disk {}: ", self.disk)?;
        match (self.files, self.bytes) {
            (Some(files), Some(bytes)) => {
                if self.status == DiskScanStatus::Incomplete {
                    f.write_str("at least ")?;
                }
                write!(f, "{files} file(s), {bytes} bytes")?;
            }
            _ => f.write_str("unavailable")?,
        }
        match self.reason {
            Some(reason) => write!(f, " ({})", reason.label()),
            None => Ok(()),
        }
    }
}

/// The disks one run of `tenants:check` measures, and how much work it may still do.
pub(crate) struct DiskScan {
    disks: Vec<String>,
    limit: u64,
    left: Duration,
}

impl DiskScan {
    /// # Errors
    ///
    /// Returns an error when a disk isn't configured or can't be opened, before any is read.
    pub(crate) fn new(names: Vec<String>, limit: u64, time: Duration) -> laravel::Result<Self> {
        let mut disks: Vec<String> = Vec::new();
        for name in names {
            // The framework's error can hold the disk's URL, so it isn't passed on.
            if laravel::storage::disk(&name).is_err() {
                return Err(laravel::Error::msg(format!(
                    "the disk `{name}` isn't configured, or its configuration is invalid"
                )));
            }
            if !disks.contains(&name) {
                disks.push(name);
            }
        }
        Ok(Self {
            disks,
            limit,
            left: time,
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.disks.is_empty()
    }

    /// The disks of a tenant that hasn't been measured.
    pub(crate) fn unmeasured(&self) -> Vec<DiskUsage> {
        self.disks
            .iter()
            .map(|name| DiskUsage::new(name, 0, 0, Some(DiskScanGap::NotChecked)))
            .collect()
    }

    /// Measures the current tenant's files on each disk.
    pub(crate) async fn measure(&mut self) -> Vec<DiskUsage> {
        let mut usage = Vec::new();
        for name in &self.disks {
            let started = Instant::now();
            let (files, bytes, gap) = match named(name) {
                Ok(disk) => disk.measure(self.limit, started + self.left).await,
                Err(_) => (0, 0, Some(DiskScanGap::Error)),
            };
            self.left = self.left.saturating_sub(started.elapsed());
            let read_through = matches!(
                laravel::config().filesystems.disks.get(name),
                Some(laravel::config::filesystems::DiskConfig::ReadThrough(_))
            );
            let gap = gap.or(read_through.then_some(DiskScanGap::ReadThrough));
            usage.push(DiskUsage::new(name, files, bytes, gap));
        }
        usage
    }
}

/// [`disk`] for a tenant whose primary key may not fit in a path, which `path` panics on.
fn named(name: &str) -> laravel::Result<Disk> {
    match scope::owner()? {
        scope::Owner::Tenant { .. } => disk(name),
        scope::Owner::Central => Err(laravel::Error::msg("no tenant to measure")),
    }
}

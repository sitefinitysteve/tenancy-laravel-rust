//! Choosing tenants in your own console commands.

use laravel::Result;
use laravel::console::clap;

use crate::tenancy::{Tenancy, is_key};
use crate::tenant::{Entry, Tenantable, find_fresh};

/// The `--tenant` and `--skip-tenant` options the `tenants:*` commands take, for a command of
/// your own:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
/// # impl Tenantable for Tenant {}
/// # struct WeeklyReport;
/// # impl WeeklyReport { async fn send() -> laravel::Result<()> { Ok(()) } }
/// use laravel::console::command;
/// use tenancy::console::Tenants;
///
/// /// Send each tenant's weekly report.
/// #[command("reports:send")]
/// pub async fn send(#[command(flatten)] tenants: Tenants) -> laravel::Result<()> {
///     for tenant in tenants.get::<Tenant>().await? {
///         tenant.run(async { WeeklyReport::send().await }).await?;
///     }
///
///     Ok(())
/// }
/// # fn main() {}
/// ```
///
/// `laravel reports:send` runs for every tenant, `--tenant acme --tenant globex` for those two,
/// and `--skip-tenant acme` for every tenant but `acme`.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct Tenants {
    /// Run for only this tenant. Repeat the option to name several.
    #[arg(long = "tenant", value_name = "KEY")]
    keys: Vec<String>,
    /// Leave out this tenant. Repeat the option to name several.
    #[arg(long = "skip-tenant", value_name = "KEY", conflicts_with = "keys")]
    skipped: Vec<String>,
}

/// The outcome of one selected tenant, in selection order.
#[derive(Debug)]
pub enum Outcome {
    Completed(String),
    Skipped(String),
    Failed(String, laravel::Error),
}

/// Results of a sequential tenant command.
#[derive(Debug)]
#[must_use]
pub struct Report {
    /// One result per selected tenant, in order.
    pub outcomes: Vec<Outcome>,
}

impl Report {
    /// Returns one if any tenant failed, zero otherwise.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        u8::from(
            self.outcomes
                .iter()
                .any(|outcome| matches!(outcome, Outcome::Failed(..))),
        )
    }
}

/// Scheduled work that skips tenants which cannot take ordinary requests.
#[must_use]
pub struct OpenTenants<'a>(&'a Tenants);

impl OpenTenants<'_> {
    /// Checks admission before opening a pool and again after waiting for it.
    pub async fn for_each<T: Tenantable, F: Future<Output = Result<()>> + Send>(
        &self,
        eligible: impl Fn(&T) -> bool,
        work: impl FnMut(T) -> F + Send,
    ) -> Result<Report> {
        self.0.sweep(true, eligible, work).await
    }
}

async fn open(tenancy: &Tenancy, selected: &Entry) -> Result<bool> {
    let current = (tenancy.catalog.fresh_by_id)(selected.id.clone())
        .await?
        .filter(|current| selected.same_target(current))
        .ok_or_else(|| laravel::Error::msg("the selected tenant changed or was deleted"))?;
    Ok(!current.down
        && !current.pending
        && !crate::lifecycle::is_closed(tenancy, &current).await?
        && crate::provisioning::is_ready(tenancy, &current).await?)
}

impl Tenants {
    /// Skip pending, down, held, retired and unready tenants during a sweep.
    /// An unavailable tenant selected explicitly is reported as skipped.
    pub fn only_open(&self) -> OpenTenants<'_> {
        OpenTenants(self)
    }

    /// Runs eligible tenants in selection order. Selection errors stop the command.
    /// Bind failures, callback errors and unwinding panics are recorded and work continues.
    /// Dropping the future cancels the sweep.
    pub async fn for_each<T: Tenantable, F: Future<Output = Result<()>> + Send>(
        &self,
        eligible: impl Fn(&T) -> bool,
        work: impl FnMut(T) -> F + Send,
    ) -> Result<Report> {
        self.sweep(false, eligible, work).await
    }

    async fn sweep<T: Tenantable, F: Future<Output = Result<()>> + Send>(
        &self,
        only_open: bool,
        eligible: impl Fn(&T) -> bool,
        mut work: impl FnMut(T) -> F + Send,
    ) -> Result<Report> {
        use futures_util::FutureExt as _;
        let tenancy = Tenancy::resolve().await;
        if tenancy.catalog.model != T::META.name {
            return Err(laravel::Error::msg(
                "for_each needs the registered tenant model",
            ));
        }
        let mut report = Vec::new();
        for entry in self.entries(&tenancy).await? {
            let result = async {
                if only_open && !open(&tenancy, &entry).await? {
                    return Ok(false);
                }
                let bound = tenancy.bound_checked(&entry).await?;
                let model = find_fresh::<T>(entry.key.clone())
                    .await?
                    .filter(|model| entry.same_target(&Entry::of(model)))
                    .ok_or_else(|| {
                        laravel::Error::msg("the selected tenant changed or was deleted")
                    })?;
                if !eligible(&model) || (only_open && !open(&tenancy, &entry).await?) {
                    return Ok(false);
                }
                crate::scope::enter(bound, async { work(model).await }).await?;
                Ok::<_, laravel::Error>(true)
            };
            report.push(
                match std::panic::AssertUnwindSafe(result).catch_unwind().await {
                    Ok(Ok(true)) => Outcome::Completed(entry.key),
                    Ok(Ok(false)) => Outcome::Skipped(entry.key),
                    Ok(Err(error)) => Outcome::Failed(entry.key, error),
                    Err(_) => {
                        Outcome::Failed(entry.key, laravel::Error::msg("tenant command panicked"))
                    }
                },
            );
        }
        Ok(Report { outcomes: report })
    }

    /// The tenants named with `--tenant`, or every tenant, less the ones named with
    /// `--skip-tenant`. Every tenant leaves out those that have been torn down; one named with
    /// `--tenant` is kept.
    ///
    /// # Errors
    ///
    /// Returns an error when a key names no tenant, or `T` isn't the model you gave
    /// `TenancyServiceProvider`.
    pub async fn get<T: Tenantable>(&self) -> Result<Vec<T>> {
        let tenancy = Tenancy::resolve().await;
        if tenancy.catalog.model != T::META.name {
            return Err(laravel::Error::msg(format!(
                "`{}` isn't your tenant model: `TenancyServiceProvider` was given `{}`",
                T::META.name,
                tenancy.catalog.model
            )));
        }

        let mut tenants = Vec::new();
        for entry in self.entries(&tenancy).await? {
            // A tenant deleted since it was listed is left out, as it would have been a moment
            // later.
            tenants.extend(find_fresh::<T>(entry.key).await?);
        }

        Ok(tenants)
    }

    /// Just the tenant `key`.
    pub(crate) fn only(key: String) -> Self {
        Self {
            keys: vec![key],
            skipped: Vec::new(),
        }
    }

    /// The tenants to run for, as the package's commands use them, read from the central
    /// database's writer: a deploy step must see a tenant saved a moment ago, which a replica
    /// that's behind would leave out.
    /// Whether the run is for every tenant, as when no `--tenant` is given, less any skipped,
    /// and whether `key` is one of those skipped.
    pub(crate) fn every_but(&self, key: &str) -> bool {
        self.keys.is_empty() && !self.skipped.iter().any(|skipped| skipped == key)
    }

    pub(crate) async fn entries(&self, tenancy: &Tenancy) -> Result<Vec<Entry>> {
        self.select(tenancy, false).await
    }

    // Operators still need to see closed tenants. Commands that act on them retain the
    // usual exclusion for implicit selections.
    pub(crate) async fn inventory(&self, tenancy: &Tenancy) -> Result<Vec<Entry>> {
        self.select(tenancy, true).await
    }

    async fn select(&self, tenancy: &Tenancy, include_closed: bool) -> Result<Vec<Entry>> {
        // A skipped key that names no tenant is refused. A typo would otherwise leave the tenant
        // it meant to protect in the run, which for `tenants:migrate-fresh` drops its database.
        // The tenants are skipped by the keys they were found with, since a database that
        // compares without case would find `acme` for `ACME`, which a comparison here wouldn't
        // match.
        let mut skipping = Vec::new();
        for key in &self.skipped {
            let found = if is_key(key) {
                (tenancy.catalog.keyed)(key.clone())
                    .await?
                    .into_iter()
                    .next()
            } else {
                None
            };
            let Some(tenant) = found else {
                return Err(laravel::abort_with(
                    404,
                    format!("there's no tenant `{key}` to skip"),
                ));
            };
            skipping.push(tenant.key);
        }

        let mut tenants: Vec<Entry> = Vec::new();
        if self.keys.is_empty() {
            tenants = (tenancy.catalog.all)().await?;
            // A torn-down tenant's row may be kept, but it's closed for good: a run for every
            // tenant leaves it out, as it has nothing to migrate or run. One named with
            // `--tenant` is kept, and refused where it would run.
            if !include_closed && crate::lifecycle::turned_on(tenancy) {
                let closed = crate::lifecycle::closed_ids().await?;
                let ids = crate::scope::IdIndex::recorded(
                    closed.iter().map(|row| row.tenant_id.as_str()),
                );
                tenants.retain(|tenant| ids.first(&tenant.id, tenant.ulid).is_none());
            }
        }
        for key in &self.keys {
            if tenants.iter().any(|tenant| tenant.key == *key) {
                continue;
            }
            let tenant = (tenancy.catalog.keyed)(key.clone())
                .await?
                .into_iter()
                .next()
                .ok_or_else(|| laravel::abort_with(404, format!("there's no tenant `{key}`")))?;
            // Two spellings of one key, such as `1` and `01` for a numeric one, find one tenant,
            // which runs once.
            if tenants.iter().any(|found| found.id == tenant.id) {
                continue;
            }
            tenants.push(tenant);
        }
        tenants.retain(|tenant| !skipping.contains(&tenant.key));

        Ok(tenants)
    }
}

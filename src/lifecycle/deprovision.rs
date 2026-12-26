//! Resumable teardown: one engine behind [`TenantOperations::deprovision`] and `tenants:prune`.
//!
//! A claim, committed with the operation's record, closes the tenant to new work for good. The
//! cleanup after it resumes from the record's stage when a process stops partway, and the last
//! step, deleting or keeping the tenant's row, commits with the
//! [`TenantDeprovisioned`](crate::events::TenantDeprovisioned) event it announces.
//!
//! [`TenantOperations::deprovision`]: crate::TenantOperations::deprovision

use std::pin::Pin;
use std::sync::{Mutex, PoisonError};

use laravel::Result;
use laravel::db::{self, Values, col, values};
use laravel::time::Timestamp;

use super::{DEPROVISIONS, Fact, Kind, Source};
use crate::framework;
use crate::scope;
use crate::tenancy::{Isolation, Tenancy};
use crate::tenant::{Entry, Tenantable};

type Boxed<T> = Pin<Box<dyn std::future::Future<Output = Result<T>> + Send>>;

/// How long a worker holds an operation before another may take it over, at the least.
const LEASE: i64 = 120;

/// How many operations, and due tenants, one `tenants:prune` takes up.
pub(crate) const PAGE: u64 = 100;

/// A sign that the target was seen to be the tenant's own while it was there, which lets a
/// retry finish the cleanup of its accounts after the database itself is gone.
const OWNED: i64 = 1;
/// A sign that this operation's own drop removed the target.
const DROPPED: i64 = 2;
/// A sign that the target itself is gone, recorded the moment it was dropped, before the
/// accounts beside it: one found under its name on a retry was made since, and isn't dropped.
const GONE: i64 = 4;
/// Every sign the package writes.
const KNOWN: i64 = OWNED | DROPPED | GONE;

/// Where a teardown stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Status {
    /// Administratively closed. Only the hold handle can resume or finalize it.
    Held,
    /// Claimed: the tenant is closed, and its cleanup hasn't started.
    Pending,
    /// A worker holds it now.
    Running,
    /// The last attempt failed. `tenants:prune` takes it up again.
    Failed,
    /// The tenant's data is gone, and its row was deleted or kept closed.
    Completed,
}

impl Status {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Held => "held",
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Failed => "failed",
            Self::Completed => "completed",
        }
    }

    fn parse(status: &str) -> Option<Self> {
        match status {
            "held" => Some(Self::Held),
            "pending" => Some(Self::Pending),
            "running" => Some(Self::Running),
            "failed" => Some(Self::Failed),
            "completed" => Some(Self::Completed),
            _ => None,
        }
    }
}

/// The next unfinished step of a teardown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Waiting for this process's work as the tenant to end.
    Drain,
    /// Dropping the database or schema, and its accounts.
    Drop,
    /// Deleting or keeping the row, and recording the completion event.
    Finalize,
    Done,
}

impl Stage {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Drain => "drain",
            Self::Drop => "drop",
            Self::Finalize => "finalize",
            Self::Done => "done",
        }
    }

    fn parse(stage: &str) -> Option<Self> {
        match stage {
            "drain" => Some(Self::Drain),
            "drop" => Some(Self::Drop),
            "finalize" => Some(Self::Finalize),
            "done" => Some(Self::Done),
            _ => None,
        }
    }
}

/// What a teardown does with the tenant's row once its data is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Intent {
    /// Keeps it, closed for good, for billing or audit: `tenant.deprovision()`.
    Retain,
    /// Deletes it through the model: `tenants:prune`, once a tenant's closing time has come.
    Delete,
}

impl Intent {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Retain => "retain",
            Self::Delete => "delete",
        }
    }

    fn parse(intent: &str) -> Option<Self> {
        match intent {
            "retain" => Some(Self::Retain),
            "delete" => Some(Self::Delete),
            _ => None,
        }
    }

    const fn source(self) -> Source {
        match self {
            Self::Retain => Source::Explicit,
            Self::Delete => Source::Prune,
        }
    }
}

/// A tenant's teardown, as it stood when it was read. Read it again with
/// [`deprovisioning`](crate::TenantOperations::deprovisioning) to see where it stands now.
#[derive(Debug, Clone)]
pub struct Deprovisioning {
    record: Record,
}

impl Deprovisioning {
    /// Whether this is the teardown of `tenant`, by its exact primary key, or for a ULID in any
    /// case: a lookup that finds a ULID in either case can find a sibling's teardown.
    pub(crate) fn is_of(&self, tenant: &Entry) -> bool {
        scope::same_id(&self.record.tenant_id, &tenant.id, tenant.ulid)
    }

    /// The teardown's ID, which stays the same through every retry. `TenantDeprovisioned`'s
    /// `id()` is this ID too.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.record.id
    }

    /// Where the teardown stood when it was read.
    #[must_use]
    pub fn status(&self) -> Status {
        self.record.status
    }

    /// Whether the tenant's data is gone, and its row was deleted or kept closed.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.record.status == Status::Completed
    }

    /// Takes the teardown up again, as `tenants:prune` would: `true` when this call took it up
    /// and finished it, `false` when it's complete already or another worker holds it now.
    ///
    /// # Errors
    ///
    /// Returns an error when it's called in a tenant's work or a central transaction, and when the
    /// attempt fails. The teardown stays where it got to, and is tried again.
    pub async fn retry(&self) -> Result<bool> {
        let tenancy = Tenancy::resolve().await;
        if !turned_on(&tenancy) {
            return Err(not_turned_on("retry"));
        }
        refuse_unless_central("retry")?;
        refuse_in_central_transaction("retry")?;
        super::require_now(&tenancy, super::Needs::of(&tenancy)).await?;

        match Box::pin(run(&tenancy, &self.record.id)).await? {
            Ran::Completed(after) => {
                after.into_result()?;
                Ok(true)
            }
            Ran::Busy | Ran::AlreadyComplete => Ok(false),
        }
    }
}

/// A durable administrative hold. Dropping the handle leaves the tenant closed.
#[derive(Debug)]
#[must_use]
pub struct Hold(Record);

fn require_coordination(tenancy: &Tenancy) -> Result<()> {
    refuse_unless_central("hold")?;
    refuse_in_central_transaction("hold")?;
    if !turned_on(tenancy) || tenancy.migration_locks.is_none() {
        return Err(laravel::Error::msg(
            "holds require deprovisioning and coordinate_migrations on every process",
        ));
    }
    Ok(())
}

pub(crate) async fn hold(tenant: Entry, reason: &str) -> Result<Hold> {
    let tenancy = Tenancy::resolve().await;
    require_coordination(&tenancy)?;
    if !valid_reason(reason) {
        return Err(laravel::Error::msg(
            "use a short lowercase hold code with letters, digits and hyphens",
        ));
    }
    super::require_now(&tenancy, super::Needs::of(&tenancy)).await?;
    let _guard = tenancy.coordinate(&tenant, false).await?;
    if !crate::provisioning::is_ready(&tenancy, &tenant).await? {
        return Err(laravel::Error::msg("only a ready tenant can be held"));
    }
    let Claimed::Operation(operation) =
        claim_with(&tenancy, &tenant, Intent::Retain, None, Some(reason)).await?
    else {
        return Err(laravel::Error::msg(
            "the tenant changed before it could be held",
        ));
    };
    if operation.status() != Status::Held || !operation.is_of(&tenant) {
        return Err(laravel::Error::msg("a teardown has already started"));
    }
    subject(&tenancy, &operation.record).await?;
    Ok(Hold(operation.record))
}

pub(crate) fn valid_reason(code: &str) -> bool {
    (1..=32).contains(&code.len())
        && code
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

impl Hold {
    // Verify the exact operation again under the migration lock. A handle issued before a
    // resume must never act on a later hold, even for the same tenant.
    async fn acquire(&self, tenancy: &Tenancy) -> Result<(Entry, crate::database::MigrationLock)> {
        require_coordination(tenancy)?;
        let tenant = subject(tenancy, &self.0).await?;
        let guard = tenancy
            .coordinate(&tenant, false)
            .await?
            .ok_or_else(|| laravel::Error::msg("missing migration lock"))?;
        let current = read_by_id(&self.0.id)
            .await?
            .filter(|record| {
                record.status == Status::Held
                    && record.stage == Stage::Drain
                    && record.progress == 0
                    && record.tenant_id == self.0.tenant_id
                    && record.location == self.0.location
                    && record.intent == Intent::Retain
            })
            .ok_or_else(|| laravel::Error::msg("the hold is no longer current"))?;
        let tenant = subject(tenancy, &current).await?;
        Ok((tenant, guard))
    }

    pub(crate) async fn verify(&self, tenancy: &Tenancy, tenant: &Entry) -> Result<()> {
        let current = read_by_id(&self.0.id)
            .await?
            .filter(|record| record.status == Status::Held && record.tenant_id == self.0.tenant_id)
            .ok_or_else(|| laravel::Error::msg("the export hold is no longer current"))?;
        if !tenant.same_target(&subject(tenancy, &current).await?) {
            return Err(laravel::Error::msg("the held tenant changed"));
        }
        Ok(())
    }

    /// Drains this process's existing pools and runs an export under the hold.
    /// Finish all export work before returning. Other processes must drain separately.
    pub async fn export<T, F: Future<Output = Result<T>>>(
        &self,
        work: impl FnOnce() -> F,
    ) -> Result<T> {
        let tenancy = Tenancy::resolve().await;
        let (tenant, _guard) = self.acquire(&tenancy).await?;
        tenancy.release_all(&tenant).await?;
        let tenant = subject(&tenancy, &self.0).await?;
        tenancy.confirm(&tenant, &self.0.target, None).await?;
        let bound = tenancy.bound_for_export(&tenant, self).await?;
        // Pool acquisition may wait. Recheck the operation and the tenant after the wait.
        self.verify(&tenancy, &tenant).await?;
        scope::enter(bound, async move { work().await }).await
    }

    /// Reopens this tenant only if its original storage is still present and owned.
    pub async fn resume(self) -> Result<()> {
        self.transition(false).await
    }

    /// Permanently closes the tenant and takes up the normal resumable teardown.
    pub async fn finalize(self) -> Result<Deprovisioning> {
        self.transition(true).await?;
        let tenancy = Tenancy::resolve().await;
        if let Ran::Completed(after) = Box::pin(run(&tenancy, &self.0.id)).await? {
            after.into_result()?;
        }
        let record = read_by_id(&self.0.id)
            .await?
            .ok_or_else(|| laravel::Error::msg("missing teardown"))?;
        Ok(Deprovisioning { record })
    }

    async fn transition(&self, finalize: bool) -> Result<()> {
        let tenancy = Tenancy::resolve().await;
        let (tenant, _guard) = self.acquire(&tenancy).await?;
        if !finalize {
            if !tenancy.target_exists(&tenant).await?
                || !crate::provisioning::is_ready(&tenancy, &tenant).await?
            {
                return Err(laravel::Error::msg("the held tenant has no ready storage"));
            }
            tenancy.confirm(&tenant, &self.0.target, None).await?;
        }
        scope::central(async {
            db::transaction(async |_| {
                let found = (tenancy.catalog.locked_by_id)(tenant.id.clone()).await?
                    .filter(|found| tenant.same_target(found) && !found.pending)
                    .ok_or_else(|| laravel::Error::msg("the held tenant changed"))?;
                let operation = db::table(DEPROVISIONS)
                    .filter(col("id").eq(self.0.id.as_str()))
                    .filter(col("status").eq(Status::Held.as_str()));
                let changed = if finalize {
                    (tenancy.catalog.teardown.clear_closing)(found).await?;
                    operation.update(values! { status: Status::Pending.as_str(), failure: None::<String>, updated_at: database_now().await? }).await?
                } else { operation.delete().await? };
                if changed != 1 {
                    return Err(laravel::Error::msg("the hold is no longer current"));
                }
                Ok(())
            }).await
        }).await?;
        tenancy.forget_lookups_of(&tenant.id);
        Ok(())
    }
}

/// A teardown's record.
#[derive(Debug, Clone)]
struct Record {
    id: String,
    tenant_id: String,
    tenant_key: String,
    isolation: String,
    target: String,
    location: String,
    account_mode: Option<String>,
    account: Option<String>,
    progress: i64,
    intent: Intent,
    status: Status,
    stage: Stage,
    lease_token: Option<String>,
    lease_until: Option<i64>,
}

impl Record {
    fn read(row: &db::Row) -> Result<Self> {
        let damaged = |what: &str| {
            laravel::Error::msg(format!(
                "a tenant's teardown record has {what}, so it can't be taken up: put it right by \
                 hand in `{DEPROVISIONS}`"
            ))
        };
        let progress: i64 = row.try_get("progress")?;
        let status: String = row.try_get("status")?;
        let stage: String = row.try_get("stage")?;
        let intent: String = row.try_get("intent")?;
        let record = Self {
            id: row.try_get("id")?,
            tenant_id: row.try_get("tenant_id")?,
            tenant_key: row.try_get("tenant_key")?,
            isolation: row.try_get("isolation")?,
            target: row.try_get("target")?,
            location: row.try_get("location")?,
            account_mode: row.try_get("account_mode")?,
            account: row.try_get("account")?,
            progress,
            intent: Intent::parse(&intent).ok_or_else(|| damaged("an intent it doesn't know"))?,
            status: Status::parse(&status).ok_or_else(|| damaged("a status it doesn't know"))?,
            stage: Stage::parse(&stage).ok_or_else(|| damaged("a stage it doesn't know"))?,
            lease_token: row.try_get("lease_token")?,
            lease_until: row.try_get("lease_until")?,
        };
        if progress & !KNOWN != 0 || progress < 0 {
            return Err(damaged("progress it doesn't know"));
        }
        // Only a finished teardown is done, and a finished one is done.
        if (record.status == Status::Completed) != (record.stage == Stage::Done) {
            return Err(damaged("a status and a stage that don't go together"));
        }

        Ok(record)
    }
}

/// The application's model, behind functions that don't name it.
#[derive(Clone, Copy)]
pub(crate) struct Teardown {
    /// Whether the tenant, locked by the current transaction, is due to close at the time given:
    /// `false` without a closing column.
    still_due: fn(Entry, Timestamp, Timestamp) -> Boxed<bool>,
    /// Clears when the tenant, locked by the current transaction, closes.
    pub(crate) clear_closing: fn(Entry) -> Boxed<()>,
    /// Deletes the tenant, locked by the current transaction, through its model, so its
    /// `deleting` hook runs and `Deleted` is dispatched once the transaction commits.
    delete: fn(Entry) -> Boxed<bool>,
}

impl Teardown {
    pub(crate) fn of<T: Tenantable>() -> Self {
        Self {
            still_due: |tenant, at, now| Box::pin(still_due::<T>(tenant, at, now)),
            clear_closing: |tenant| Box::pin(clear_closing::<T>(tenant)),
            delete: |tenant| Box::pin(delete::<T>(tenant)),
        }
    }
}

async fn locked<T: Tenantable>(tenant: &Entry) -> Result<Option<T>> {
    let Some(key) = crate::sync::parse_key::<T::Key>(&tenant.id) else {
        return Ok(None);
    };
    let found = scope::central(framework::find_locked::<T>(key)).await?;

    Ok(found.filter(|found| tenant.same_target(&Entry::of(found))))
}

/// Whether `tenant` still closes at `at`, the time it was listed with, and that has come: one
/// reopened, or closed again at another time since, is left for the next run to look at.
async fn still_due<T: Tenantable>(tenant: Entry, at: Timestamp, now: Timestamp) -> Result<bool> {
    let Some(column) = crate::closing::column::<T>().await else {
        return Ok(false);
    };
    let Some(found) = locked::<T>(&tenant).await? else {
        return Ok(false);
    };

    Ok((*framework::value_of(column, &found)).is_some_and(|closes| closes == at && at <= now))
}

async fn clear_closing<T: Tenantable>(tenant: Entry) -> Result<()> {
    let Some(column) = crate::closing::column::<T>().await else {
        return Ok(());
    };
    let Some(found) = locked::<T>(&tenant).await? else {
        return Ok(());
    };
    scope::central(async {
        db::table(T::META.table)
            .filter(framework::is_row_of(&found))
            .update(Values::new().set(column.name(), None::<Timestamp>))
            .await
    })
    .await?;

    Ok(())
}

async fn delete<T: Tenantable>(tenant: Entry) -> Result<bool> {
    let Some(found) = locked::<T>(&tenant).await? else {
        return Ok(false);
    };
    scope::central(framework::delete(found)).await?;

    Ok(true)
}

/// Whether teardown is turned on: by `.deprovisioning()` or `.closing_tenants(..)`.
pub(crate) fn turned_on(tenancy: &Tenancy) -> bool {
    tenancy.catalog.deprovisioning || tenancy.catalog.closing.is_some()
}

fn not_turned_on(method: &str) -> laravel::Error {
    laravel::Error::msg(format!(
        "add `.deprovisioning()` or `.closing_tenants(..)` to `TenancyServiceProvider` to use \
         `{method}`"
    ))
}

/// Refuses a teardown started from a tenant's work, or from a central transaction: the claim
/// commits on its own, and nothing it drops can be rolled back.
fn refuse_unless_central(method: &str) -> Result<()> {
    if scope::in_tenant_work()? {
        return Err(laravel::Error::msg(format!(
            "`{method}` runs centrally: call it from central work, such as a central request, a \
             job that isn't `TenantAware` dispatched from central work, or a command. \
             `tenancy::central` inside a tenant's work doesn't count, and neither does a job \
             that carries the tenant whose work dispatched it"
        )));
    }

    Ok(())
}

fn refuse_in_central_transaction(method: &str) -> Result<()> {
    if db::connection(&scope::central_connection())?.in_transaction() {
        return Err(laravel::Error::msg(format!(
            "`{method}` can't run inside a central transaction: its claim commits on its own, and \
             nothing it drops can be rolled back. Call it after the transaction commits"
        )));
    }

    Ok(())
}

/// The central database's clock, in seconds: every process judges a lease by the same clock.
async fn database_now() -> Result<i64> {
    let connection = db::connection(&scope::central_connection())?;
    let sql = match connection.driver() {
        db::Driver::Sqlite => "SELECT CAST(strftime('%s', 'now') AS INTEGER) AS now",
        db::Driver::Postgres => "SELECT CAST(extract(epoch FROM now()) AS BIGINT) AS now",
        _ => "SELECT CAST(unix_timestamp() AS SIGNED) AS now",
    };
    let rows = scope::central(async {
        db::connection(&scope::central_connection())?
            .query(sql)
            .use_write_connection()
            .select()
            .await
    })
    .await?;
    let row = rows
        .first()
        .ok_or_else(|| laravel::Error::msg("the central database didn't say what time it is"))?;

    row.try_get::<i64>("now")
}

/// The lease a worker takes: long enough to outlast the longest wait for work to end.
fn lease(tenancy: &Tenancy) -> i64 {
    let wait = i64::try_from(std::time::Duration::from(tenancy.config.drop_wait).as_secs())
        .unwrap_or(i64::MAX);

    LEASE.max(wait.saturating_add(30))
}

/// The teardown of the tenant with the primary key `id`, read from the central database's
/// writer, or in the caller's central transaction with a shared lock, as committed now.
pub(crate) async fn find_for(id: &str) -> Result<Option<Deprovisioning>> {
    let tenancy = Tenancy::resolve().await;

    Ok(read_for(&tenancy, id, Lock::Shared)
        .await?
        .map(|record| Deprovisioning { record }))
}

/// How a read inside the caller's central transaction locks the record it finds.
#[derive(Clone, Copy)]
enum Lock {
    Shared,
    Update,
}

/// The teardown recorded for `id`, as it's committed now: from the central writer, or inside the
/// caller's central transaction with a locking read, which sees what's committed now even under
/// MySQL's repeatable read. Inside a PostgreSQL transaction that reads from a snapshot, at
/// repeatable read or serializable, even a locking read leaves out a teardown claimed since the
/// snapshot was taken, so there it's read on a connection of its own.
async fn read_for(tenancy: &Tenancy, id: &str, lock: Lock) -> Result<Option<Record>> {
    if in_snapshot(tenancy).await? {
        return read_outside(tenancy, id).await;
    }
    let spellings = spellings(id);
    let rows = Box::pin(scope::central_read(async move {
        let in_transaction = db::in_transaction()?;
        let query = db::table(DEPROVISIONS).filter(col("tenant_id").is_in(spellings));
        let query = match (in_transaction, lock) {
            (false, _) => query,
            (true, Lock::Shared) => query.shared_lock(),
            (true, Lock::Update) => query.lock_for_update(),
        };
        query.into_query().use_write_connection().select().await
    }))
    .await??;

    matching(&rows, id)
}

/// The ways the primary key `id` may be recorded: a ULID in either case, since a job queued
/// before Laravel Rust 0.4 carries one in uppercase, and a record holds it in lowercase. The
/// record found is then matched with [`scope::same_id`].
fn spellings(id: &str) -> Vec<String> {
    if scope::is_ulid(id) {
        vec![
            id.to_ascii_lowercase(),
            id.to_ascii_uppercase(),
            id.to_owned(),
        ]
    } else {
        vec![id.to_owned()]
    }
}

/// Whether the caller is inside a central transaction that reads from a snapshot: PostgreSQL's
/// at repeatable read or serializable, or SQLite's on a read-only connection, where Laravel
/// starts it with a plain `BEGIN` that keeps the snapshot of its first read. A writable SQLite
/// connection starts with `BEGIN IMMEDIATE`, which holds the write lock, so no teardown commits
/// meanwhile.
async fn in_snapshot(tenancy: &Tenancy) -> Result<bool> {
    let read_only = tenancy.central_is_read_only_sqlite();
    Box::pin(scope::central_read(async move {
        let connection = db::manager().default_connection()?;
        if !connection.in_transaction() {
            return Ok::<_, laravel::Error>(false);
        }
        match connection.driver() {
            db::Driver::Sqlite => Ok(read_only),
            db::Driver::Postgres => {
                let level: Option<String> = connection
                    .query("SELECT current_setting('transaction_isolation')")
                    .scalar()
                    .await?;

                Ok(level.as_deref() != Some("read committed"))
            }
            _ => Ok(false),
        }
    }))
    .await?
}

/// The teardown recorded for `id`, read from the central writer outside the caller's
/// transaction, on another of the central connection's pooled connections.
async fn read_outside(tenancy: &Tenancy, id: &str) -> Result<Option<Record>> {
    let rows = db::connection(&tenancy.central.0)?
        .outside_transaction()
        .table(DEPROVISIONS)
        .filter(col("tenant_id").is_in(spellings(id)))
        .into_query()
        .use_write_connection()
        .select()
        .await?;

    matching(&rows, id)
}

/// Of the records found for the spellings of `id`, the one recorded with `id` exactly, or else
/// any of them: two tenants whose ULIDs differ only in case each find their own, and one with no
/// record of its own exactly is still taken for closed by one in another case.
fn matching(rows: &[db::Row], id: &str) -> Result<Option<Record>> {
    let records = rows.iter().map(Record::read).collect::<Result<Vec<_>>>()?;
    let exact = records.iter().position(|record| record.tenant_id == id);

    Ok(match exact {
        Some(at) => records.into_iter().nth(at),
        None => records.into_iter().next(),
    })
}

async fn read_by_id(id: &str) -> Result<Option<Record>> {
    let rows = scope::central(async {
        db::table(DEPROVISIONS)
            .filter(col("id").eq(id))
            .into_query()
            .use_write_connection()
            .select()
            .await
    })
    .await?;
    let found = first(&rows)?;

    // Compared exactly: a collation that ignores case or trailing spaces finds no other record.
    Ok(found.filter(|record| record.id == id))
}

fn first(rows: &[db::Row]) -> Result<Option<Record>> {
    rows.first().map(Record::read).transpose()
}

/// Refuses new work as a tenant that has a teardown, in any state: a claim closes the tenant
/// for good. Read from the central database's writer every time, in the caller's central
/// transaction when there is one, so nothing remembered lets a closed tenant in.
///
/// # Errors
///
/// Returns a `404` for a tenant with a teardown, and an error when the record can't be read.
pub(crate) async fn admit(tenancy: &Tenancy, tenant: &Entry) -> Result<()> {
    if !turned_on(tenancy) {
        return Ok(());
    }
    let found = read_for(tenancy, &tenant.id, Lock::Shared)
        .await
        .map_err(|error| {
            error.context(format!(
                "whether the tenant `{}` is being torn down couldn't be read, so it can't run: run \
             your central migrations, which need `tenancy::lifecycle::tables!();`",
                tenant.key
            ))
        })?;
    if found.is_some_and(|record| scope::same_id(&record.tenant_id, &tenant.id, tenant.ulid)) {
        return Err(laravel::Error::from(crate::http::TenantNotFound));
    }

    Ok(())
}

/// Whether the tenant has a teardown, in any state, read inside the caller's central transaction
/// with a lock, as committed now. `false` when teardown isn't turned on.
pub(crate) async fn deprovisioning_of(tenancy: &Tenancy, tenant: &Entry) -> Result<bool> {
    if !turned_on(tenancy) {
        return Ok(false);
    }
    let found = read_for(tenancy, &tenant.id, Lock::Update).await?;

    Ok(found.is_some_and(|record| scope::same_id(&record.tenant_id, &tenant.id, tenant.ulid)))
}

/// Refuses a workflow run started for the tenant `key`, whose primary key is `id`, once it has a
/// teardown: the run's steps would find it closed, and its start would outlive it.
pub(crate) async fn admit_owner(key: &str, id: &str) -> Result<()> {
    let tenancy = Tenancy::resolve().await;
    if !turned_on(&tenancy) {
        return Ok(());
    }
    let found = read_for(&tenancy, id, Lock::Shared).await?;
    // Compared as a ULID when both are one: refusing a start too many is the safe way to be wrong.
    if found.is_some_and(|record| scope::same_id(&record.tenant_id, id, true)) {
        return Err(laravel::Error::msg(format!(
            "a workflow can't start for the tenant `{key}`: it's being torn down, or was"
        )));
    }

    Ok(())
}

/// Refuses `what` for a tenant with a teardown, in any state: once claimed, a tenant's primary
/// key is closed for good, and nothing builds, provisions, renames or adopts it again. Read from
/// the central writer, inside the caller's central transaction with a lock when there is one.
pub(crate) async fn refuse_retired(tenancy: &Tenancy, tenant: &Entry, what: &str) -> Result<()> {
    if is_closed(tenancy, tenant).await? {
        return Err(retired(tenant, what));
    }

    Ok(())
}

/// Whether the tenant has a teardown, in any state, read as [`refuse_retired`] reads it.
pub(crate) async fn is_closed(tenancy: &Tenancy, tenant: &Entry) -> Result<bool> {
    if !turned_on(tenancy) {
        return Ok(false);
    }
    let found = read_for(tenancy, &tenant.id, Lock::Shared).await?;

    Ok(found.is_some_and(|record| scope::same_id(&record.tenant_id, &tenant.id, tenant.ulid)))
}

/// [`refuse_retired`] inside a central transaction that has locked the tenant's row, with a
/// locking read, which sees what's committed now even under MySQL's repeatable read.
pub(crate) async fn refuse_retired_locked(
    tenancy: &Tenancy,
    tenant: &Entry,
    what: &str,
) -> Result<()> {
    if deprovisioning_of(tenancy, tenant).await? {
        return Err(retired(tenant, what));
    }

    Ok(())
}

fn retired(tenant: &Entry, what: &str) -> laravel::Error {
    laravel::Error::msg(format!(
        "the tenant `{}` can't {what}: it's being torn down, or was, and its primary key is \
         closed for good",
        tenant.key
    ))
}

/// How many times a claim is tried when the database ends it to break a deadlock.
const CLAIM_ATTEMPTS: u32 = 5;

/// What a claim found.
pub(crate) enum Claimed {
    /// The teardown this claim recorded, or the one the tenant had already.
    Operation(Box<Deprovisioning>),
    /// Not due any more: reopened, or moved to a later time.
    NotDue,
    /// The tenant isn't the one listed any more: deleted, renamed or moved.
    Gone,
}

/// Claims the teardown of `tenant`, or finds the one it has. A scheduled claim passes `due`: the
/// closing time the tenant was listed with, which it must still have, and the time now.
pub(crate) async fn claim(
    tenancy: &Tenancy,
    tenant: &Entry,
    intent: Intent,
    due: Option<(Timestamp, Timestamp)>,
) -> Result<Claimed> {
    claim_with(tenancy, tenant, intent, due, None).await
}

async fn claim_with(
    tenancy: &Tenancy,
    tenant: &Entry,
    intent: Intent,
    due: Option<(Timestamp, Timestamp)>,
    reason: Option<&str>,
) -> Result<Claimed> {
    if let Some(record) = read_for(tenancy, &tenant.id, Lock::Shared).await?
        && scope::same_id(&record.tenant_id, &tenant.id, tenant.ulid)
    {
        return Ok(Claimed::Operation(Box::new(Deprovisioning { record })));
    }
    // Neither retired nor closed: a pending tenant could be handed to a sign-up meanwhile.
    if tenant.pending {
        return Err(pending_refused(tenant));
    }
    Tenancy::refuse_long_id(tenant, "be torn down")?;
    // A provisioning whose run is gone is recorded as stopped first, outside the claim, so the
    // claim can see it's over.
    crate::provisioning::refuse_drop(tenancy, tenant).await?;
    let database = tenancy.database(tenant)?;
    let isolation = tenancy.isolation_of(tenant)?;
    let location = tenancy.location(tenant)?;
    let (account_mode, account) = account_of(tenancy, tenant, &database)?;
    let id = laravel::str::ulid().to_string();
    let teardown = tenancy.catalog.teardown;
    let central = db::connection(&tenancy.central.0)?;

    // On MySQL, the check for an existing record below locks the gap where a new one would go,
    // so two tenants' claims made at once can deadlock. The claim is all database work, so it's
    // tried again, as Laravel tries a deadlocked transaction again. Inside a caller's transaction
    // Laravel doesn't try again, and the error reaches the caller.
    let claimed = Box::pin(scope::central(async {
        central
            .transaction_with_attempts(CLAIM_ATTEMPTS, async |_| {
                // The tenant's row first, which `close_at`, `reopen` and `tenant.provision()`
                // lock too, so each of them comes wholly before or after the claim.
                let Some(found) = (tenancy.catalog.locked_by_id)(tenant.id.clone()).await? else {
                    return Ok(Claimed::Gone);
                };
                if !tenant.same_target(&found) {
                    return Ok(Claimed::Gone);
                }
                if found.pending {
                    return Err(pending_refused(tenant));
                }
                let existing = db::table(DEPROVISIONS)
                    .filter(col("tenant_id").eq(tenant.id.as_str()))
                    .lock_for_update()
                    .into_query()
                    .select()
                    .await?;
                if let Some(record) = first(&existing)? {
                    // Only this tenant's own: a primary key the database compares loosely, as
                    // with trailing spaces, could find another's.
                    if !scope::same_id(&record.tenant_id, &found.id, found.ulid) {
                        return Err(laravel::Error::msg(format!(
                            "the tenant `{}` has a primary key the teardown records can't tell \
                             from another tenant's, so it can't be torn down",
                            tenant.key
                        )));
                    }
                    return Ok(Claimed::Operation(Box::new(Deprovisioning { record })));
                }
                if let Some((at, now)) = due
                    && !(teardown.still_due)(found.clone(), at, now).await?
                {
                    return Ok(Claimed::NotDue);
                }
                crate::provisioning::refuse_drop_locked(tenancy, &found).await?;
                let now = database_now().await?;
                db::table(DEPROVISIONS)
                    .insert(values! {
                        id: id.as_str(),
                        tenant_id: found.id.as_str(),
                        tenant_key: found.key.as_str(),
                        isolation: isolation.as_str(),
                        target: database.as_str(),
                        location: location.as_str(),
                        account_mode: account_mode,
                        account: account.as_deref(),
                        progress: 0_i64,
                        intent: intent.as_str(),
                        due_at: due.map(|(at, _)| at.as_second()),
                        stage: Stage::Drain.as_str(),
                        status: if reason.is_some() { Status::Held } else { Status::Pending }.as_str(),
                        lease_token: None::<String>,
                        lease_until: None::<i64>,
                        failure: reason,
                        created_at: now,
                        updated_at: now,
                    })
                    .await?;
                // A retired tenant never closes later: its row is kept.
                if intent == Intent::Retain && reason.is_none() {
                    (teardown.clear_closing)(found.clone()).await?;
                }
                let record = first(
                    &db::table(DEPROVISIONS)
                        .filter(col("id").eq(id.as_str()))
                        .into_query()
                        .select()
                        .await?,
                )?
                .ok_or_else(|| laravel::Error::msg("a teardown's record wasn't saved"))?;

                Ok(Claimed::Operation(Box::new(Deprovisioning { record })))
            })
            .await
    }))
    .await?;
    // Looked up again by the next request or job, which the claim refuses. Its pools stay open
    // for the teardown to wait on what's still running in them.
    tenancy.forget_lookups(&tenant.key);
    tenancy.forget_lookups_of(&tenant.id);

    Ok(claimed)
}

fn pending_refused(tenant: &Entry) -> laravel::Error {
    laravel::Error::msg(format!(
        "the tenant `{}` is a pending tenant: `tenants:pending-clear` removes those",
        tenant.key
    ))
}

/// The kind of account the tenant has of its own, and its name.
fn account_of(
    tenancy: &Tenancy,
    tenant: &Entry,
    database: &str,
) -> Result<(Option<&'static str>, Option<String>)> {
    match tenancy.isolation_of(tenant)? {
        Isolation::Schema if tenancy.config.schema_roles => {
            Ok((Some("schema-role"), Some(database.to_owned())))
        }
        Isolation::Database => {
            let server = tenancy.server_url(tenant)?;
            match tenancy.database_user(server, database, &tenant.id)? {
                Some((user, _)) if server.starts_with("postgres") => {
                    Ok((Some("postgres-role"), Some(user)))
                }
                Some((user, _)) => Ok((Some("mysql-user"), Some(user))),
                None => Ok((None, None)),
            }
        }
        _ => Ok((None, None)),
    }
}

/// What a teardown left to report once it completed: the errors of listeners that ran after the
/// work was done, which don't undo it.
#[derive(Debug, Default)]
pub(crate) struct After {
    /// The tenant's row was deleted, not kept.
    pub deleted_row: bool,
    pub dropped: Option<laravel::Error>,
    pub deleted: Option<laravel::Error>,
}

impl After {
    fn into_result(self) -> Result<()> {
        if let Some(error) = self.dropped {
            return Err(error
                .context("the tenant was torn down, but a listener of `DatabaseDropped` failed"));
        }
        if let Some(error) = self.deleted {
            return Err(
                error.context("the tenant was torn down, but a listener of its deletion failed")
            );
        }

        Ok(())
    }
}

/// What taking a teardown up did.
pub(crate) enum Ran {
    Completed(After),
    /// Another worker holds it now.
    Busy,
    AlreadyComplete,
}

/// The worker's hold on a teardown.
struct Held {
    id: String,
    token: String,
    until: i64,
    record: Record,
}

impl Held {
    /// Moves the teardown on, while this worker still holds it: to `stage`, with the signs in
    /// `progress` added. Renews the hold.
    async fn advance(&mut self, tenancy: &Tenancy, stage: Stage, progress: i64) -> Result<()> {
        self.hold(tenancy, Some((stage, self.record.progress | progress)))
            .await
    }

    /// Renews the hold, while this worker still holds it, and changes nothing else.
    async fn renew(&mut self, tenancy: &Tenancy) -> Result<()> {
        self.hold(tenancy, None).await
    }

    async fn hold(&mut self, tenancy: &Tenancy, moved: Option<(Stage, i64)>) -> Result<()> {
        let now = database_now().await?;
        // Always later than the hold it replaces, so the update changes the row even within the
        // same second, which MySQL would otherwise count as no row changed.
        let until = now
            .saturating_add(lease(tenancy))
            .max(self.until.saturating_add(1));
        let values = match moved {
            Some((stage, progress)) => values! {
                stage: stage.as_str(),
                progress: progress,
                lease_until: until,
                updated_at: now,
            },
            None => values! {
                lease_until: until,
                updated_at: now,
            },
        };
        let changed = scope::central(async {
            db::table(DEPROVISIONS)
                .filter(col("id").eq(self.id.as_str()))
                .filter(col("tenant_id").eq(self.record.tenant_id.as_str()))
                .filter(col("status").eq(Status::Running.as_str()))
                .filter(col("stage").eq(self.record.stage.as_str()))
                .filter(col("progress").eq(self.record.progress))
                .filter(col("lease_token").eq(self.token.as_str()))
                .filter(col("lease_until").eq(self.until))
                .filter(col("lease_until").gt(now))
                .update(values)
                .await
        })
        .await?;
        if changed != 1 {
            return Err(lost(&self.id));
        }
        self.until = until;
        // The time was read before the update, which may have waited, as a suspended process
        // does, until the new hold had run out too: another worker may take it up then.
        if database_now().await? >= until {
            return Err(lost(&self.id));
        }
        if let Some((stage, progress)) = moved {
            self.record.stage = stage;
            self.record.progress = progress;
        }

        Ok(())
    }

    /// Records that the attempt failed, while this worker still holds it, and lets it go.
    async fn fail(&self, error: &laravel::Error) {
        let category = failure_of(error);
        let recorded = async {
            let now = database_now().await?;
            scope::central(async {
                db::table(DEPROVISIONS)
                    .filter(col("id").eq(self.id.as_str()))
                    .filter(col("status").eq(Status::Running.as_str()))
                    .filter(col("lease_token").eq(self.token.as_str()))
                    .filter(col("lease_until").eq(self.until))
                    .update(values! {
                        status: Status::Failed.as_str(),
                        failure: category,
                        lease_token: None::<String>,
                        lease_until: None::<i64>,
                        updated_at: now,
                    })
                    .await
            })
            .await
        }
        .await;
        // Left held otherwise, and taken up again once the hold runs out.
        if let Err(unrecorded) = recorded {
            laravel::report(unrecorded.context(format!(
                "the tenant teardown `{}` failed, and that couldn't be recorded: it's taken up \
                 again once its hold runs out",
                self.id
            )));
        }
    }
}

fn lost(id: &str) -> laravel::Error {
    laravel::Error::msg(format!(
        "the tenant teardown `{id}` was taken over by another worker, so this one stopped"
    ))
}

/// A short category for a failed attempt, which `tenants:check` shows: never a URL, password or
/// statement.
fn failure_of(error: &laravel::Error) -> &'static str {
    let text = format!("{error:#}");
    if text.contains("TENANCY_DROP_WAIT") {
        "drain-timeout"
    } else if text.contains("belongs to another tenant") || text.contains("doesn't say") {
        "target-not-its-own"
    } else if text.contains("changed since") {
        "tenant-changed"
    } else if text.contains("came back") {
        "target-reappeared"
    } else if text.contains("account") {
        "account-unverified"
    } else {
        "error"
    }
}

/// Takes up the teardown `id`, and carries it through to the end.
pub(crate) async fn run(tenancy: &Tenancy, id: &str) -> Result<Ran> {
    // A context of its own: nothing one teardown's listeners leave behind reaches the next.
    Box::pin(scope::clean_central(run_held(tenancy, id))).await
}

async fn run_held(tenancy: &Tenancy, id: &str) -> Result<Ran> {
    let Some(mut held) = take(tenancy, id).await? else {
        return Ok(match read_by_id(id).await?.map(|record| record.status) {
            Some(Status::Completed) => Ran::AlreadyComplete,
            Some(_) => Ran::Busy,
            None => {
                return Err(laravel::Error::msg(format!(
                    "there's no tenant teardown `{id}`"
                )));
            }
        });
    };
    let carried = Box::pin(carry(tenancy, &mut held)).await;
    match carried {
        Ok(after) => Ok(Ran::Completed(after)),
        Err(error) => {
            held.fail(&error).await;
            Err(error)
        }
    }
}

/// Takes the teardown with a hold of this worker's own, when it's waiting, failed, or held by a
/// worker whose hold ran out.
async fn take(tenancy: &Tenancy, id: &str) -> Result<Option<Held>> {
    let Some(record) = read_by_id(id).await? else {
        return Ok(None);
    };
    let now = database_now().await?;
    let eligible = match record.status {
        Status::Pending | Status::Failed => true,
        Status::Running => record.lease_until.is_none_or(|until| until <= now),
        Status::Completed | Status::Held => false,
    };
    if !eligible {
        return Ok(None);
    }
    let token = laravel::str::ulid().to_string();
    let until = now.saturating_add(lease(tenancy));
    // Taken only as it was read, so of two workers only one takes it.
    let mut query = db::table(DEPROVISIONS)
        .filter(col("id").eq(id))
        .filter(col("status").eq(record.status.as_str()))
        .filter(col("stage").eq(record.stage.as_str()))
        .filter(col("progress").eq(record.progress));
    query = match &record.lease_token {
        Some(token) => query.filter(col("lease_token").eq(token.as_str())),
        None => query.filter(col("lease_token").is_null()),
    };
    query = match record.lease_until {
        Some(until) => query.filter(col("lease_until").eq(until)),
        None => query.filter(col("lease_until").is_null()),
    };
    let taken = scope::central(async {
        query
            .update(values! {
                status: Status::Running.as_str(),
                lease_token: token.as_str(),
                lease_until: until,
                failure: None::<String>,
                updated_at: now,
            })
            .await
    })
    .await?;
    if taken != 1 {
        return Ok(None);
    }
    let mut record = record;
    record.status = Status::Running;
    record.lease_token = Some(token.clone());
    record.lease_until = Some(until);

    Ok(Some(Held {
        id: id.to_owned(),
        token,
        until,
        record,
    }))
}

/// The tenant the teardown is of, read again from the central database's writer, and checked to
/// be where the teardown found it.
async fn subject(tenancy: &Tenancy, record: &Record) -> Result<Entry> {
    let found = (tenancy.catalog.fresh_by_id)(record.tenant_id.clone())
        .await?
        .filter(|found| scope::same_id(&record.tenant_id, &found.id, found.ulid))
        .ok_or_else(|| {
            laravel::Error::msg(format!(
                "the tenant `{}` was deleted before its teardown `{}` finished, so its data can't \
                 be found again to clean up: check its database, schema and account by hand",
                record.tenant_key, record.id
            ))
        })?;
    let changed = found.key != record.tenant_key
        || tenancy.database(&found)? != record.target
        || tenancy.location(&found)? != record.location
        || tenancy.isolation_of(&found)?.as_str() != record.isolation
        || account_of(tenancy, &found, &record.target)?
            != (
                record.account_mode.as_deref().and_then(mode),
                record.account.clone(),
            );
    if changed {
        return Err(laravel::Error::msg(format!(
            "the tenant `{}` changed since its teardown `{}` was claimed: its key, database, \
             server or account isn't what it was, so nothing more is dropped. Put it back as it \
             was, or clean up by hand",
            record.tenant_key, record.id
        )));
    }

    Ok(found)
}

fn mode(mode: &str) -> Option<&'static str> {
    ["schema-role", "postgres-role", "mysql-user"]
        .into_iter()
        .find(|known| *known == mode)
}

/// Carries a held teardown through its remaining stages.
async fn carry(tenancy: &Tenancy, held: &mut Held) -> Result<After> {
    let mut after = After {
        deleted_row: held.record.intent == Intent::Delete,
        ..After::default()
    };
    let tenant = subject(tenancy, &held.record).await?;
    // No new work starts as the tenant in this process, and the work already under way finishes
    // first, on every attempt: a retry may run in a process that still has the tenant's pools.
    // `release_all` disconnects the tenant itself, once it has the pools to wait on.
    let guard = tenancy.coordinate(&tenant, false).await?;
    let _mark = tenancy.mark_dropping(&tenant.key);
    tenancy.release_all(&tenant).await?;
    // Read again after the wait, which may have been long: a tenant deleted or changed meanwhile
    // isn't the one whose data was confirmed, so nothing is dropped for it.
    let tenant = subject(tenancy, &held.record).await?;
    if held.record.stage == Stage::Drain {
        held.advance(tenancy, Stage::Drop, 0).await?;
    }
    if held.record.stage == Stage::Drop {
        after.dropped = Box::pin(drop_target(tenancy, held, &tenant, guard)).await?;
    }
    if held.record.stage == Stage::Finalize {
        // Everything the teardown removes, not only the database: an account or file restored
        // since keeps it from finishing.
        if tenancy.target_exists(&tenant).await? || tenancy.has_residue(&tenant).await? {
            return Err(laravel::Error::msg(format!(
                "the database of the tenant `{}`, or an account or file of its, came back after its teardown `{}` dropped it, so \
                 the teardown can't finish: find out what made it, and drop it by hand",
                tenant.key, held.id
            )));
        }
        // On MySQL the catalog leaves out a database the central account can't see, so its
        // absence is shown again before the teardown is finished and the row maybe deleted.
        tenancy.confirm_absent(&tenant).await?;
        after.deleted = Box::pin(finalize(tenancy, held, &tenant)).await?;
    }

    Ok(after)
}

/// Drops the tenant's database or schema, and its accounts, and moves the teardown on to
/// finalize. Returns the error of a `DatabaseDropped` listener, which doesn't undo the drop.
async fn drop_target(
    tenancy: &Tenancy,
    held: &mut Held,
    tenant: &Entry,
    guard: Option<crate::database::MigrationLock>,
) -> Result<Option<laravel::Error>> {
    let database = &held.record.target;
    if tenancy.target_exists(tenant).await? {
        if held.record.progress & GONE != 0 {
            return Err(laravel::Error::msg(format!(
                "the database of the tenant `{}` came back after its teardown `{}` dropped it, \
                 so it's left as it is: find out what made it, and drop it by hand",
                tenant.key, held.id
            )));
        }
        // Only a database that says it's this tenant's, even an empty one.
        tenancy.confirm(tenant, database, None).await?;
        // What finishing reads, read before anything is dropped: an account that can drop the
        // tenant's database and user but can't see the server's users stops here, not after.
        tenancy.has_residue(tenant).await.map_err(|error| {
            error.context(format!(
                "the teardown of `{}` couldn't check for the tenant's account, which it checks \
                 before it finishes, so nothing was dropped: on MySQL, grant the central \
                 account SELECT on the `mysql` schema",
                tenant.key
            ))
        })?;
        let subject = tenancy.database_subject(tenant).await?;
        held.advance(tenancy, Stage::Drop, OWNED).await?;
        drop_renewing(tenancy, held, tenant, false).await?;
        if tenancy.target_exists(tenant).await? {
            return Err(laravel::Error::msg(format!(
                "the database of the tenant `{}` is still there after its teardown dropped it",
                tenant.key
            )));
        }
        held.advance(tenancy, Stage::Finalize, DROPPED).await?;
        drop(guard);
        // Announced once, by the worker that dropped it, outside every lock.
        let announced = match subject {
            Some(subject) => {
                crate::events::dispatch(subject, crate::events::Happened::Dropped).await
            }
            None => Ok(()),
        };

        return Ok(announced.err());
    }
    // Gone, not only unlisted: MySQL's catalog leaves out a database the account can't use.
    tenancy.confirm_absent(tenant).await?;
    if held.record.progress & OWNED != 0 {
        // Dropped by an earlier attempt that stopped before it recorded it: the database isn't
        // dropped again, since a database made under its name since would be someone else's.
        // Only what's left beside it, which that attempt saw was the tenant's, is cleaned up.
        // Its absence is recorded first, so a backup restored under its name from here on is
        // never dropped by this teardown.
        if held.record.progress & GONE == 0 {
            held.advance(tenancy, Stage::Drop, GONE).await?;
        }
        drop_renewing(tenancy, held, tenant, true).await?;
    } else if tenancy.has_residue(tenant).await? {
        return Err(laravel::Error::msg(format!(
            "the tenant `{}` has no database, but an account or file of its name is still there, \
             which nothing showed was its own, so its teardown `{}` stopped: check it by hand",
            tenant.key, held.id
        )));
    }
    held.advance(tenancy, Stage::Finalize, 0).await?;

    Ok(None)
}

/// Drops the tenant's database, or with `accounts_only` only what's left beside it, renewing the
/// hold before each change, so a worker that lost it while it waited, as for a role's lock,
/// changes nothing more.
async fn drop_renewing(
    tenancy: &Tenancy,
    held: &mut Held,
    tenant: &Entry,
    accounts_only: bool,
) -> Result<()> {
    let renewing = Renewing {
        tenancy,
        held: tokio::sync::Mutex::new(held),
    };
    tenancy
        .drop_for_teardown(
            tenant,
            crate::database::Effects {
                accounts_only,
                guard: &renewing,
            },
        )
        .await
}

struct Renewing<'a> {
    tenancy: &'a Tenancy,
    held: tokio::sync::Mutex<&'a mut Held>,
}

impl crate::database::EffectGuard for Renewing<'_> {
    fn before_effect(&self) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            let mut held = self.held.lock().await;
            // Read again before each drop, after any wait for a role's lock: a tenant deleted or
            // moved meanwhile isn't the one whose data was confirmed. Then the hold is renewed
            // last, so a read that stalls can't outlast it before the statement runs.
            subject(self.tenancy, &held.record).await?;
            held.renew(self.tenancy).await
        })
    }

    fn target_gone(&self) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            let mut held = self.held.lock().await;
            let stage = held.record.stage;
            held.advance(self.tenancy, stage, GONE).await
        })
    }
}

/// Deletes or keeps the tenant's row, records `TenantDeprovisioned`, and completes the teardown,
/// in one central transaction. Returns the error of a listener of the deletion, which ran after
/// the commit and doesn't undo it.
async fn finalize(
    tenancy: &Tenancy,
    held: &mut Held,
    tenant: &Entry,
) -> Result<Option<laravel::Error>> {
    let central = db::connection(&tenancy.central.0)?;
    let teardown = tenancy.catalog.teardown;
    let observed = Mutex::new(None);
    let intent = held.record.intent;
    let fact = Fact {
        kind: Kind::Deprovisioned,
        operation: held.id.clone(),
        tenant_id: held.record.tenant_id.clone(),
        tenant_key: held.record.tenant_key.clone(),
        location: held.record.location.clone(),
        source: intent.source(),
    };

    let finished = Box::pin(scope::central(async {
        central
            .transaction(async |tx| {
                *observed.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx.observe());
                let Some(found) = (tenancy.catalog.locked_by_id)(tenant.id.clone()).await? else {
                    return Err(laravel::Error::msg(format!(
                        "the tenant `{}` was deleted before its teardown `{}` finished",
                        tenant.key, held.id
                    )));
                };
                if !tenant.same_target(&found) {
                    return Err(laravel::Error::msg(format!(
                        "the tenant `{}` changed since its teardown `{}` was claimed",
                        tenant.key, held.id
                    )));
                }
                match intent {
                    Intent::Delete => {
                        if !(teardown.delete)(found).await? {
                            return Err(laravel::Error::msg(format!(
                                "the tenant `{}` changed since its teardown was claimed",
                                tenant.key
                            )));
                        }
                    }
                    // Kept, closed, without the provisioning that would run its `on_ready`.
                    // Its attachments go too, so no copy of a synced record is kept for it.
                    Intent::Retain => {
                        if tenancy.provisioning.is_some() {
                            crate::provisioning::forget_tenant(found.id.clone()).await?;
                        }
                        if !tenancy.synced.is_empty() {
                            crate::sync::forget_tenant(found.id.clone()).await?;
                        }
                    }
                }
                super::record(&fact).await?;
                let now = database_now().await?;
                let completed = db::table(DEPROVISIONS)
                    .filter(col("id").eq(held.id.as_str()))
                    .filter(col("status").eq(Status::Running.as_str()))
                    .filter(col("stage").eq(Stage::Finalize.as_str()))
                    .filter(col("lease_token").eq(held.token.as_str()))
                    .filter(col("lease_until").eq(held.until))
                    .filter(col("lease_until").gt(now))
                    .update(values! {
                        status: Status::Completed.as_str(),
                        stage: Stage::Done.as_str(),
                        lease_token: None::<String>,
                        lease_until: None::<i64>,
                        failure: None::<String>,
                        updated_at: now,
                    })
                    .await?;
                if completed != 1 {
                    return Err(lost(&held.id));
                }
                let operation = held.id.clone();
                tx.after_commit(move || async move {
                    super::wake(Kind::Deprovisioned, operation).await;
                    Ok(())
                })
                .await?;

                Ok(())
            })
            .await
    }))
    .await;

    let outcome = observed
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner)
        .and_then(|observer| observer.outcome());
    match finished {
        Ok(()) => Ok(None),
        // Committed: only a listener of the deletion failed after.
        Err(error)
            if error.is::<db::AfterCommitError>()
                && outcome == Some(db::TransactionOutcome::Committed) =>
        {
            Ok(Some(error))
        }
        // The connection dropped before the database said whether it committed: what's recorded
        // says.
        Err(error) if outcome == Some(db::TransactionOutcome::Unknown) => {
            match read_by_id(&held.id).await {
                Ok(Some(record)) if record.status == Status::Completed => Ok(None),
                _ => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

/// Tears `tenant` down for good, keeping its row closed. See
/// [`TenantOperations::deprovision`](crate::TenantOperations::deprovision).
pub(crate) async fn deprovision(tenant: Entry) -> Result<Deprovisioning> {
    let tenancy = Tenancy::resolve().await;
    if !turned_on(&tenancy) {
        return Err(not_turned_on("deprovision"));
    }
    refuse_unless_central("deprovision")?;
    refuse_in_central_transaction("deprovision")?;
    super::require_now(&tenancy, super::Needs::of(&tenancy)).await?;
    let operation = match Box::pin(claim(&tenancy, &tenant, Intent::Retain, None)).await? {
        Claimed::Operation(operation) => *operation,
        Claimed::Gone | Claimed::NotDue => {
            return Err(laravel::Error::msg(format!(
                "the tenant `{}` changed since it was loaded, or was deleted: load it again",
                tenant.key
            )));
        }
    };
    if operation.status() == Status::Held {
        return Err(laravel::Error::msg(
            "finalize the hold before tearing down this tenant",
        ));
    }
    if !operation.is_complete()
        && let Ran::Completed(after) = Box::pin(run(&tenancy, operation.id())).await?
    {
        after.into_result()?;
    }

    Ok(read_by_id(operation.id())
        .await?
        .map_or(operation, |record| Deprovisioning { record }))
}

/// The teardown of `tenant`. See
/// [`TenantOperations::deprovisioning`](crate::TenantOperations::deprovisioning).
pub(crate) async fn deprovisioning(tenant: Entry) -> Result<Option<Deprovisioning>> {
    let tenancy = Tenancy::resolve().await;
    if !turned_on(&tenancy) {
        return Err(not_turned_on("deprovisioning"));
    }
    let found = find_for(&tenant.id).await?;

    Ok(found.filter(|found| scope::same_id(&found.record.tenant_id, &tenant.id, tenant.ulid)))
}

/// Teardowns `tenants:prune` takes up: waiting, failed, or held by a worker whose hold ran out,
/// oldest first.
pub(crate) async fn resumable(after: Option<&str>) -> Result<Vec<Resumable>> {
    let now = database_now().await?;
    let mut query = db::table(DEPROVISIONS)
        .filter(col("status").ne(Status::Held.as_str()))
        .filter(col("status").ne(Status::Completed.as_str()))
        .filter(db::any([
            col("status").ne(Status::Running.as_str()),
            col("lease_until").lt(now),
        ]));
    if let Some(after) = after {
        query = query.filter(col("id").gt(after));
    }
    let rows = scope::central(async {
        query
            .order_by(col("id").asc())
            .limit(PAGE)
            .into_query()
            .use_write_connection()
            .select()
            .await
    })
    .await?;

    rows.iter()
        .map(|row| {
            let record = Record::read(row)?;
            Ok(Resumable {
                status: record.status,
                stage: record.stage.as_str(),
                deletes_row: record.intent == Intent::Delete,
                id: record.id,
                key: record.tenant_key,
            })
        })
        .collect()
}

/// A teardown `tenants:prune` takes up again.
pub(crate) struct Resumable {
    pub id: String,
    pub key: String,
    pub status: Status,
    pub stage: &'static str,
    /// It deletes the tenant's row once it's done, as for a closed tenant.
    pub deletes_row: bool,
}

/// Every teardown that isn't complete, for `tenants:check`: its ID, key, status, stage, failure,
/// and whether a worker's hold on it ran out or it has waited too long.
pub(crate) async fn unfinished()
-> Result<Vec<(String, String, Status, String, Option<String>, bool)>> {
    let now = database_now().await?;
    let rows = scope::central(async {
        db::table(DEPROVISIONS)
            .filter(col("status").ne(Status::Completed.as_str()))
            .order_by(col("id").asc())
            .into_query()
            .use_write_connection()
            .select()
            .await
    })
    .await?;
    let mut found = Vec::new();
    for row in &rows {
        let record = Record::read(row)?;
        let updated: i64 = row.try_get("updated_at")?;
        let failure: Option<String> = row.try_get("failure")?;
        let stalled = match record.status {
            Status::Running => record.lease_until.is_none_or(|until| until <= now),
            Status::Pending => now.saturating_sub(updated) > 3600,
            Status::Failed => true,
            Status::Completed | Status::Held => false,
        };
        found.push((
            record.id,
            record.tenant_key,
            record.status,
            record.stage.as_str().to_owned(),
            failure,
            stalled,
        ));
    }

    Ok(found)
}

/// The primary key of every tenant with a teardown, in any state.
pub(crate) async fn closed_ids() -> Result<Vec<Closed>> {
    scope::central(async {
        db::table(DEPROVISIONS)
            .into_query()
            .use_write_connection()
            .select()
            .await
    })
    .await?
    .iter()
    .map(|row| {
        let record = Record::read(row)?;
        Ok(Closed {
            isolation: record.isolation,
            completed: record.status == Status::Completed,
            tenant_id: record.tenant_id,
            tenant_key: record.tenant_key,
            target: record.target,
            location: record.location,
        })
    })
    .collect()
}

/// A tenant closed for good by its teardown, as `tenants:check` looks at it.
pub(crate) struct Closed {
    pub isolation: String,
    pub tenant_id: String,
    pub tenant_key: String,
    pub completed: bool,
    /// The database or schema the teardown dropped, or drops.
    pub target: String,
    /// Where that was, as [`Tenancy::location`] works it out.
    pub location: String,
}

/// The status and tenant key of the teardown `id`.
pub(crate) async fn status_of(id: &str) -> Result<Option<(Status, String)>> {
    Ok(read_by_id(id)
        .await?
        .map(|record| (record.status, record.tenant_key)))
}

impl Status {
    /// The status as `tenants:check` and `tenants:prune` print it.
    pub(crate) const fn label(self) -> &'static str {
        self.as_str()
    }
}

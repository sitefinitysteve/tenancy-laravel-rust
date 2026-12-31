//! The central tables that keep lifecycle events until they're delivered.
//!
//! A [`TenantReady`](crate::events::TenantReady) event is recorded in the same central transaction
//! that makes the tenant ready, or that hands a pending tenant out, so a process that stops right
//! after that commit never loses it. It's delivered from the record at least once: by a job
//! queued once the transaction commits, and by `tenants:dispatch-events`, which the provider
//! schedules every minute.
//!
//! Applications that use provisioning, pending tenants or closing add one central migration:
//!
//! ```no_run
//! # use laravel::prelude::*;
//! // database/migrations/2026_12_19_000000_create_tenant_lifecycle_tables.rs
//! tenancy::lifecycle::tables!();
//! # fn main() {}
//! ```

use std::sync::PoisonError;
use std::time::Instant;

use laravel::Result;
use laravel::db::{self, Transaction, col, values};
use laravel::queue::{Queueable, job};

use crate::scope;
use crate::tenancy::Tenancy;

mod deprovision;

pub(crate) use deprovision::{
    Claimed, Intent, Ran, Resumable, Teardown, admit, admit_owner, claim, run,
};
pub(crate) use deprovision::{
    Closed, closed_ids, deprovision, deprovisioning, deprovisioning_of, find_for, hold, is_closed,
    refuse_retired, refuse_retired_locked, resumable, status_of, turned_on, unfinished,
    valid_reason,
};
pub use deprovision::{Deprovisioning, Hold, Status};

/// The table of lifecycle events waiting to be delivered, or delivered lately.
pub(crate) const EVENTS: &str = "tenant_lifecycle_events";

/// The table of tenants' teardowns.
pub(crate) const DEPROVISIONS: &str = "tenant_deprovisions";

/// The columns of [`EVENTS`], each of which entry checks is there.
const EVENT_COLUMNS: [&str; 12] = [
    "kind",
    "operation_id",
    "tenant_id",
    "tenant_key",
    "location",
    "source",
    "created_at",
    "next_attempt_at",
    "attempts",
    "attempt_token",
    "lease_until",
    "delivered_at",
];

/// The columns of [`DEPROVISIONS`], each of which entry checks is there.
const DEPROVISION_COLUMNS: [&str; 18] = [
    "id",
    "tenant_id",
    "tenant_key",
    "isolation",
    "target",
    "location",
    "account_mode",
    "account",
    "progress",
    "intent",
    "due_at",
    "stage",
    "status",
    "lease_token",
    "lease_until",
    "failure",
    "created_at",
    "updated_at",
];

/// How many events one sweep looks at.
const SWEEP: u64 = 100;

/// How long a delivery holds its event, in seconds, before another may take it up.
const LEASE: i64 = 60;

/// The wait before the first retry of a failed delivery, in seconds. It doubles each time, up to
/// [`LONGEST_WAIT`].
const FIRST_WAIT: i64 = 10;

/// The longest wait between retries of a failed delivery, in seconds.
const LONGEST_WAIT: i64 = 3600;

/// How long a delivered event's record is kept, in seconds.
const RETENTION: i64 = 7 * 24 * 3600;

/// Defines the migration that creates the lifecycle tables.
#[doc(hidden)]
#[macro_export]
macro_rules! __lifecycle_tables {
    () => {
        pub async fn migrate(tx: &mut ::laravel::db::Transaction<'_>) -> ::laravel::Result<()> {
            $crate::lifecycle::__create_tables(tx).await
        }
    };
}

/// Defines a central migration that creates the tables lifecycle events and teardowns are kept
/// in. Applications that use provisioning, pending tenants or closing need it: tenants can't be
/// entered until it has run.
///
/// ```no_run
/// # use laravel::prelude::*;
/// // database/migrations/2026_12_19_000000_create_tenant_lifecycle_tables.rs
/// tenancy::lifecycle::tables!();
/// # fn main() {}
/// ```
#[doc(inline)]
pub use crate::__lifecycle_tables as tables;

#[doc(hidden)]
pub async fn __create_tables(tx: &mut Transaction<'_>) -> Result<()> {
    // MySQL compares text without regard to case, or to trailing spaces, by default: an event
    // about the tenant `Acme` would then be taken for one about `acme`.
    let exact = match tx.driver() {
        db::Driver::MySql | db::Driver::MariaDb => " CHARACTER SET utf8mb4 COLLATE utf8mb4_bin",
        _ => "",
    };
    tx.query(db::AssertSqlSafe(format!(
        "CREATE TABLE {EVENTS} (\
         kind varchar(16){exact} NOT NULL, \
         operation_id varchar(26){exact} NOT NULL, \
         tenant_id varchar(191){exact} NOT NULL, \
         tenant_key varchar(191){exact} NOT NULL, \
         location varchar(64){exact} NOT NULL, \
         source varchar(16){exact} NOT NULL, \
         created_at bigint NOT NULL, \
         next_attempt_at bigint NOT NULL, \
         attempts bigint NOT NULL DEFAULT 0, \
         attempt_token varchar(26){exact} NULL, \
         lease_until bigint NULL, \
         delivered_at bigint NULL, \
         PRIMARY KEY (kind, operation_id))"
    )))
    .statement()
    .await?;
    // The sweep looks for undelivered events that are due, the cleanup for delivered ones.
    tx.query(db::AssertSqlSafe(format!(
        "CREATE INDEX {EVENTS}_due_index \
         ON {EVENTS} (delivered_at, next_attempt_at, operation_id, kind)"
    )))
    .statement()
    .await?;
    tx.query(db::AssertSqlSafe(format!(
        "CREATE INDEX {EVENTS}_delivered_index ON {EVENTS} (delivered_at, operation_id, kind)"
    )))
    .statement()
    .await?;
    tx.query(db::AssertSqlSafe(format!(
        "CREATE TABLE {DEPROVISIONS} (\
         id varchar(26){exact} NOT NULL PRIMARY KEY, \
         tenant_id varchar(191){exact} NOT NULL UNIQUE, \
         tenant_key varchar(191){exact} NOT NULL, \
         isolation varchar(16){exact} NOT NULL, \
         target varchar(191){exact} NOT NULL, \
         location varchar(64){exact} NOT NULL, \
         account_mode varchar(16){exact} NULL, \
         account varchar(191){exact} NULL, \
         progress bigint NOT NULL DEFAULT 0, \
         intent varchar(16){exact} NOT NULL, \
         due_at bigint NULL, \
         stage varchar(32){exact} NOT NULL, \
         status varchar(16){exact} NOT NULL, \
         lease_token varchar(26){exact} NULL, \
         lease_until bigint NULL, \
         failure varchar(64){exact} NULL, \
         created_at bigint NOT NULL, \
         updated_at bigint NOT NULL)"
    )))
    .statement()
    .await?;
    tx.query(db::AssertSqlSafe(format!(
        "CREATE INDEX {DEPROVISIONS}_resumable_index ON {DEPROVISIONS} (status, lease_until, id)"
    )))
    .statement()
    .await
    .map(drop)
}

/// Laravel's clock, in seconds, so a test that travels in time moves deliveries on too.
fn now() -> i64 {
    laravel::now().timestamp().as_second()
}

/// What a lifecycle event announces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The tenant is ready for its customer.
    Ready,
    /// The tenant's teardown finished.
    Deprovisioned,
}

impl Kind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Deprovisioned => "deprovisioned",
        }
    }

    fn parse(kind: &str) -> Option<Self> {
        match kind {
            "ready" => Some(Self::Ready),
            "deprovisioned" => Some(Self::Deprovisioned),
            _ => None,
        }
    }
}

/// What made a tenant ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    /// Its provisioning's recipe.
    Recipe,
    /// A sign-up was handed it from the pool of pending tenants.
    Pool,
    /// `tenant.deprovision()`, which keeps the tenant's row.
    Explicit,
    /// `tenants:prune`, which deletes it.
    Prune,
}

impl Source {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Recipe => "recipe",
            Self::Pool => "pool",
            Self::Explicit => "explicit",
            Self::Prune => "prune",
        }
    }

    fn parse(source: &str) -> Option<Self> {
        match source {
            "recipe" => Some(Self::Recipe),
            "pool" => Some(Self::Pool),
            "explicit" => Some(Self::Explicit),
            "prune" => Some(Self::Prune),
            _ => None,
        }
    }
}

/// A lifecycle event as it's recorded: what happened, once, to which tenant, where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fact {
    pub kind: Kind,
    /// The operation the event is about, which identifies it through every retry: the
    /// provisioning's ID, or a new ID for each hand-out.
    pub operation: String,
    pub tenant_id: String,
    pub tenant_key: String,
    /// Where the tenant's data was, as [`Tenancy::location`] gives it.
    pub location: String,
    pub source: Source,
}

/// Records `fact`, in the transaction this is called in, to be delivered once it commits. Called
/// only in the central transaction that makes the change the event announces, so the two commit
/// or roll back together. A fact recorded already is an error: each operation is announced once.
pub(crate) async fn record(fact: &Fact) -> Result<()> {
    fits(fact)?;
    let now = now();
    db::table(EVENTS)
        .insert(values! {
            kind: fact.kind.as_str(),
            operation_id: fact.operation.as_str(),
            tenant_id: fact.tenant_id.as_str(),
            tenant_key: fact.tenant_key.as_str(),
            location: fact.location.as_str(),
            source: fact.source.as_str(),
            created_at: now,
            next_attempt_at: now,
            attempts: 0_i64,
        })
        .await
        .map(drop)
}

/// Refuses a fact about a tenant whose primary key is longer than the events table holds:
/// PostgreSQL and MySQL would cut trailing spaces past the limit and record another key.
fn fits(fact: &Fact) -> Result<()> {
    if fact.tenant_id.chars().count() > crate::tenancy::MAX_TENANT_ID {
        return Err(laravel::Error::msg(format!(
            "the tenant `{}` can't be announced: its primary key is longer than the {} \
             characters the package's tables hold",
            fact.tenant_key,
            crate::tenancy::MAX_TENANT_ID
        )));
    }

    Ok(())
}

/// Queues a job that delivers the event about `operation`, as soon as a worker is free. A queue
/// that runs jobs as they're dispatched, or throws them away, isn't used: there the scheduled
/// `tenants:dispatch-events` delivers it. A job that can't be queued is reported, and left to
/// that command too.
pub(crate) async fn wake(kind: Kind, operation: String) {
    if !queues_later() {
        return;
    }
    // From an empty context: the job carries none of the values of the work that made the tenant
    // ready, which may be another tenant's request or a sign-up's.
    let queued = scope::clean_central(
        Deliver {
            kind: kind.as_str().to_owned(),
            operation,
        }
        .dispatch()
        .into_future(),
    )
    .await;
    if let Err(error) = queued {
        laravel::report(error.context(
            "a tenant lifecycle event's delivery couldn't be queued: `tenants:dispatch-events` \
             delivers it instead",
        ));
    }
}

/// Whether the default queue connection keeps jobs for a worker.
fn queues_later() -> bool {
    let config = laravel::config();
    let connection = &config.queue.default;

    !crate::queue::runs_now(connection)
        && !matches!(
            config.queue.connections.get(connection),
            Some(laravel::config::queue::ConnectionConfig::Discard)
        )
}

/// Delivers one lifecycle event, by its kind and operation, if it's due and undelivered.
#[derive(Queueable)]
struct Deliver {
    kind: String,
    operation: String,
}

#[job(name = "tenancy.lifecycle.deliver", tries = 1)]
impl Deliver {
    async fn handle(self) -> Result<()> {
        let Some(kind) = Kind::parse(&self.kind) else {
            return Err(laravel::Error::msg(
                "a tenant lifecycle event's delivery names a kind of event this package doesn't \
                 know",
            ));
        };
        // A listener's failure is reported, and the event is tried again by
        // `tenants:dispatch-events`, so the job itself doesn't fail for it.
        Box::pin(scope::central(drain(Some((kind, self.operation)), None)))
            .await
            .map(drop)
    }
}

/// What a sweep of lifecycle events did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Drained {
    pub delivered: usize,
    pub failed: usize,
}

/// Delivers the events that are due, or only the one `target` names, or only those `source` made
/// ready. Each is taken with a lease
/// first, so two sweeps at once deliver it once, unless a delivery outlives its lease. One that
/// fails is tried again later, after a wait that doubles each time, and the rest are still
/// delivered.
///
/// Delivered means every listener returned, and a queued one's job was queued: what it then does
/// is the queue's. A listener can run again for the same event, as when a later one fails, so a
/// listener should do no harm when it does.
///
/// Call it in central work, outside any transaction: listeners mustn't run inside one.
pub(crate) async fn drain(
    target: Option<(Kind, String)>,
    source: Option<Source>,
) -> Result<Drained> {
    let mut drained = Drained::default();
    let mut query = db::table(EVENTS)
        .filter(col("delivered_at").is_null())
        .filter(col("next_attempt_at").le(now()));
    if let Some((kind, operation)) = &target {
        query = query
            .filter(col("kind").eq(kind.as_str()))
            .filter(col("operation_id").eq(operation.as_str()));
    }
    if let Some(source) = source {
        query = query.filter(col("source").eq(source.as_str()));
    }
    let rows = query
        .order_by(col("next_attempt_at").asc())
        .order_by(col("operation_id").asc())
        .order_by(col("kind").asc())
        .limit(SWEEP)
        .into_query()
        .use_write_connection()
        .select()
        .await?;
    for row in &rows {
        let due = Due::read(row)?;
        // Exactly the one asked for: MySQL can match text that differs in trailing spaces.
        if let Some((kind, operation)) = &target
            && (due.kind != kind.as_str() || due.operation != *operation)
        {
            continue;
        }
        // Each in a context of its own, so nothing a listener leaves in its context, such as a
        // hidden value its queued jobs would carry, reaches the next event's listeners.
        match Box::pin(scope::clean_central(deliver(&due))).await {
            Ok(Delivery::Delivered) => drained.delivered += 1,
            Ok(Delivery::Skipped | Delivery::TakenOver) => {}
            Ok(Delivery::Failed) => drained.failed += 1,
            Err(error) => {
                drained.failed += 1;
                laravel::report(error);
            }
        }
    }

    Ok(drained)
}

/// One event a sweep found due, as its row was read.
struct Due {
    kind: String,
    operation: String,
    attempts: i64,
    next_attempt_at: i64,
    fact: std::result::Result<Fact, &'static str>,
}

impl Due {
    fn read(row: &db::Row) -> Result<Self> {
        Ok(Self {
            kind: row.try_get("kind")?,
            operation: row.try_get("operation_id")?,
            attempts: row.try_get("attempts")?,
            next_attempt_at: row.try_get("next_attempt_at")?,
            fact: read(row)?,
        })
    }
}

/// What became of one event a sweep found due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delivery {
    /// Delivered, and recorded as delivered.
    Delivered,
    /// Another sweep took it first.
    Skipped,
    /// Delivered, but another sweep took it over meanwhile, as once this one's hold ran out, so
    /// that one records what happened.
    TakenOver,
    /// Not delivered, or delivered without being recorded: it's delivered again later. Reported.
    Failed,
}

/// Takes the event `due` with a lease, delivers it, and records that it was delivered, or when to
/// try again.
///
/// The outcome is recorded while this delivery's token is still on the record, even after its
/// hold has run out: only another sweep taking the event over ends this one's claim to it, so a
/// listener that's always slower than the hold still gets its event recorded as delivered.
async fn deliver(due: &Due) -> Result<Delivery> {
    let token = laravel::str::ulid().to_string();
    let now = now();
    let attempts = due.attempts.saturating_add(1);
    // Taken only while it's as this sweep read it, still undelivered, so of two sweeps at once
    // only one takes it. The lease moves its due time on, so it's due again once the lease runs
    // out, as when this process stops before it's settled.
    let taken = db::table(EVENTS)
        .filter(col("kind").eq(due.kind.as_str()))
        .filter(col("operation_id").eq(due.operation.as_str()))
        .filter(col("delivered_at").is_null())
        .filter(col("attempts").eq(due.attempts))
        .filter(col("next_attempt_at").eq(due.next_attempt_at))
        .update(values! {
            attempt_token: token.as_str(),
            attempts: attempts,
            lease_until: now.saturating_add(LEASE),
            next_attempt_at: now.saturating_add(LEASE),
        })
        .await?;
    if taken == 0 {
        return Ok(Delivery::Skipped);
    }
    let delivered = match &due.fact {
        // A listener that panics fails this delivery alone, as an error would, rather than ending
        // the sweep with the event held and every event after it waiting.
        Ok(fact) => {
            futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(Box::pin(async {
                match fact.kind {
                    Kind::Ready => crate::events::ready(fact).await,
                    Kind::Deprovisioned => crate::events::deprovisioned(fact).await,
                }
            })))
            .await
            .unwrap_or_else(|panic| {
                let message = panic
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| panic.downcast_ref::<&str>().copied())
                    .unwrap_or("it panicked");
                Err(laravel::Error::msg(format!(
                    "a listener panicked: {message}"
                )))
            })
        }
        Err(why) => Err(laravel::Error::msg(format!(
            "the tenant lifecycle event `{}` for the operation `{}` can't be delivered: {why}",
            due.kind, due.operation
        ))),
    };
    let finished = laravel::now().timestamp().as_second();
    let settle = db::table(EVENTS)
        .filter(col("kind").eq(due.kind.as_str()))
        .filter(col("operation_id").eq(due.operation.as_str()))
        .filter(col("delivered_at").is_null())
        .filter(col("attempt_token").eq(token.as_str()));
    let settled = match &delivered {
        Ok(()) => {
            settle
                .update(values! {
                    delivered_at: finished,
                    attempt_token: None::<String>,
                    lease_until: None::<i64>,
                })
                .await
        }
        Err(_) => {
            settle
                .update(values! {
                    next_attempt_at: finished.saturating_add(wait_after(attempts)),
                    attempt_token: None::<String>,
                    lease_until: None::<i64>,
                })
                .await
        }
    };
    let about = format!(
        "the tenant lifecycle event `{}` for the operation `{}`, attempt {attempts}",
        due.kind, due.operation
    );
    let outcome = match (delivered, settled) {
        (Ok(()), Ok(0)) => Delivery::TakenOver,
        (Ok(()), Ok(_)) => Delivery::Delivered,
        (Ok(()), Err(error)) => {
            // Left with its lease, so it's delivered again once that runs out.
            laravel::report(error.context(format!(
                "{about} was delivered, but that couldn't be recorded, so it will be delivered again"
            )));
            Delivery::Failed
        }
        (Err(error), Ok(0)) => {
            laravel::report(error.context(format!(
                "{about} failed after another delivery took it over, which records its outcome"
            )));
            Delivery::TakenOver
        }
        (Err(error), settled) => {
            laravel::report(error.context(format!("{about} failed, and will be tried again")));
            if let Err(unsettled) = settled {
                laravel::report(unsettled.context(format!(
                    "{about} failed, and its next try couldn't be recorded: it's tried again once \
                     its hold runs out"
                )));
            }
            Delivery::Failed
        }
    };
    // Report the settlement, not just a successful callback. A lost lease or a failed
    // write can result in another delivery even after every listener returned.
    // Treat a damaged outbox row as untrusted input even when logging a failed delivery.
    let fact = due.fact.as_ref().ok();
    let event = fact.map(|fact| fact.kind.as_str());
    let operation_id = crate::scope::is_ulid(&due.operation).then_some(due.operation.as_str());
    let tenant = fact
        .map(|fact| fact.tenant_key.as_str())
        .filter(|key| crate::tenancy::is_key(key));
    if outcome == Delivery::Failed {
        tracing::warn!(target: "tenancy::lifecycle", event, operation_id, tenant, attempts, ?outcome, "Tenant event will be retried");
    } else {
        tracing::info!(target: "tenancy::lifecycle", event, operation_id, tenant, attempts, ?outcome, "Tenant event delivery settled");
    }
    Ok(outcome)
}

/// How long to wait before trying a delivery again, after `attempts` attempts.
fn wait_after(attempts: i64) -> i64 {
    let doublings = u32::try_from(attempts.saturating_sub(1).clamp(0, 16)).unwrap_or(16);

    FIRST_WAIT
        .saturating_mul(2_i64.saturating_pow(doublings))
        .min(LONGEST_WAIT)
}

/// The fact a row records, or why it can't be delivered: a kind or source this package doesn't
/// know, or a record with a part missing, as a damaged row would have.
fn read(row: &db::Row) -> Result<std::result::Result<Fact, &'static str>> {
    let kind: String = row.try_get("kind")?;
    let source: String = row.try_get("source")?;
    let Some(kind) = Kind::parse(&kind) else {
        return Ok(Err("its kind isn't one this package knows"));
    };
    let Some(source) = Source::parse(&source) else {
        return Ok(Err("its source isn't one this package knows"));
    };
    let fact = Fact {
        kind,
        operation: row.try_get("operation_id")?,
        tenant_id: row.try_get("tenant_id")?,
        tenant_key: row.try_get("tenant_key")?,
        location: row.try_get("location")?,
        source,
    };
    // Each kind comes from its own sources only.
    let fits = match fact.kind {
        Kind::Ready => matches!(fact.source, Source::Recipe | Source::Pool),
        Kind::Deprovisioned => matches!(fact.source, Source::Explicit | Source::Prune),
    };
    if !fits {
        return Ok(Err("its kind and source don't go together"));
    }
    if fact.operation.is_empty()
        || fact.tenant_id.is_empty()
        || fact.tenant_key.is_empty()
        || fact.location.is_empty()
    {
        return Ok(Err(
            "it names its tenant without its key, primary key, or location",
        ));
    }

    Ok(Ok(fact))
}

/// Deletes up to a sweep's worth of records of events delivered more than a week ago. Returns
/// how many went. Undelivered events are never deleted.
pub(crate) async fn prune() -> Result<usize> {
    let before = now().saturating_sub(RETENTION);
    let rows = db::table(EVENTS)
        .filter(col("delivered_at").is_not_null())
        .filter(col("delivered_at").lt(before))
        .order_by(col("delivered_at").asc())
        .limit(SWEEP)
        .into_query()
        .use_write_connection()
        .select()
        .await?;
    let mut pruned = 0;
    for row in &rows {
        let kind: String = row.try_get("kind")?;
        let operation: String = row.try_get("operation_id")?;
        let deleted = db::table(EVENTS)
            .filter(col("kind").eq(kind.as_str()))
            .filter(col("operation_id").eq(operation.as_str()))
            .filter(col("delivered_at").is_not_null())
            .filter(col("delivered_at").lt(before))
            .delete()
            .await?;
        pruned += usize::try_from(deleted).unwrap_or(usize::MAX);
    }

    Ok(pruned)
}

/// Which lifecycle tables the provider's options need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Needs {
    pub events: bool,
    pub deprovisions: bool,
}

impl Needs {
    /// What `tenancy`'s provider turned on needs: provisioning and pending tenants need the
    /// table of events, and closing needs that and the table of teardowns.
    pub(crate) fn of(tenancy: &Tenancy) -> Self {
        let teardown = turned_on(tenancy);

        Self {
            events: teardown || tenancy.provisioning.is_some() || tenancy.catalog.pending.is_some(),
            deprovisions: teardown,
        }
    }
}

/// Refuses to go on when a lifecycle table the provider's options need is missing, lacks a
/// column, or can't be read, with an error that names the connection, the table and the
/// migration to add. Read on the central connection's writer, in the caller's central
/// transaction when there is one. A table found once is looked for again after
/// `TENANCY_CHECK_INTERVAL`.
///
/// # Errors
///
/// Returns the error described above. It's never a `404`: the tenant may well exist.
pub(crate) async fn require(tenancy: &Tenancy) -> Result<()> {
    let needs = Needs::of(tenancy);
    if !needs.events && !needs.deprovisions {
        return Ok(());
    }
    let interval = std::time::Duration::from(tenancy.config.check_interval);
    {
        let checked = tenancy
            .lifecycle_checked
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if checked.is_some_and(|at: Instant| at.elapsed() < interval) {
            return Ok(());
        }
    }
    require_now(tenancy, needs).await?;
    *tenancy
        .lifecycle_checked
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());

    Ok(())
}

/// As [`require`], whatever was found before.
pub(crate) async fn require_now(tenancy: &Tenancy, needs: Needs) -> Result<()> {
    let mut tables: Vec<(&str, &[&str])> = Vec::new();
    if needs.events {
        tables.push((EVENTS, &EVENT_COLUMNS));
    }
    if needs.deprovisions {
        tables.push((DEPROVISIONS, &DEPROVISION_COLUMNS));
    }
    for (table, columns) in tables {
        let read = Box::pin(scope::central_read(async {
            db::table(table)
                .select(columns.to_vec())
                .limit(1)
                .into_query()
                .use_write_connection()
                .select()
                .await
                .map(drop)
        }))
        .await
        .and_then(|read| read);
        if let Err(error) = read {
            return Err(missing(tenancy, table, &error));
        }
    }

    Ok(())
}

/// The error for a lifecycle table that's missing or can't be read.
fn missing(tenancy: &Tenancy, table: &str, error: &laravel::Error) -> laravel::Error {
    laravel::Error::msg(format!(
        "the central table `{table}` on the connection `{}` is missing, lacks a column, or can't \
         be read, so no tenant can be entered: add a central migration named like \
         `2026_12_19_000000_create_tenant_lifecycle_tables.rs` that holds \
         `tenancy::lifecycle::tables!();`, and run `migrate`. The database said: {error}",
        tenancy.central.0
    ))
}

#[cfg(test)]
mod tests {
    use super::{Fact, Kind, Source, fits};

    #[test]
    fn a_fact_about_a_primary_key_longer_than_the_events_table_holds_is_refused() {
        let fact = |id: String| Fact {
            kind: Kind::Ready,
            operation: "01jabcdefghjkmnpqrstvwxyz0".to_owned(),
            tenant_id: id,
            tenant_key: "acme".to_owned(),
            location: String::new(),
            source: Source::Pool,
        };
        assert!(fits(&fact("a".repeat(191))).is_ok());
        assert!(fits(&fact(format!("{} ", "a".repeat(191)))).is_err());
    }
}

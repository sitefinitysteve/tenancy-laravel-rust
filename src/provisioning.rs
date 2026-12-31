//! Setting new tenants up in the background, in steps that survive a crash, so that no request,
//! job or command runs as a tenant until it's ready.
//!
//! Turn it on with [`provision_with`](crate::TenancyServiceProvider::provision_with) and a recipe,
//! and keep the record of each tenant's setup in a table made by a central migration that holds
//! only [`table!`]:
//!
//! ```no_run
//! # use laravel::prelude::*;
//! // database/migrations/2026_12_18_000000_create_tenant_provisions_table.rs
//! tenancy::provisioning::table!();
//! # fn main() {}
//! ```
//!
//! The recipe says what a new tenant needs once its database is built and migrated:
//!
//! ```no_run
//! # use laravel::prelude::*;
//! # async fn seed_defaults() -> laravel::Result<()> { Ok(()) }
//! # async fn create_owner() -> laravel::Result<()> { Ok(()) }
//! # async fn send_welcome_mail(_: &str, _: &str) -> laravel::Result<()> { Ok(()) }
//! use tenancy::provisioning::{Provision, Provisioned, Setup};
//!
//! pub struct Onboard;
//!
//! impl Provision for Onboard {
//!     const NAME: &'static str = "onboard";
//!
//!     async fn setup(setup: &Setup<'_>) -> laravel::Result<()> {
//!         setup.step("defaults", || async { seed_defaults().await }).await?;
//!         setup.step("administrator", || async { create_owner().await }).tries(5).await?;
//!
//!         Ok(())
//!     }
//!
//!     async fn on_ready(provisioned: Provisioned) -> laravel::Result<()> {
//!         send_welcome_mail(provisioned.tenant_key(), provisioned.id()).await
//!     }
//! }
//! # fn main() {}
//! ```
//!
//! Then provision each new tenant, centrally, ideally in the transaction that creates it:
//!
//! ```no_run
//! # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
//! # impl Tenantable for Tenant {}
//! # async fn example() -> laravel::Result<()> {
//! use laravel::db;
//! use tenancy::prelude::*;
//!
//! let provisioning = tenancy::central(async {
//!     db::transaction(async |_| {
//!         let tenant = create!(Tenant { slug: "acme", name: "Acme" }).await?;
//!
//!         tenant.provision().await
//!     })
//!     .await
//! })
//! .await?;
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! Until its provisioning is done, the tenant answers `404`, and work that would run as it is
//! refused. A step that fails is tried again as Laravel's workflow steps are, and a provisioning
//! that fails for good can be retried, which runs only what hadn't finished.

use std::future::{Future, IntoFuture as _};
use std::pin::Pin;

use laravel::Result;
use laravel::config::workflow::StoreConfig as WorkflowStore;
use laravel::container::Inject;
use laravel::db::{self, Transaction, col, values};
use laravel::queue::{Queueable, job};
use laravel::time::Timestamp;
use laravel::workflow::{self, Run, RunId, Started, Step, workflow};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::http::TenantNotFound;
use crate::scope;
use crate::tenancy::Tenancy;
use crate::tenant::{Entry, not_turned_on};

pub(crate) const TABLE: &str = "tenant_provisions";

/// What every step name the package uses starts with, which a recipe's steps can't.
const RESERVED: &str = "tenancy:";

/// The recipe recorded for a tenant that was made ready by `provisioning:adopt`.
pub(crate) const ADOPTED: &str = "adopted";

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Defines the migration that creates the table of tenants' provisionings.
#[doc(hidden)]
#[macro_export]
macro_rules! __provisioning_table {
    () => {
        pub async fn migrate(tx: &mut ::laravel::db::Transaction<'_>) -> ::laravel::Result<()> {
            $crate::provisioning::__create_table(tx).await
        }
    };
}

#[doc(inline)]
pub use crate::__provisioning_table as table;

#[doc(hidden)]
pub async fn __create_table(tx: &mut Transaction<'_>) -> Result<()> {
    // MySQL compares text without regard to case by default, and a tenant whose primary key is
    // `Acme` would then be taken for one whose primary key is `acme`.
    let exact = match tx.driver() {
        db::Driver::MySql | db::Driver::MariaDb => " CHARACTER SET utf8mb4 COLLATE utf8mb4_bin",
        _ => "",
    };
    tx.query(db::AssertSqlSafe(format!(
        "CREATE TABLE tenant_provisions (\
         id varchar(26){exact} NOT NULL PRIMARY KEY, \
         tenant_id varchar(191){exact} NOT NULL UNIQUE, \
         tenant_key varchar(191){exact} NOT NULL, \
         location varchar(64){exact} NOT NULL, \
         recipe varchar(191){exact} NOT NULL, \
         version bigint NOT NULL, \
         state varchar(16){exact} NOT NULL, \
         run_id varchar(36){exact} NULL UNIQUE, \
         notified_at bigint NULL, \
         dispatched_at bigint NOT NULL, \
         database_made_at bigint NULL, \
         unsynced_at bigint NULL, \
         sync_revision bigint NOT NULL DEFAULT 0, \
         created_at bigint NOT NULL, \
         updated_at bigint NOT NULL)"
    )))
    .statement()
    .await?;
    // `provisioning:dispatch` looks every minute for pending provisionings with no run, and for
    // ready ones whose `on_ready` hasn't finished, least recently dispatched first. Each index
    // leaves out the rows the other look doesn't want, however many tenants are ready.
    tx.query(
        "CREATE INDEX tenant_provisions_state_run_id_dispatched_at_index \
         ON tenant_provisions (state, run_id, dispatched_at)",
    )
    .statement()
    .await?;
    tx.query(
        "CREATE INDEX tenant_provisions_state_notified_at_dispatched_at_index \
         ON tenant_provisions (state, notified_at, dispatched_at)",
    )
    .statement()
    .await
    .map(drop)
}

/// How a new tenant is set up: the steps it needs once its database is built and migrated, and
/// what happens once it's ready. Register it with
/// [`provision_with`](crate::TenancyServiceProvider::provision_with).
///
/// ```no_run
/// # use laravel::prelude::*;
/// # use tenancy::provisioning::{Provision, Provisioned, Setup};
/// # async fn seed_defaults() -> laravel::Result<()> { Ok(()) }
/// # async fn create_owner() -> laravel::Result<()> { Ok(()) }
/// # async fn send_welcome_mail(_: &str, _: &str) -> laravel::Result<()> { Ok(()) }
/// pub struct Onboard;
///
/// impl Provision for Onboard {
///     const NAME: &'static str = "onboard";
///
///     async fn setup(setup: &Setup<'_>) -> laravel::Result<()> {
///         setup.step("defaults", || async { seed_defaults().await }).await?;
///
///         Ok(())
///     }
/// }
/// # fn main() {}
/// ```
pub trait Provision: Send + Sync + 'static {
    /// The recipe's name, recorded with each tenant it provisions. A provisioning recorded under
    /// another name stops instead of running this recipe's steps.
    const NAME: &'static str;

    /// Raise it when the steps change in a way a provisioning under way can't follow. One started
    /// under another version stops instead of running steps it wasn't started with.
    const VERSION: u32 = 1;

    /// Sets the tenant up, once its database is built and migrated, and before it's ready. Do
    /// everything in [`Setup::step`]s: each runs as the tenant, once, and its result is kept, so
    /// a provisioning that's retried runs only the steps that hadn't finished.
    fn setup(setup: &Setup<'_>) -> impl Future<Output = Result<()>> + Send;

    /// Runs once the tenant is ready, as the tenant, such as to send a welcome mail. It may run
    /// more than once, as after a worker crashes, and two runs may overlap, so use
    /// [`Provisioned::id`] as an idempotency key, checked where the work lands, for what mustn't
    /// happen twice. Its failure leaves the tenant ready. It doesn't run for a tenant set up by
    /// another [`VERSION`](Self::VERSION) of the recipe.
    fn on_ready(provisioned: Provisioned) -> impl Future<Output = Result<()>> + Send {
        let _ = provisioned;

        async { Ok(()) }
    }
}

/// The recipe the provider registers, with its type erased.
#[derive(Clone, Copy)]
pub(crate) struct Recipe {
    pub name: &'static str,
    pub version: u32,
    setup: for<'a> fn(&'a Setup<'a>) -> BoxFuture<'a, Result<()>>,
    on_ready: fn(Provisioned) -> BoxFuture<'static, Result<()>>,
}

impl std::fmt::Debug for Recipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Recipe")
            .field("name", &self.name)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl Recipe {
    pub(crate) fn of<R: Provision>() -> Self {
        Self {
            name: R::NAME,
            version: R::VERSION,
            setup: setup_of::<R>,
            on_ready: on_ready_of::<R>,
        }
    }

    /// Refuses a recipe whose name can't be told from the package's own records.
    pub(crate) fn check(&self) -> Result<()> {
        if self.name.trim().is_empty()
            || self.name == ADOPTED
            || self.name.starts_with(RESERVED)
            || self.name.chars().count() > 191
        {
            return Err(laravel::Error::msg(format!(
                "`{}` can't name a provisioning recipe: give `Provision::NAME` 1 to 191 characters, \
                 not `{ADOPTED}` and not starting with `{RESERVED}`",
                self.name
            )));
        }

        Ok(())
    }
}

fn setup_of<'a, R: Provision>(setup: &'a Setup<'a>) -> BoxFuture<'a, Result<()>> {
    Box::pin(R::setup(setup))
}

fn on_ready_of<R: Provision>(tenant: Provisioned) -> BoxFuture<'static, Result<()>> {
    Box::pin(R::on_ready(tenant))
}

/// A tenant that's just become ready, as [`Provision::on_ready`] is given it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provisioned {
    id: String,
    key: String,
}

impl Provisioned {
    /// The provisioning's ID, the same every time `on_ready` runs for it.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The tenant's key as `on_ready` runs, which a rename since it was set up may have changed.
    #[must_use]
    pub fn tenant_key(&self) -> &str {
        &self.key
    }
}

/// What lets the package's own provisioning work bind a tenant that isn't ready. Only this module
/// makes one, after checking the provisioning it names, and the binding checks it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Permit {
    /// A step of the run `run` of the provisioning `operation`.
    Step { operation: String, run: String },
    /// `provisioning:adopt`, reading whether a tenant that has no provisioning is built.
    Adopt,
    /// `provisioning:adopt`, checking a ready tenant at a database other than the one its
    /// provisioning `operation` recorded, before it records the new one, or one whose copies
    /// were brought up to date somewhere else, before it opens it again.
    Relocate { operation: String },
    /// The recipe's `on_ready` for the provisioning `operation`, which runs only while that very
    /// provisioning is ready, so it never runs for a tenant that took the primary key since.
    Notify { operation: String },
    /// Bringing a synced record's copy up to date in a tenant that isn't ready yet, so that what's
    /// attached or detached meanwhile is in place before anything runs as the tenant.
    Sync,
}

/// The provisioning's state as the table records it. Whether a run has failed is the run's to
/// say, so it isn't here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Pending,
    Building,
    Ready,
    Stopped,
    Cancelled,
}

impl State {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Building => "building",
            Self::Ready => "ready",
            Self::Stopped => "stopped",
            Self::Cancelled => "cancelled",
        }
    }

    fn parse(state: &str) -> Result<Self> {
        Ok(match state {
            "pending" => Self::Pending,
            "building" => Self::Building,
            "ready" => Self::Ready,
            "stopped" => Self::Stopped,
            "cancelled" => Self::Cancelled,
            other => {
                return Err(laravel::Error::msg(format!(
                    "a tenant's provisioning has the state `{other}`, which isn't one the package writes"
                )));
            }
        })
    }
}

/// One row of the table.
#[derive(Debug, Clone)]
pub(crate) struct Record {
    id: String,
    tenant_id: String,
    tenant_key: String,
    location: String,
    recipe: String,
    version: i64,
    state: State,
    run_id: Option<String>,
    notified_at: Option<i64>,
    /// When the package last dispatched work for it: its start, as it was recorded or by
    /// `provisioning:dispatch`, and once it's ready, its `on_ready`. Kept apart from
    /// `updated_at`, which every attachment change moves on, so changes can't keep putting off a
    /// start that was lost or an `on_ready` whose job gave up.
    dispatched_at: i64,
    /// When this provisioning made the tenant's database, or found it holding nothing yet.
    database_made_at: Option<i64>,
    /// When a synced record's copy was brought up to date while the ready tenant was under
    /// another key or at another database than this provisioning records, which leaves the
    /// recorded database's copies behind. The tenant stays closed until `provisioning:adopt`
    /// checks it.
    unsynced_at: Option<i64>,
    /// Counts the changes made to the tenant's attachments of synced records, each counted in
    /// the transaction that makes it. Opening the tenant checks it hasn't moved since the copies
    /// were put right: a change made and delivered somewhere else meanwhile leaves no other mark
    /// once its attachment is gone.
    sync_revision: i64,
    created_at: i64,
    updated_at: i64,
}

impl Record {
    fn read(row: &db::Row) -> Result<Self> {
        Self::read_columns(row, std::borrow::Cow::Borrowed)
    }

    fn read_columns(
        row: &db::Row,
        column: impl Fn(&'static str) -> std::borrow::Cow<'static, str>,
    ) -> Result<Self> {
        Ok(Self {
            id: row.try_get(column("id").as_ref())?,
            tenant_id: row.try_get(column("tenant_id").as_ref())?,
            tenant_key: row.try_get(column("tenant_key").as_ref())?,
            location: row.try_get(column("location").as_ref())?,
            recipe: row.try_get(column("recipe").as_ref())?,
            version: row.try_get(column("version").as_ref())?,
            state: State::parse(&row.try_get::<String>(column("state").as_ref())?)?,
            run_id: row.try_get(column("run_id").as_ref())?,
            notified_at: row.try_get(column("notified_at").as_ref())?,
            dispatched_at: row.try_get(column("dispatched_at").as_ref())?,
            database_made_at: row.try_get(column("database_made_at").as_ref())?,
            unsynced_at: row.try_get(column("unsynced_at").as_ref())?,
            sync_revision: row.try_get(column("sync_revision").as_ref())?,
            created_at: row.try_get(column("created_at").as_ref())?,
            updated_at: row.try_get(column("updated_at").as_ref())?,
        })
    }
}

/// Read both rows from one writer snapshot. Filter the tenant by its typed key and
/// join on its previously verified text identity, without dialect-specific casts.
pub(crate) async fn joined<T: crate::Tenantable>(
    id: String,
) -> Result<(Option<T>, Option<Record>)> {
    let Some(key) = crate::sync::parse_key::<T::Key>(&id) else {
        return Ok((None, None));
    };
    const COLUMNS: [&str; 15] = [
        "id",
        "tenant_id",
        "tenant_key",
        "location",
        "recipe",
        "version",
        "state",
        "run_id",
        "notified_at",
        "dispatched_at",
        "database_made_at",
        "unsynced_at",
        "sync_revision",
        "created_at",
        "updated_at",
    ];
    // A model with its own column in our alias namespace keeps the two original reads.
    if T::META
        .columns
        .iter()
        .any(|field| field.name.to_ascii_lowercase().starts_with("tenancy_p_"))
    {
        let current = scope::central(crate::framework::find_fresh::<T>(key)).await?;
        return Ok((current, find("tenant_id", &id).await?));
    }
    let columns = T::META
        .columns
        .iter()
        .map(|field| col(format!("t.{}", field.name)))
        .collect::<Vec<_>>();
    let rows = scope::central(async {
        db::table(format!("{} as t", T::META.table))
            .left_join(format!("{TABLE} as p"), col("p.tenant_id").eq(id.as_str()))
            .filter(col(format!("t.{}", T::META.key.name())).eq(key))
            .select(columns)
            .add_select(
                COLUMNS.map(|name| col(format!("p.{name}")).alias(format!("tenancy_p_{name}"))),
            )
            .into_query()
            .use_write_connection()
            .select()
            .await
    })
    .await?;
    let Some(first) = rows.first() else {
        // A missing tenant and a missing provisioning have different diagnostics.
        return Ok((None, find("tenant_id", &id).await?));
    };
    let current = crate::framework::tenant_from_row::<T>(first)?;
    for row in &rows {
        if row
            .try_get::<Option<String>>("tenancy_p_tenant_id")?
            .as_deref()
            == Some(id.as_str())
        {
            let record = Record::read_columns(row, |name| format!("tenancy_p_{name}").into())?;
            return Ok((Some(current), Some(record)));
        }
    }
    Ok((Some(current), None))
}

/// Laravel's clock, in seconds, so a test that travels in time moves provisionings on too.
fn now() -> i64 {
    laravel::now().timestamp().as_second()
}

/// The record among `rows` whose `column` is exactly `value`. MySQL's comparison ignores
/// trailing spaces, so a lookup for the primary key `acme ` also finds `acme`'s.
fn matching(rows: &[db::Row], column: &str, value: &str) -> Result<Option<Record>> {
    for row in rows {
        let record = Record::read(row)?;
        let found = match column {
            "tenant_id" => record.tenant_id == value,
            "id" => record.id == value,
            _ => true,
        };
        if found {
            return Ok(Some(record));
        }
    }

    Ok(None)
}

/// The provisioning whose `column` is `value`, read from the central database's writer.
async fn find(column: &'static str, value: &str) -> Result<Option<Record>> {
    let rows = scope::central(async {
        db::table(TABLE)
            .filter(col(column).eq(value))
            .into_query()
            .use_write_connection()
            .select()
            .await
    })
    .await?;

    matching(&rows, column, value)
}

/// As [`find`], locking what it finds until the transaction it's called in ends, and reading
/// what's committed now: MySQL's repeatable read would answer an ordinary read in a transaction
/// from the snapshot its first read took.
async fn find_locked(column: &'static str, value: &str) -> Result<Option<Record>> {
    let rows = scope::central(async {
        db::table(TABLE)
            .filter(col(column).eq(value))
            .lock_for_update()
            .into_query()
            .use_write_connection()
            .select()
            .await
    })
    .await?;

    matching(&rows, column, value)
}

/// As [`find`], inside a transaction, with a shared lock held on what it finds until the
/// transaction ends: it reads what's committed now, not the snapshot MySQL's repeatable read
/// took at the transaction's first read, and nothing can change it before the transaction ends.
async fn find_shared(column: &'static str, value: &str) -> Result<Option<Record>> {
    let rows = scope::central(async {
        db::table(TABLE)
            .filter(col(column).eq(value))
            .shared_lock()
            .into_query()
            .use_write_connection()
            .select()
            .await
    })
    .await?;

    matching(&rows, column, value)
}

/// How many provisionings one `provisioning:dispatch` looks at for each thing it does. The rest
/// wait for the next minute's.
const BATCH: u64 = 500;

/// Up to [`BATCH`] provisionings in `state`, unchanged since `before`, that `condition` matches,
/// least recently changed first.
async fn stale(state: State, before: i64, condition: db::Condition) -> Result<Vec<Record>> {
    let rows = scope::central(async {
        db::table(TABLE)
            .filter(col("state").eq(state.as_str()))
            .filter(col("dispatched_at").le(before))
            .filter(condition)
            .order_by(col("dispatched_at").asc())
            .limit(BATCH)
            .into_query()
            .use_write_connection()
            .select()
            .await
    })
    .await?;

    rows.iter().map(Record::read).collect()
}

/// Moves the provisioning's `dispatched_at` on, if it hasn't changed since `record` was read,
/// and returns whether it did. Another `provisioning:dispatch` that read it too then leaves it
/// alone.
async fn touch(record: &Record) -> Result<bool> {
    let dispatched = record.dispatched_at;
    let touched = scope::central(async {
        db::table(TABLE)
            .filter(col("id").eq(record.id.as_str()))
            .filter(col("state").eq(record.state.as_str()))
            .filter(col("dispatched_at").eq(dispatched))
            .update(values! {
                // Always a change, since MySQL counts only the rows an update changes, and one
                // made in the same second would otherwise look like another dispatch's.
                dispatched_at: now().max(dispatched.saturating_add(1)),
                updated_at: now(),
            })
            .await
    })
    .await?;

    Ok(touched > 0)
}

/// Where the tenant's data is: see [`Tenancy::location`].
fn location(tenancy: &Tenancy, tenant: &Entry) -> Result<String> {
    tenancy.location(tenant)
}

/// The refusal for work that would run as a tenant that isn't ready. It answers a request with a
/// `404`, as a tenant that doesn't exist does.
fn not_ready(key: &str, why: &str) -> laravel::Error {
    laravel::Error::from(TenantNotFound).context(format!("the tenant `{key}` isn't ready: {why}"))
}

/// Refuses to bind a tenant that isn't ready, when the provider turns provisioning on.
///
/// A tenant is ready once its provisioning is: there's no other way to be. A tenant with no
/// provisioning, as one made before provisioning was turned on, is refused until
/// `provisioning:adopt` records it. The package's own provisioning steps bind a tenant that's
/// being built with a [`Permit`], which must name the provisioning and run the table has for the
/// tenant now.
pub(crate) async fn admit(tenancy: &Tenancy, tenant: &Entry) -> Result<()> {
    if tenancy.provisioning.is_none() {
        return Ok(());
    }
    // Read the tenant and provisioning together on the writer, or tenant first if separate. A
    // copy brought up to date away from where the provisioning records marks it before the copy
    // is made, so a provisioning read after the tenant shows every such copy made before the
    // tenant was read. Read the other way round, a move back between the two reads would pair
    // a provisioning from before the mark with the tenant back home. A value kept since the
    // tenant moved, or a lookup cached since, would otherwise run at a database it has left.
    //
    // Inside a central transaction both are read as they're committed now, and held with shared
    // locks until it ends: MySQL's repeatable read would answer an ordinary read from the
    // snapshot its first read took, which may be from before a move, or before a change that
    // closed the tenant.
    let in_transaction = scope::central(async { db::in_transaction() }).await?;
    let (current, record) = if tenant.permit.is_none() && !in_transaction {
        (tenancy.catalog.admission)(tenant.id.clone()).await?
    } else {
        let current = if tenant.permit.is_none() {
            (tenancy.catalog.shared_by_id)(tenant.id.clone()).await?
        } else {
            None
        };
        let record = if in_transaction {
            find_shared("tenant_id", &tenant.id).await?
        } else {
            find("tenant_id", &tenant.id).await?
        };
        (current, record)
    };
    let current = current.filter(|current| scope::same_id(&tenant.id, &current.id, current.ulid));
    // Work that carries a permit is judged by the permit alone: a step that reaches the tenant
    // after its provisioning is over isn't let through as ordinary work on a ready tenant.
    let admitted = match (&tenant.permit, &record) {
        (Some(Permit::Step { operation, run }), Some(record)) => {
            record.state == State::Building
                && *operation == record.id
                && record.run_id.as_ref() == Some(run)
                && record.tenant_key == tenant.key
                && record.location == location(tenancy, tenant)?
        }
        (Some(Permit::Step { .. } | Permit::Notify { .. }), None) => false,
        (Some(Permit::Notify { operation }), Some(record)) => {
            record.state == State::Ready
                && record.unsynced_at.is_none()
                && *operation == record.id
                && record.tenant_key == tenant.key
                && record.location == location(tenancy, tenant)?
        }
        (Some(Permit::Adopt), record) => record.is_none(),
        (Some(Permit::Relocate { .. }), None) => false,
        (Some(Permit::Relocate { operation }), Some(record)) => {
            record.state == State::Ready
                && *operation == record.id
                && record.tenant_key == tenant.key
        }
        (Some(Permit::Sync), None) => true,
        // Before its provisioning has found the database its own, a database there may be one a
        // deleted tenant left behind, and nothing is written into it.
        // Only a provisioning recorded under the tenant's own key.
        (Some(Permit::Sync), Some(record)) => {
            record.tenant_key == tenant.key
                && match record.state {
                    State::Ready => true,
                    State::Building => record.database_made_at.is_some(),
                    _ => false,
                }
        }
        (None, Some(record)) if record.state == State::Ready => {
            if record.unsynced_at.is_some() {
                // Its copies were brought up to date somewhere else while it was moved or
                // renamed, so the recorded database's may be ones that should be gone.
                return Err(not_ready(
                    &tenant.key,
                    "its synced records changed while it was elsewhere: check it with \
                     `provisioning:adopt`",
                ));
            }
            if record.tenant_key != tenant.key || record.location != location(tenancy, tenant)? {
                // Under another key or at another database: renamed without `rename`, or moved,
                // or a tenant given the primary key of one removed without its model's events.
                // Nothing checked it as it is now.
                return Err(not_ready(
                    &tenant.key,
                    "it isn't under the key or at the database its provisioning was recorded \
                     with: check it as it is with `provisioning:adopt`",
                ));
            }
            return match current {
                Some(current)
                    if current.key == tenant.key
                        && location(tenancy, &current)? == record.location =>
                {
                    Ok(())
                }
                Some(_) => Err(not_ready(
                    &tenant.key,
                    "it changed since it was loaded: load it again",
                )),
                None => Err(not_ready(&tenant.key, "it was deleted")),
            };
        }
        (None, Some(_)) => false,
        (None, None) => {
            return Err(not_ready(
                &tenant.key,
                "it was never provisioned: provision it with `tenant.provision()`, or record a tenant \
                 made before provisioning was turned on with `provisioning:adopt`",
            ));
        }
    };
    if admitted {
        return Ok(());
    }

    Err(not_ready(&tenant.key, "its provisioning hasn't finished"))
}

/// Whether the provisioning the table records for `tenant` now is `operation`. `false` without
/// provisioning, or with no record.
pub(crate) async fn is_operation(
    tenancy: &Tenancy,
    tenant: &Entry,
    operation: &str,
    ready: bool,
) -> Result<bool> {
    if tenancy.provisioning.is_none() {
        return Ok(false);
    }
    let in_transaction = scope::central(async { db::in_transaction() }).await?;
    let record = if in_transaction {
        find_shared("tenant_id", &tenant.id).await?
    } else {
        find("tenant_id", &tenant.id).await?
    };

    Ok(record
        .is_some_and(|record| record.id == operation && (!ready || record.state == State::Ready)))
}

/// Whether `tenant` carries the permit of a step whose provisioning was cancelled while that very
/// run was under way: the one case where what the step made may be undone. Any other state, a
/// provisioning that's gone, and a read that fails all answer `false`, so nothing is dropped on
/// a guess.
pub(crate) async fn is_cancelled_run(tenant: &Entry) -> bool {
    let Some(Permit::Step { operation, run }) = &tenant.permit else {
        return false;
    };
    match find("id", operation).await {
        Ok(Some(record)) => {
            record.state == State::Cancelled
                && record.run_id.as_ref() == Some(run)
                && scope::same_id(&record.tenant_id, &tenant.id, tenant.ulid)
        }
        Ok(None) => false,
        Err(error) => {
            laravel::report(error);
            false
        }
    }
}

/// Whether work may run as the tenant now: always without provisioning, and once it's ready
/// with it.
pub(crate) async fn is_ready(tenancy: &Tenancy, tenant: &Entry) -> Result<bool> {
    Ok(readiness(tenancy, tenant).await? == Readiness::Ready)
}

/// Where a tenant stands with its provisioning, for `tenants:check`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Readiness {
    Ready,
    /// Its provisioning hasn't finished, or it has none.
    NotReady,
    /// Set up, but under another key or at another database than its provisioning recorded.
    NeedsAdoption,
}

pub(crate) async fn readiness(tenancy: &Tenancy, tenant: &Entry) -> Result<Readiness> {
    if tenancy.provisioning.is_none() {
        return Ok(Readiness::Ready);
    }
    // The tenant as it is now, from the writer, read before its provisioning, as `admit` explains:
    // one read from a replica that's behind, or kept since, may name a database the tenant has
    // left, which a command such as `tenants:migrate-fresh` would then drop.
    let current = (tenancy.catalog.fresh_by_id)(tenant.id.clone())
        .await?
        .filter(|current| scope::same_id(&tenant.id, &current.id, current.ulid));
    let Some(record) = find("tenant_id", &tenant.id).await? else {
        return Ok(Readiness::NotReady);
    };
    if record.state != State::Ready {
        return Ok(Readiness::NotReady);
    }
    if record.unsynced_at.is_some()
        || record.tenant_key != tenant.key
        || record.location != location(tenancy, tenant)?
    {
        return Ok(Readiness::NeedsAdoption);
    }
    match current {
        Some(current)
            if current.key == tenant.key && location(tenancy, &current)? == record.location =>
        {
            Ok(Readiness::Ready)
        }
        _ => Ok(Readiness::NotReady),
    }
}

/// The tenant as a synced record's copy may be brought up to date in it: as it is once it's
/// ready, with a [`Permit::Sync`] while it's built and not ready yet, or ready at a database it
/// hasn't been checked at, and `None` when there's no
/// database to bring up to date, or never will be one that anything runs on.
///
/// A copy is brought up to date as soon as the tenant's database is built, so that a record
/// detached while the tenant is set up, or closed until it's adopted, is gone before anything
/// runs as the tenant.
pub(crate) async fn for_sync(tenancy: &Tenancy, tenant: Entry) -> Result<Option<Entry>> {
    if tenancy.provisioning.is_none() {
        return Ok(Some(tenant));
    }
    match find("tenant_id", &tenant.id).await? {
        Some(record) if record.state == State::Ready => {
            let home =
                record.tenant_key == tenant.key && record.location == location(tenancy, &tenant)?;
            if home && record.unsynced_at.is_none() {
                return Ok(Some(tenant));
            }
            if !home {
                // Under another key or at another database, it's closed until it's checked as
                // it is. A copy brought up to date there leaves the recorded database's behind,
                // which a move back would open with, so the provisioning is marked first: it
                // stays closed until `provisioning:adopt` puts every copy right where it is then.
                mark_unsynced(&record).await?;
                // A provisioning left under its primary key by another tenant brings nothing to
                // it.
                if record.tenant_key != tenant.key {
                    return Ok(None);
                }
            }
            // Its copies where it is are brought up to date as they change, as a tenant's
            // that's being set up are, and by the check, so it never opens with a copy that
            // should be gone, such as one moved over with its data.
        }
        // Not built by its provisioning yet: a database there may be one a deleted tenant left
        // behind. Its copies are made when its provisioning builds it.
        // A provisioning under another key brings nothing to this tenant, as above.
        Some(record)
            if record.state != State::Building
                || record.database_made_at.is_none()
                || record.tenant_key != tenant.key =>
        {
            return Ok(None);
        }
        _ => {}
    }
    // Connecting to a SQLite file that isn't there would make it, before the provisioning has.
    let database = tenancy.database(&tenant)?;
    if tenancy.sqlite_file_missing(&tenant, &database)? {
        return Ok(None);
    }
    let mut permitted = tenant;
    permitted.permit = Some(Permit::Sync);
    if tenancy.is_built(&permitted).await? {
        Ok(Some(permitted))
    } else {
        // Copied when the provisioning builds it, which reads every attachment afresh.
        Ok(None)
    }
}

/// What a change to a tenant's attachments of synced records records in its provisioning, which
/// [`lock_for_change`] reads before the change is made.
pub(crate) struct Noted {
    /// The provisioning, and whether the tenant is ready and away from the key or database it
    /// records, which closes it until `provisioning:adopt` checks it.
    record: Option<(String, bool)>,
}

/// Locks the row of the tenant whose primary key is `tenant_id`, then its provisioning's, until
/// the central transaction this is called in ends, before one of its attachments is changed in
/// that transaction: the order opening it locks them in, so neither waits on the other. Both are
/// read as they're committed now, not from the snapshot MySQL's repeatable read took at the
/// transaction's first read, which could still have the tenant at home after it moved away.
pub(crate) async fn lock_for_change(tenancy: &Tenancy, tenant_id: &str) -> Result<Noted> {
    if tenancy.provisioning.is_none() {
        return Ok(Noted { record: None });
    }
    let current = (tenancy.catalog.locked_by_id)(tenant_id.to_owned())
        .await?
        .filter(|current| scope::same_id(tenant_id, &current.id, current.ulid));
    let Some(record) = find_locked("tenant_id", tenant_id).await? else {
        return Ok(Noted { record: None });
    };
    let away = match &current {
        Some(current) if record.state == State::Ready && record.unsynced_at.is_none() => {
            record.tenant_key != current.key || record.location != location(tenancy, current)?
        }
        _ => false,
    };

    Ok(Noted {
        record: Some((record.id, away)),
    })
}

impl Noted {
    /// Records a change made to the tenant's attachments in this transaction, as the copy's
    /// delivery after the commit may never come: it's counted, so a tenant being made ready
    /// meanwhile puts its copies right again before it opens, and a ready tenant away from the
    /// key or database its provisioning records stays closed until it's checked, whether or not
    /// its copy there is brought up to date.
    pub(crate) async fn record(&self) -> Result<()> {
        let Some((id, away)) = &self.record else {
            return Ok(());
        };
        let mut values = db::Values::new()
            .set("sync_revision", col("sync_revision") + 1)
            .set("updated_at", now());
        if *away {
            values = values.set("unsynced_at", now());
        }
        scope::central(async {
            db::table(TABLE)
                .filter(col("id").eq(id.as_str()))
                .update(values)
                .await
                .map(drop)
        })
        .await
    }
}

/// Marks the ready provisioning `record` as having had a copy brought up to date away from the
/// database and key it records, unless it's marked already.
async fn mark_unsynced(record: &Record) -> Result<()> {
    if record.unsynced_at.is_some() {
        return Ok(());
    }
    scope::central(async {
        db::table(TABLE)
            .filter(col("id").eq(record.id.as_str()))
            .filter(col("unsynced_at").is_null())
            .update(values! {
                unsynced_at: now(),
                updated_at: now(),
            })
            .await
            .map(drop)
    })
    .await
}

/// Refuses to drop the database of a tenant whose provisioning isn't over: a run that's under
/// way, or a failed one that's retried, would build it again, or write into what replaced it.
/// Cancel the provisioning first.
pub(crate) async fn refuse_drop(tenancy: &Tenancy, tenant: &Entry) -> Result<()> {
    if tenancy.provisioning.is_none() {
        return Ok(());
    }
    // In the caller's central transaction when there is one, whatever tenant or connection the
    // caller is on, as `admit` reads: it needs no second central connection, and never waits for
    // a lock that transaction holds itself. Inside it, read as committed now, as `admit` does.
    Box::pin(scope::central_read(async {
        let in_transaction = scope::central(async { db::in_transaction() }).await?;
        let found = if in_transaction {
            find_shared("tenant_id", &tenant.id).await?
        } else {
            find("tenant_id", &tenant.id).await?
        };
        let record = match found {
            Some(record) => Some(settle(record).await?),
            None => None,
        };
        refuse_drop_of(tenant, record)
    }))
    .await?
}

/// As [`refuse_drop`], inside a transaction that's about to delete the tenant: the provisioning
/// is read as it's committed now, and locked, so one recorded since the transaction began is
/// seen, and none is changed before the delete commits.
pub(crate) async fn refuse_drop_locked(tenancy: &Tenancy, tenant: &Entry) -> Result<()> {
    if tenancy.provisioning.is_none() {
        return Ok(());
    }
    let record = match find_locked("tenant_id", &tenant.id).await? {
        Some(record) => Some(settle(record).await?),
        None => None,
    };
    refuse_drop_of(tenant, record)
}

/// The provisioning `record` as it stands: one being built whose run is gone, deleted by
/// `workflow:prune`, can't go on, and is recorded as stopped, so its tenant's database can be
/// dropped and the tenant deleted. One whose run was cancelled with `workflow:cancel`, before or
/// after it claimed the provisioning, is recorded as cancelled, which the package also does as
/// the run is cancelled. A run store that can't be read is an error, and the record is left as
/// it is.
async fn settle(record: Record) -> Result<Record> {
    if !matches!(record.state, State::Pending | State::Building) {
        return Ok(record);
    }
    // Inside a transaction, the run is read from the transaction's snapshot, which on MySQL can
    // be from before the run was saved: a run under way would be taken for one that was pruned.
    // A run that reads as cancelled was cancelled, so only its absence waits for a read outside
    // any transaction.
    let in_transaction = scope::central(async { db::in_transaction() }).await?;
    let now = now();
    let Some(run) = record.run_id.clone() else {
        if record.state == State::Pending
            && let Some(cancelled) = cancel_unclaimed(&record, now).await?
        {
            return Ok(cancelled);
        }
        return Ok(record);
    };
    if record.state != State::Building {
        return Ok(record);
    }
    let ended = match run_info(&run).await? {
        None if !in_transaction => State::Stopped,
        // Cancelled with `workflow:cancel`, not through the provisioning: recorded as if it had
        // been, so the tenant's database can be dropped, as the status says.
        Some(info) if info.status() == workflow::Status::Cancelled => State::Cancelled,
        _ => return Ok(record),
    };
    let stopped = scope::central(async {
        db::table(TABLE)
            .filter(col("id").eq(record.id.as_str()))
            .filter(col("state").eq(State::Building.as_str()))
            .filter(col("run_id").eq(run.as_str()))
            .update(values! {
                state: ended.as_str(),
                updated_at: now,
            })
            .await
    })
    .await?;
    if stopped == 0 {
        // Changed since it was read: left as it was read, which refuses what it would.
        return Ok(record);
    }

    Ok(Record {
        state: ended,
        updated_at: now,
        ..record
    })
}

/// Records a pending provisioning as cancelled, at `now`, when a run started for it was
/// cancelled before it claimed it, and returns it as it is then. Such a run has given up its
/// unique key, so nothing else would keep a new one from being started. Returns `None` when no
/// such run is found, or the provisioning isn't cancelled after all, as when another run claimed
/// it meanwhile.
async fn cancel_unclaimed(record: &Record, now: i64) -> Result<Option<Record>> {
    let cancelled = scope::central(
        workflow::runs()
            .workflow(<SetUpTenant as workflow::Workflow>::NAME)
            .attribute("provisioning", record.id.as_str())
            .status(workflow::Status::Cancelled)
            .limit(1)
            .into_future(),
    )
    .await?;
    if cancelled.is_empty() {
        return Ok(None);
    }
    scope::central(async {
        db::table(TABLE)
            .filter(col("id").eq(record.id.as_str()))
            .filter(col("state").eq(State::Pending.as_str()))
            .filter(col("run_id").is_null())
            .update(values! {
                state: State::Cancelled.as_str(),
                updated_at: now,
            })
            .await
    })
    .await?;

    Ok(find("id", &record.id)
        .await?
        .filter(|found| found.state == State::Cancelled))
}

/// Records the provisioning the run `run` was started for as cancelled, as `workflow:cancel` or
/// `workflow::cancel` cancels the run, whether or not the run had claimed it yet. It's kept once
/// `workflow:prune` deletes the run, which would otherwise leave a provisioning that hadn't been
/// claimed looking like one whose start was lost.
pub(crate) async fn record_cancelled(run: RunId, workflow: String) -> Result<()> {
    if workflow != <SetUpTenant as workflow::Workflow>::NAME {
        return Ok(());
    }
    let Some(info) = scope::central(workflow::find(run)).await? else {
        return Ok(());
    };
    let Some(id) = info.attributes().get("provisioning") else {
        return Ok(());
    };
    let run = run.to_string();
    scope::central(async {
        db::table(TABLE)
            .filter(col("id").eq(id.as_str()))
            .filter(col("state").is_in([State::Pending.as_str(), State::Building.as_str()]))
            .filter(db::any([
                col("run_id").is_null(),
                col("run_id").eq(run.as_str()),
            ]))
            .update(values! {
                state: State::Cancelled.as_str(),
                updated_at: now(),
            })
            .await
            .map(drop)
    })
    .await
}

fn refuse_drop_of(tenant: &Entry, record: Option<Record>) -> Result<()> {
    let Some(record) = record else {
        return Ok(());
    };
    if matches!(record.state, State::Pending | State::Building) {
        return Err(laravel::Error::msg(format!(
            "the tenant `{}` is still being provisioned, so its database can't be dropped: cancel its \
             provisioning first",
            tenant.key
        )));
    }

    Ok(())
}

/// Forgets the provisioning of the tenant whose primary key, as text, is `id`, as the tenant's
/// row is deleted. A later tenant given the same primary key, as SQLite can give, starts with
/// none.
pub(crate) async fn forget_tenant(id: String) -> Result<()> {
    // In the transaction the tenant is created in, whatever tenant or connection the caller is
    // on, so it goes with that transaction and needs no second central connection.
    Box::pin(scope::central_read(async {
        // Only the record kept under exactly this primary key: where MySQL ignores trailing
        // spaces, `pad` also finds the record of `pad `, which it isn't.
        let exact = Tenancy::resolve().await.is_tenant_id(&id);
        db::table(TABLE).filter(exact).delete().await.map(drop)
    }))
    .await?
}

/// Refuses provisioning work for a tenant whose primary key is longer than the provisions table
/// holds, or ends in a space where the central database is MySQL: the provisions table can't
/// tell it from the tenant whose key has no space.
fn refuse_padded(tenancy: &Tenancy, tenant: &Entry, to: &str) -> Result<()> {
    Tenancy::refuse_long_id(tenant, to)?;
    if tenancy.pads_away(&tenant.id) {
        return Err(laravel::Error::msg(format!(
            "the tenant `{}` can't {to} on MySQL: its primary key ends in a space, so the \
             provisions table can't tell it from the tenant whose key has no space",
            tenant.key
        )));
    }

    Ok(())
}

/// Whether the provisioning recorded for the primary key `id` is under way: waiting for its run,
/// or being built, including a run that failed and can be retried. It was recorded with the
/// tenant's key and database, and its run saves them when it starts, so a rename would stop it
/// for good. Locked until the caller's transaction ends.
pub(crate) async fn is_under_way(id: &str) -> Result<bool> {
    Ok(find_locked("tenant_id", id)
        .await?
        .is_some_and(|record| matches!(record.state, State::Pending | State::Building)))
}

/// Records how the provisioning of the tenant whose primary key is `id` ended, if its run was
/// cancelled with `workflow:cancel` or pruned, before a rename checks whether it's under way.
/// That's only read outside a transaction, so it's settled before the rename's begins.
pub(crate) async fn settle_for(id: &str) -> Result<()> {
    if let Some(record) = find("tenant_id", id).await? {
        settle(record).await?;
    }

    Ok(())
}

/// Whether the provisioning recorded for the primary key `id` is under `key`, though the tenant
/// with that primary key is `previous`: one a tenant removed without its model's events left,
/// which a rename to `key` would hand to the tenant. Locked until the caller's transaction ends.
pub(crate) async fn claims(id: &str, previous: &str, key: &str) -> Result<bool> {
    Ok(find_locked("tenant_id", id)
        .await?
        .is_some_and(|record| record.tenant_key != previous && record.tenant_key == key))
}

/// Gives the provisioning of the tenant whose primary key is `id`, recorded under the key
/// `previous` that [`rename`](crate::TenantOperations::rename) found its row locked with, its new
/// key `key`, in the central transaction that renames it. One recorded under any other key, as
/// one left by a tenant removed without its model's events, or a tenant renamed some other way,
/// stays closed until `provisioning:adopt` checks it.
pub(crate) async fn follow_rename(id: &str, previous: &str, key: &str) -> Result<()> {
    if previous == key {
        return Ok(());
    }
    scope::central(async {
        db::table(TABLE)
            .filter(col("tenant_id").eq(id))
            .filter(col("tenant_key").eq(previous))
            .update(values! {
                tenant_key: key,
                updated_at: now(),
            })
            .await
            .map(drop)
    })
    .await
}

async fn run_info(run: &str) -> Result<Option<workflow::RunInfo>> {
    let id: RunId = run.parse().map_err(|_| {
        laravel::Error::msg(format!(
            "a tenant's provisioning names the run `{run}`, which isn't a run ID"
        ))
    })?;

    scope::central(workflow::find(id)).await
}

/// Refuses provisioning calls in a tenant's work, where whoever runs as one tenant could set up,
/// retry or cancel another's.
fn refuse_in_tenant(method: &str) -> Result<()> {
    // A job without `TenantAware`, and a workflow's step, carry their tenant before anything
    // binds it, and are the tenant's work all the same.
    if scope::in_tenant_work()? {
        return Err(laravel::Error::msg(format!(
            "`{method}` runs centrally: call it from central work, such as a central request, a job \
             that isn't `TenantAware` dispatched from central work, or a command. \
             `tenancy::central` inside a tenant's work doesn't count, and neither does a job \
             dispatched from a tenant's work"
        )));
    }

    Ok(())
}

/// Provisions the tenant, or returns the provisioning it has. See
/// [`TenantOperations::provision`](crate::TenantOperations::provision).
pub(crate) async fn provision(tenant: Entry) -> Result<Provisioning> {
    refuse_in_tenant("tenant.provision()")?;
    crate::tenant::refuse_mid_rename(&tenant)?;
    let tenancy = Tenancy::resolve().await;
    let Some(recipe) = tenancy.provisioning else {
        return Err(not_turned_on("provision_with::<..>", "tenant.provision()"));
    };
    tenancy.refuse_reserved(&tenant.key)?;
    refuse_padded(&tenancy, &tenant, "be provisioned")?;
    let location = location(&tenancy, &tenant)?;
    crate::lifecycle::refuse_retired(&tenancy, &tenant, "be provisioned").await?;

    let locked_by_id = tenancy.catalog.locked_by_id.clone();
    // In a transaction of its own, a savepoint inside the caller's, so a failure never leaves a
    // transaction the caller has open unusable, as a failed statement does on PostgreSQL. Begun
    // inside the central context: a transaction takes its connection when it's built, and the
    // caller's default connection may be another one.
    let record = scope::central(async {
        db::transaction(async |_| {
            // The tenant's row stays locked until the provisioning is recorded, as `tenants:prune`
            // locks it before it deletes a tenant it found with none. Whichever comes second finds
            // what the first did: no tenant, or a provisioning under way. A handle kept past its
            // tenant's deletion finds no tenant too.
            let locked = locked_by_id(tenant.id.clone())
                .await?
                .filter(|locked| scope::same_id(&tenant.id, &locked.id, locked.ulid));
            let Some(locked) = locked else {
                return Err(laravel::Error::msg(format!(
                    "the tenant `{}` can't be provisioned: it was deleted",
                    tenant.key
                )));
            };
            // A handle kept since its tenant was deleted, and its primary key given to another
            // tenant, mustn't set that tenant up under the old one's key and database.
            if locked.key != tenant.key || self::location(&tenancy, &locked)? != location {
                return Err(laravel::Error::msg(format!(
                    "the tenant `{}` can't be provisioned: it changed since it was loaded, so load \
                     it again",
                    tenant.key
                )));
            }
            // Checked again under the lock a teardown's claim takes too: whichever comes second
            // finds what the first did.
            crate::lifecycle::refuse_retired_locked(&tenancy, &locked, "be provisioned").await?;
            // A second provisioning of the tenant leaves the first alone.
            let now = now();
            db::table(TABLE)
                .insert_or_ignore([values! {
                    id: laravel::str::ulid().to_string(),
                    tenant_id: tenant.id.as_str(),
                    tenant_key: tenant.key.as_str(),
                    location: location.as_str(),
                    recipe: recipe.name,
                    version: i64::from(recipe.version),
                    state: State::Pending.as_str(),
                    dispatched_at: now,
                    created_at: now,
                    updated_at: now,
                }])
                .await?;
            // Locked, which reads what's committed now: under MySQL's repeatable read, an
            // ordinary read would answer from the transaction's snapshot, which can be from
            // before another connection provisioned the tenant.
            let record = find_locked("tenant_id", &tenant.id).await?.ok_or_else(|| {
                laravel::Error::msg(format!(
                    "the provisioning of the tenant `{}` wasn't recorded",
                    tenant.key
                ))
            })?;
            // One recorded under another key or for another place: a tenant whose row was
            // deleted without its model's events left it under this primary key, or this one
            // was renamed without `rename`, or moved. It isn't this tenant's to return.
            if record.tenant_key != tenant.key || record.location != location {
                return Err(laravel::Error::msg(format!(
                    "the tenant `{}` can't be provisioned: the provisioning under its primary key \
                     was recorded under another key or for another database. It was left by a \
                     tenant deleted without its model's events, or this tenant was renamed \
                     without `rename`, or moved: check it with `provisioning:adopt`",
                    tenant.key
                )));
            }
            if record.state == State::Pending && record.run_id.is_none() {
                // Its first run was cancelled before it claimed it, and gave up its unique key:
                // calling `provision` again doesn't start it after all.
                if let Some(cancelled) = cancel_unclaimed(&record, now).await? {
                    return Ok(cancelled);
                }
                start(&record).await?;
            }

            Ok(record)
        })
        .await
    })
    .await?;

    Provisioning::of(record, false).await
}

/// Starts the run that provisions `record`, unless one is already under way. Inside a
/// transaction, the start waits for the commit, and is dropped on a rollback.
async fn start(record: &Record) -> Result<Started> {
    scope::central(
        SetUpTenant {
            operation: record.id.clone(),
        }
        .start()
        .unique(format!("tenancy.provision.{}", record.id))
        .attribute("tenant", record.tenant_key.as_str())
        .attribute("provisioning", record.id.as_str())
        .into_future(),
    )
    .await
}

/// A tenant's provisioning: where it's got to, and what can be done about it. Get it from
/// [`TenantOperations::provisioning`](crate::TenantOperations::provisioning).
#[derive(Debug, Clone, Serialize)]
#[must_use]
pub struct Provisioning {
    id: String,
    status: Status,
    failed_step: Option<String>,
    retryable: bool,
    created_at: Timestamp,
    updated_at: Timestamp,
    #[serde(skip)]
    tenant_key: String,
}

/// Where a tenant's provisioning has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Status {
    /// Waiting for a worker to start it.
    Pending,
    /// Under way.
    Building,
    /// A step failed for good. [`Provisioning::retry`] tries again from that step.
    Failed,
    /// Done: the tenant is ready.
    Ready,
    /// Stopped because the tenant changed under it: deleted, given another database, or set up
    /// by a recipe of another name or version. It can't be retried.
    Stopped,
    /// Cancelled with [`Provisioning::cancel`].
    Cancelled,
    /// Set up, but the tenant isn't under the key, or at the database, its provisioning was
    /// recorded with, as after a move to another database. It's closed until
    /// `provisioning:adopt` checks it as it is.
    NeedsAdoption,
}

impl Provisioning {
    /// `moved` says the tenant isn't under the key, or at the database, the record has, or had
    /// its copies brought up to date while it wasn't.
    async fn of(record: Record, moved: bool) -> Result<Self> {
        let record = settle(record).await?;
        // Copies brought up to date somewhere else keep it closed, whoever asks.
        let moved = moved || record.unsynced_at.is_some();
        // A provisioning started by another recipe, or another version of this one, can't be
        // retried, as `retry` says.
        let compatible = Tenancy::resolve().await.provisioning.is_some_and(|recipe| {
            record.recipe == recipe.name && record.version == i64::from(recipe.version)
        });
        let (status, failed_step, retryable) = match record.state {
            State::Pending => (Status::Pending, None, false),
            State::Ready if moved => (Status::NeedsAdoption, None, false),
            State::Ready => (Status::Ready, None, false),
            State::Stopped => (Status::Stopped, None, false),
            State::Cancelled => (Status::Cancelled, None, false),
            State::Building => match &record.run_id {
                None => (Status::Building, None, false),
                Some(run) => match run_info(run).await? {
                    // Not found from inside a transaction, whose snapshot may be from before
                    // the run was saved, or pruned since it was settled: still under way as far
                    // as can be told. It's settled by the next read outside a transaction.
                    None => (Status::Building, None, false),
                    Some(info) => match info.status() {
                        workflow::Status::Failed => (
                            Status::Failed,
                            failed_step(&info),
                            compatible && !info.purged(),
                        ),
                        workflow::Status::Cancelled => (Status::Cancelled, None, false),
                        _ => (Status::Building, None, false),
                    },
                },
            },
        };

        Ok(Self {
            id: record.id,
            status,
            failed_step,
            retryable,
            created_at: Timestamp::from_second(record.created_at)?,
            updated_at: Timestamp::from_second(record.updated_at)?,
            tenant_key: record.tenant_key,
        })
    }

    /// The provisioning's ID.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Where it has got to.
    #[must_use]
    pub const fn status(&self) -> Status {
        self.status
    }

    /// Whether the tenant is ready.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.status == Status::Ready
    }

    /// The name of the step that failed, when it has [failed](Status::Failed). Only the
    /// name: the error may hold what the tenant's users mustn't see, and is in your logs.
    #[must_use]
    pub fn failed_step(&self) -> Option<&str> {
        self.failed_step.as_deref()
    }

    /// Recipe steps completed in run order. Returns `None` if the recorded history
    /// is missing or purged. A pending provisioning has no completed steps.
    pub async fn completed_steps(&self) -> Result<Option<Vec<String>>> {
        refuse_in_tenant("Provisioning::completed_steps()")?;
        let Some(record) = find("id", &self.id).await? else {
            return Ok(None);
        };
        let Some(run) = record.run_id else {
            return Ok((record.state == State::Pending).then(Vec::new));
        };
        let Some(info) = run_info(&run).await? else {
            return Ok(None);
        };
        if info.purged() || info.attributes().get("provisioning") != Some(&self.id) {
            return Ok(None);
        }
        Ok(Some(
            info.steps()
                .iter()
                .filter(|step| {
                    step.status() == workflow::store::EntryStatus::Completed
                        && step.kind() == workflow::store::Kind::Step
                        && !step.name().starts_with(RESERVED)
                })
                .map(|step| step.name().to_owned())
                .collect(),
        ))
    }

    /// Whether [`retry`](Self::retry) would try it again: it has failed, its run can still be
    /// retried, and it was started by this version of the recipe. Another process may change
    /// that before `retry` runs.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        self.retryable
    }

    /// When it was recorded.
    #[must_use]
    pub const fn created_at(&self) -> Timestamp {
        self.created_at
    }

    /// When it last changed, or was last picked up again by `provisioning:dispatch`.
    #[must_use]
    pub const fn updated_at(&self) -> Timestamp {
        self.updated_at
    }

    /// Tries a failed provisioning again, from the step that failed: the steps that finished
    /// aren't run again. Returns whether it was retried, which it isn't unless it has
    /// [failed](Status::Failed). Inside a transaction, the run goes on once the
    /// transaction commits, and not at all if it rolls back: `true` then means the retry is
    /// scheduled. If it fails after the commit, the transaction returns a
    /// `laravel::db::AfterCommitError`: load the provisioning again before you retry it.
    ///
    /// # Errors
    ///
    /// Returns an error in a tenant's work, and when the recipe's name or version changed since
    /// the provisioning started.
    pub async fn retry(&self) -> Result<bool> {
        retry(&self.id).await
    }

    /// Cancels the provisioning and its unfinished run. A step already running may finish after
    /// `cancel` returns, and no further step starts. The tenant is never made ready, and nothing
    /// is deleted: drop its database and delete the tenant to clean up. Returns `false` if there
    /// was nothing to cancel: the tenant is ready, its provisioning stopped, or it was cancelled
    /// already with no run left going. Inside a transaction, the run is cancelled once the
    /// transaction commits, and nothing is cancelled if it rolls back: `true` then means the
    /// cancellation is scheduled. If cancelling the run fails after the commit, the transaction
    /// returns a `laravel::db::AfterCommitError`, and the provisioning is cancelled: call
    /// `cancel` again to finish cancelling its run. Only a transaction on your central connection
    /// counts: with `DB_WORKFLOW_CONNECTION` naming another connection, a transaction there that
    /// rolls back after `cancel` leaves the provisioning cancelled, and its tenant is never made
    /// ready.
    ///
    /// # Errors
    ///
    /// Returns an error in a tenant's work, or when the provisioning or its run can't be read or
    /// cancelled. Call `cancel` again once the error is fixed: a provisioning cancelled before
    /// the error still has its run cancelled.
    pub async fn cancel(&self) -> Result<bool> {
        refuse_in_tenant("Provisioning::cancel()")?;
        let Some(record) = find("id", &self.id).await? else {
            return Ok(false);
        };
        let cancelled = scope::central(async {
            db::table(TABLE)
                .filter(col("id").eq(record.id.as_str()))
                .filter(col("state").is_in([State::Pending.as_str(), State::Building.as_str()]))
                .update(values! {
                    state: State::Cancelled.as_str(),
                    updated_at: now(),
                })
                .await
        })
        .await?;
        // The state goes first, so a run that carries on meanwhile stops at its next step. One
        // cancelled already, as by a call whose run couldn't be cancelled then, still has its
        // runs cancelled, so calling `cancel` again finishes the job.
        let Some(record) = find("id", &self.id)
            .await?
            .filter(|record| record.state == State::Cancelled)
        else {
            return Ok(false);
        };
        // A run that's failed has nothing to stop: its state alone keeps a retry from going on.
        // A step that's running when it's cancelled finishes, and the run stops before the next.
        // One that hasn't claimed the provisioning yet is found by the provisioning it was
        // started for, so it's cancelled too, rather than left to find the provisioning
        // cancelled. One whose start waits for a transaction to commit finds it so, and ends.
        let unfinished: Vec<RunId> = match record.run_id {
            Some(run) => run_info(&run)
                .await?
                .filter(|info| !info.status().has_ended())
                .map(|info| info.id())
                .into_iter()
                .collect(),
            None => {
                let mut unfinished = Vec::new();
                // Asked for by status, since a lookup returns only the newest runs, and failed
                // ones a broken deploy left could crowd out one that's still waiting.
                for status in [
                    workflow::Status::Pending,
                    workflow::Status::Running,
                    workflow::Status::Waiting,
                ] {
                    let runs = scope::central(
                        workflow::runs()
                            .workflow(<SetUpTenant as workflow::Workflow>::NAME)
                            .attribute("provisioning", self.id.as_str())
                            .status(status)
                            .into_future(),
                    )
                    .await?;
                    unfinished.extend(runs.into_iter().map(|run| run.id));
                }
                unfinished
            }
        };
        let reason = format!(
            "the provisioning of the tenant `{}` was cancelled",
            self.tenant_key
        );
        // Inside a transaction, the run is cancelled once it commits. A workflow store on a
        // connection of its own would otherwise keep the run cancelled if the transaction rolled
        // back, and a worker that holds the run's row as it makes the tenant ready would wait
        // for this transaction's lock on the provisioning while this waited for that row.
        if in_central_transaction().await? {
            let going = !unfinished.is_empty();
            after_central_commit(move || async move {
                for id in unfinished {
                    scope::central(workflow::cancel(id).reason(reason.clone()).into_future())
                        .await?;
                }
                Ok(())
            })
            .await?;
            return Ok(cancelled > 0 || going);
        }
        let mut stopped = false;
        for id in unfinished {
            stopped |=
                scope::central(workflow::cancel(id).reason(reason.clone()).into_future()).await?;
        }

        Ok(cancelled > 0 || stopped)
    }
}

fn failed_step(info: &workflow::RunInfo) -> Option<String> {
    info.steps()
        .iter()
        .rev()
        .find(|step| step.error().is_some())
        .map(|step| step.name().to_owned())
}

/// Retries the failed provisioning `id`. See [`Provisioning::retry`].
pub(crate) async fn retry(id: &str) -> Result<bool> {
    refuse_in_tenant("Provisioning::retry()")?;
    let tenancy = Tenancy::resolve().await;
    let Some(recipe) = tenancy.provisioning else {
        return Err(not_turned_on(
            "provision_with::<..>",
            "Provisioning::retry()",
        ));
    };
    let Some(record) = find("id", id).await? else {
        return Ok(false);
    };
    let (State::Building, Some(run)) = (record.state, &record.run_id) else {
        return Ok(false);
    };
    let Some(info) = run_info(run).await? else {
        return Ok(false);
    };
    if info.status() != workflow::Status::Failed {
        return Ok(false);
    }
    if record.recipe != recipe.name || record.version != i64::from(recipe.version) {
        return Err(laravel::Error::msg(format!(
            "the provisioning of the tenant `{}` was started by version {} of the recipe `{}`, and this \
             application has version {} of `{}`, so it can't be retried: cancel it, drop the tenant's \
             database, delete the tenant and sign it up again",
            record.tenant_key, record.version, record.recipe, recipe.version, recipe.name
        )));
    }

    let run = info.id();
    // Inside a transaction, retried once it commits: a workflow store on a connection of its own
    // would otherwise go on with the run if the transaction rolled back.
    if in_central_transaction().await? {
        after_central_commit(move || async move {
            scope::central(workflow::retry(run)).await.map(drop)
        })
        .await?;
        return Ok(true);
    }

    scope::central(workflow::retry(run)).await
}

/// Runs `work` once the open central transaction commits, and never if it rolls back. It's
/// registered through a savepoint of that transaction: Laravel's `db::after_commit` follows the
/// innermost transaction on any connection, which may be another connection's that commits
/// before the central one rolls back.
async fn after_central_commit<F, Fut>(work: F) -> Result<()>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    // Boxed: callers nest this inside transactions of their own, and the future is large.
    Box::pin(scope::central(async move {
        db::transaction(async move |tx| tx.after_commit(work).await).await
    }))
    .await
}

/// Whether a central transaction is open in this work.
async fn in_central_transaction() -> Result<bool> {
    scope::central(async { db::in_transaction() }).await
}

/// The provisioning of the tenant whose primary key, as text, is `id`.
pub(crate) async fn of_tenant(tenant: &Entry) -> Result<Option<Provisioning>> {
    refuse_in_tenant("tenant.provisioning()")?;
    crate::tenant::refuse_mid_rename(tenant)?;
    let tenancy = Tenancy::resolve().await;
    if tenancy.provisioning.is_none() {
        return Err(not_turned_on(
            "provision_with::<..>",
            "tenant.provisioning()",
        ));
    }
    let locked_by_id = tenancy.catalog.locked_by_id.clone();
    // The tenant as it is now, from the writer, read with its provisioning while its row is
    // locked, so it isn't replaced between the two: a handle kept since its tenant was deleted,
    // and its primary key given to another tenant, mustn't reach that tenant's provisioning.
    let found = scope::central(async {
        db::transaction(async |_| {
            let current = locked_by_id(tenant.id.clone())
                .await?
                .filter(|current| scope::same_id(&tenant.id, &current.id, current.ulid));
            let Some(current) = current else {
                return Ok(None);
            };
            let record = find_locked("tenant_id", &tenant.id).await?;

            Ok(Some((current, record)))
        })
        .await
    })
    .await?;
    let Some((current, record)) = found else {
        return Ok(None);
    };
    let here = location(&tenancy, &current)?;
    if current.key != tenant.key || here != location(&tenancy, tenant)? {
        return Err(laravel::Error::msg(format!(
            "the tenant `{}` changed since it was loaded: load it again to read its provisioning",
            tenant.key
        )));
    }
    match record {
        Some(record) => {
            let moved = record.tenant_key != current.key || record.location != here;
            Provisioning::of(record, moved).await.map(Some)
        }
        None => Ok(None),
    }
}

/// A recipe's view of the tenant it sets up, inside [`Provision::setup`].
pub struct Setup<'a> {
    run: &'a Run,
    target: &'a Target,
}

impl std::fmt::Debug for Setup<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Setup")
            .field("tenant", &self.target.key)
            .finish_non_exhaustive()
    }
}

impl<'a> Setup<'a> {
    /// A step of the tenant's setup: `work` runs as the tenant, once, and what it returns is
    /// kept, so a provisioning that's retried doesn't run it again. It returns Laravel's
    /// [`Step`], so chain `.tries`, `.backoff` and `.timeout` as on any workflow step:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # use tenancy::provisioning::{Provision, Provisioned, Setup};
    /// # async fn seed_defaults() -> laravel::Result<()> { Ok(()) }
    /// # async fn create_owner() -> laravel::Result<()> { Ok(()) }
    /// # async fn send_welcome_mail(_: &str, _: &str) -> laravel::Result<()> { Ok(()) }
    /// # async fn example(setup: &Setup<'_>) -> laravel::Result<()> {
    /// setup.step("administrator", || async { create_owner().await })
    ///     .tries(5)
    ///     .await?;
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// Before `work` runs, the package checks that the tenant is still the one being set up, at
    /// the same database, and that this recipe is still the one that started. If anything has
    /// changed, the provisioning stops, and `work` doesn't run.
    ///
    /// A worker can crash after `work` is done and before its result is kept, so make `work`
    /// safe to run twice, or pass `laravel::workflow::current_step().key()` as an idempotency
    /// key to what it calls. Jobs it dispatches are refused until the tenant is ready, so
    /// dispatch follow-up work from [`Provision::on_ready`]. Don't spawn tasks that outlive the
    /// step: they'd go on running as the tenant whatever happens to its provisioning.
    pub fn step<T, F, Fut>(
        &self,
        name: impl Into<String>,
        work: F,
    ) -> Step<'a, BoxFuture<'a, Result<T>>>
    where
        F: FnOnce() -> Fut + Send + 'a,
        Fut: Future<Output = Result<T>> + Send + 'a,
        T: Serialize + DeserializeOwned + Send + 'a,
    {
        let name = name.into();
        let target = self.target;
        let reserved = name.starts_with(RESERVED).then(|| name.clone());
        let work: BoxFuture<'a, Result<T>> = Box::pin(async move {
            if let Some(name) = reserved {
                return Err(workflow::fatal(laravel::Error::msg(format!(
                    "`{name}` can't name a provisioning step: names starting with `{RESERVED}` are the \
                     package's own"
                ))));
            }
            let tenancy = Tenancy::resolve().await;
            let tenant = verify(&tenancy, target).await?;
            let bound = tenancy.bound(&tenant).await?;

            // Called inside the tenant's scope, so everything `work` builds is the tenant's.
            scope::enter(bound, async move { work().await }).await
        });

        self.run.step(name, work)
    }

    /// The key of the tenant being set up.
    #[must_use]
    pub fn tenant_key(&self) -> &str {
        &self.target.key
    }
}

/// What the run's claim recorded: the provisioning, and the tenant and recipe it's for.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Target {
    operation: String,
    run: String,
    key: String,
    id: String,
    location: String,
    recipe: String,
    version: i64,
}

/// Checks that the run still owns the provisioning, that the tenant is the one it's for at the
/// place it was recorded at, and that the recipe hasn't changed, and returns the tenant with a
/// permit to bind it. Anything else stops the provisioning for good: a step never runs against a
/// tenant it wasn't started for.
async fn verify(tenancy: &Tenancy, target: &Target) -> Result<Entry> {
    let Some(recipe) = tenancy.provisioning else {
        return Err(workflow::fatal(not_turned_on(
            "provision_with::<..>",
            "provisioning",
        )));
    };
    let Some(record) = find("id", &target.operation).await? else {
        return Err(workflow::fatal(laravel::Error::msg(format!(
            "the provisioning of the tenant `{}` was deleted, as when the tenant is",
            target.key
        ))));
    };
    let problem = if record.run_id.as_deref() != Some(target.run.as_str()) {
        Some("another run owns its provisioning".to_owned())
    } else if record.state != State::Building {
        Some(format!("its provisioning is {}", record.state.as_str()))
    } else if record.tenant_id != target.id
        || record.tenant_key != target.key
        || record.location != target.location
    {
        Some("its provisioning is another tenant's now".to_owned())
    } else if record.recipe != recipe.name
        || record.version != i64::from(recipe.version)
        || target.recipe != recipe.name
        || target.version != i64::from(recipe.version)
    {
        Some(format!(
            "it's provisioned by version {} of the recipe `{}`, and this application has version {} of `{}`",
            record.version, record.recipe, recipe.version, recipe.name
        ))
    } else {
        // Read from the writer: a replica that's behind could still be missing a tenant that was
        // only just signed up, or have it at the place it was before it moved.
        let keyed = (tenancy.catalog.keyed)(target.key.clone()).await?;
        match keyed.as_slice() {
            [] => Some("it was deleted".to_owned()),
            [_, _, ..] => Some("more than one tenant has its key".to_owned()),
            [tenant] if !scope::same_id(&target.id, &tenant.id, tenant.ulid) => {
                Some("its key belongs to another tenant now".to_owned())
            }
            [tenant] if location(tenancy, tenant)? != record.location => {
                Some("its database moved".to_owned())
            }
            [tenant] => {
                let mut tenant = tenant.clone();
                tenant.permit = Some(Permit::Step {
                    operation: record.id.clone(),
                    run: target.run.clone(),
                });

                return Ok(tenant);
            }
        }
    };
    let why = problem.unwrap_or_default();
    stop(target).await?;

    Err(workflow::fatal(laravel::Error::msg(format!(
        "the provisioning of the tenant `{}` stopped: {why}",
        target.key
    ))))
}

/// Stops the provisioning when its run was started by another recipe, or another version of
/// it, than this application's.
async fn same_recipe(target: &Target, recipe: Recipe) -> Result<()> {
    if target.recipe == recipe.name && target.version == i64::from(recipe.version) {
        return Ok(());
    }
    stop(target).await?;

    Err(workflow::fatal(laravel::Error::msg(format!(
        "the provisioning of the tenant `{}` was started with version {} of the recipe `{}`, and \
         this application has version {} of `{}`",
        target.key, target.version, target.recipe, recipe.version, recipe.name
    ))))
}

/// Records that the provisioning stopped, so it's never made ready, even by a recipe that
/// carries on after the step's error.
async fn stop(target: &Target) -> Result<()> {
    scope::central(async {
        db::table(TABLE)
            .filter(col("id").eq(target.operation.as_str()))
            .filter(col("run_id").eq(target.run.as_str()))
            .filter(col("state").eq(State::Building.as_str()))
            .update(values! {
                state: State::Stopped.as_str(),
                updated_at: now(),
            })
            .await
            .map(drop)
    })
    .await
}

/// The package's workflow that provisions one tenant.
#[derive(Queueable)]
pub(crate) struct SetUpTenant {
    operation: String,
}

#[workflow(name = "tenancy.provision.v1")]
impl SetUpTenant {
    async fn handle(self, run: &Run, tenancy: Inject<Tenancy>) -> Result<()> {
        let Some(recipe) = tenancy.provisioning else {
            return Err(not_turned_on("provision_with::<..>", "provisioning"));
        };
        let operation = self.operation;
        let run_id = run.id().to_string();

        let claimed: Option<Target> = run
            .step("tenancy: claim", claim(operation, run_id, recipe))
            .await?;
        // Cancelled before this run claimed it: there's nothing to do, which isn't a failure.
        let Some(target) = claimed else {
            return Ok(());
        };
        run.step("tenancy: build", build(&target)).await?;
        // Checked before the recipe's steps replay what they saved: a new version of the recipe
        // might not read a value an old one saved, and would fail the run where it should stop
        // it. The step is named for the recipe and its version, so a run resumed by another
        // version finds nothing recorded under that name and checks again. It's a step because
        // a run may only write inside one.
        run.step(
            format!(
                "tenancy: recipe `{}` version {}",
                recipe.name, recipe.version
            ),
            same_recipe(&target, recipe),
        )
        .await?;
        (recipe.setup)(&Setup {
            run,
            target: &target,
        })
        .await?;
        run.step("tenancy: publish", publish(&target)).await?;
        run.step("tenancy: notify", async {
            NotifyReady {
                operation: target.operation.clone(),
            }
            .dispatch()
            .await
            .map(drop)
        })
        .await?;

        Ok(())
    }
}

/// Makes the run the provisioning's own, once. A second run for the same provisioning, or one
/// for a provisioning that was cancelled, stops here.
async fn claim(operation: String, run: String, recipe: Recipe) -> Result<Option<Target>> {
    let Some(record) = find("id", &operation).await? else {
        return Err(workflow::fatal(laravel::Error::msg(format!(
            "the provisioning `{operation}` was deleted, as when its tenant is"
        ))));
    };
    if record.state == State::Cancelled {
        return Ok(None);
    }
    // A run started before this one, cancelled before it claimed the provisioning, gave up its
    // unique key, which let this one start. The cancellation still stands.
    if record.state == State::Pending
        && record.run_id.is_none()
        && cancel_unclaimed(&record, now()).await?.is_some()
    {
        return Ok(None);
    }
    if record.recipe != recipe.name || record.version != i64::from(recipe.version) {
        let target = Target {
            operation: record.id.clone(),
            run: run.clone(),
            key: record.tenant_key.clone(),
            id: record.tenant_id.clone(),
            location: record.location.clone(),
            recipe: record.recipe.clone(),
            version: record.version,
        };
        scope::central(async {
            db::table(TABLE)
                .filter(col("id").eq(operation.as_str()))
                .filter(col("state").eq(State::Pending.as_str()))
                .update(values! {
                    state: State::Stopped.as_str(),
                    updated_at: now(),
                })
                .await
        })
        .await?;
        stop(&target).await?;

        return Err(workflow::fatal(laravel::Error::msg(format!(
            "the provisioning of the tenant `{}` was recorded for version {} of the recipe `{}`, and \
             this application has version {} of `{}`",
            record.tenant_key, record.version, record.recipe, recipe.version, recipe.name
        ))));
    }
    scope::central(async {
        db::table(TABLE)
            .filter(col("id").eq(operation.as_str()))
            .filter(col("state").is_in([State::Pending.as_str(), State::Building.as_str()]))
            .filter(db::any([
                col("run_id").is_null(),
                col("run_id").eq(run.as_str()),
            ]))
            .update(values! {
                run_id: run.as_str(),
                state: State::Building.as_str(),
                updated_at: now(),
            })
            .await
    })
    .await?;
    // Read back rather than counted: MySQL counts only the rows an update changes, and a claim
    // made again by the same run, as after a crash, changes nothing.
    let found = find("id", &operation).await?;
    if found
        .as_ref()
        .is_some_and(|found| found.state == State::Cancelled)
    {
        return Ok(None);
    }
    let claimed = found.is_some_and(|claimed| {
        claimed.state == State::Building && claimed.run_id.as_deref() == Some(run.as_str())
    });
    if !claimed {
        return Err(workflow::fatal(laravel::Error::msg(format!(
            "the provisioning of the tenant `{}` is {} by another run, or was cancelled",
            record.tenant_key,
            record.state.as_str()
        ))));
    }

    Ok(Some(Target {
        operation: record.id,
        run,
        key: record.tenant_key,
        id: record.tenant_id,
        location: record.location,
        recipe: record.recipe,
        version: record.version,
    }))
}

/// Creates and migrates the tenant's database, as the tenant being set up, then copies in the
/// synced records attached to it, so they're there for the recipe's steps. From here on, a
/// record attached or detached is brought up to date in the tenant as it happens.
async fn build(target: &Target) -> Result<()> {
    let tenancy = Tenancy::resolve().await;
    let tenant = verify(&tenancy, target).await?;
    tenancy.build(&tenant).await?;
    if !tenancy.synced.is_empty() {
        Box::pin(crate::sync::sync_tenant(&tenancy, &tenant, &tenancy.synced)).await?;
    }

    Ok(())
}

/// Refuses a provisioning a database it didn't make, holding what it didn't put there, before
/// anything runs on it. `new` is whether the call that built it just made it.
///
/// A tenant deleted without its database being dropped leaves it behind, recorded as belonging
/// to its primary key, and a tenant given the same primary key and key later would otherwise be
/// set up on the old tenant's data, and opened with it. A database this provisioning made is
/// recorded as made, so a run that crashed after making it, or a step done again, still finds it
/// its own. One that holds nothing but the record of whose it is was made by a run that crashed
/// before it could say so. Work without a provisioning's permit isn't judged here.
pub(crate) async fn own_database(tenancy: &Tenancy, tenant: &Entry, new: bool) -> Result<()> {
    let Some(Permit::Step { operation, run }) = &tenant.permit else {
        return Ok(());
    };
    let made = new
        || find("id", operation)
            .await?
            .is_some_and(|record| record.database_made_at.is_some())
        || tenancy.holds_only_its_identity(tenant).await?;
    if made {
        return scope::central(async {
            db::table(TABLE)
                .filter(col("id").eq(operation.as_str()))
                .filter(col("run_id").eq(run.as_str()))
                .filter(col("database_made_at").is_null())
                .update(values! { database_made_at: now() })
                .await
                .map(drop)
        })
        .await;
    }
    scope::central(async {
        db::table(TABLE)
            .filter(col("id").eq(operation.as_str()))
            .filter(col("run_id").eq(run.as_str()))
            .filter(col("state").eq(State::Building.as_str()))
            .update(values! {
                state: State::Stopped.as_str(),
                updated_at: now(),
            })
            .await
            .map(drop)
    })
    .await?;

    Err(workflow::fatal(laravel::Error::msg(format!(
        "the provisioning of the tenant `{}` stopped: its database was there already, holding \
         tables its provisioning didn't make, as a database left behind by a deleted tenant \
         given the same primary key does. Drop the database, delete the tenant and sign it up \
         again",
        tenant.key
    ))))
}

/// Makes the tenant ready. Done again for the same run, as when the run crashed after this step
/// and before it was recorded, it's done already.
async fn publish(target: &Target) -> Result<()> {
    let tenancy = Tenancy::resolve().await;
    if let Some(record) = find("id", &target.operation).await?
        && record.state == State::Ready
        && record.run_id.as_deref() == Some(target.run.as_str())
    {
        return Ok(());
    }
    let tenant = verify(&tenancy, target).await?;
    // Migrated to what this application has: a tenant migration deployed after the tenant's
    // database was built, while a retry waited, would otherwise open it without it, as the
    // build step isn't run again.
    tenancy.migrate(&tenant, |_| {}).await?;
    // Counted before the copies are put right, so a change made since, even one delivered
    // somewhere else and gone, keeps the tenant closed.
    let revision = revision_of(&target.operation).await?;
    if !tenancy.synced.is_empty() {
        // Every synced copy is put right before the tenant opens: a change whose copy couldn't
        // be made when it happened, or whose delivery was lost, would otherwise open with it, as
        // the build step that copied them in isn't run again on a retry.
        Box::pin(crate::sync::sync_tenant(&tenancy, &tenant, &tenancy.synced)).await?;
    }
    // An error is retried: copies put right since, for one, let the next try open it.
    let opened = apart(make_ready(target.clone(), tenant, revision)).await?;
    let Some(outcome) = opened else {
        // Cancelled with `workflow:cancel` as it was made ready: recorded so, and left closed.
        return Ok(());
    };
    match outcome {
        Outcome::Opened => Ok(()),
        Outcome::Resync => Err(laravel::Error::msg(format!(
            "the tenant `{}` had synced records changed while it was made ready, so it stays \
             closed until they're put right again",
            target.key
        ))),
        Outcome::Changed => Err(workflow::fatal(laravel::Error::msg(format!(
            "the provisioning of the tenant `{}` changed while it was being made ready",
            target.key
        )))),
    }
}

/// Runs `work` on a task of its own, which stops if the caller is dropped. The workflow engine
/// stops polling a step while it renews the run's lease, and the renewal waits for the lock
/// [`make_ready`] holds on the run's row: on the step's own task, each would wait for the other.
async fn apart<T: Send + 'static>(
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    struct AbortOnDrop(tokio::task::AbortHandle);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let handle = laravel::task::spawn(work);
    let _abort = AbortOnDrop(handle.abort_handle());
    handle
        .await
        .map_err(|error| laravel::Error::msg(format!("making the tenant ready stopped: {error}")))?
}

/// Makes the tenant ready, as `target`'s run, unless the run was cancelled, which it records as
/// the provisioning's cancellation instead, returning `None`. The run's row in the workflow store
/// is locked first: `workflow:cancel` changes that row before it tells the package, so a
/// cancellation that comes while the tenant is made ready is either seen here or waits until
/// the tenant is ready, and the tenant is never made ready under a run already cancelled.
async fn make_ready(target: Target, tenant: Entry, revision: i64) -> Result<Option<Outcome>> {
    let tenancy = Tenancy::resolve().await;
    let (connection, table) = {
        let config = laravel::config();
        let Some(WorkflowStore::Database(store)) =
            config.workflow.stores.get(&config.workflow.default)
        else {
            return Err(laravel::Error::msg(format!(
                "provisioning keeps each tenant's setup in a workflow run, so the default workflow \
                 store, `{}`, must be a `database` store",
                config.workflow.default
            )));
        };
        (store.connection.clone(), store.runs_table.clone())
    };
    let opening = Opening::Publish {
        operation: &target.operation,
        run: &target.run,
    };
    let check = async |locked: bool| -> Result<Option<Outcome>> {
        let connection = match &connection {
            Some(name) => db::connection(name)?,
            None => db::default_connection()?,
        };
        let mut query = connection
            .table(table.as_str())
            .filter(col("id").eq(target.run.as_str()));
        if locked {
            query = query.lock_for_update();
        }
        let rows = query.into_query().use_write_connection().select().await?;
        let status = rows
            .first()
            .map(|row| row.try_get::<String>("status"))
            .transpose()?;
        if status.as_deref() == Some(workflow::Status::Cancelled.as_str()) {
            db::table(TABLE)
                .filter(col("id").eq(target.operation.as_str()))
                .filter(col("state").eq(State::Building.as_str()))
                .filter(col("run_id").eq(target.run.as_str()))
                .update(values! {
                    state: State::Cancelled.as_str(),
                    updated_at: now(),
                })
                .await?;
            return Ok(None);
        }
        Box::pin(open_tenant(&tenancy, &tenant, opening, revision))
            .await
            .map(Some)
    };
    scope::central(async {
        let store = match &connection {
            Some(name) => db::connection(name)?,
            None => db::default_connection()?,
        };
        let central = store.name() == scope::central_connection();
        // SQLite has no row locks: a transaction holds the whole file. Two connections may name
        // the same file, and a transaction on each would wait for the other, so a store on
        // another connection is read without one.
        if store.driver() == db::Driver::Sqlite && !central {
            return check(false).await;
        }
        store.transaction(async |_| check(true).await).await
    })
    .await
}

/// How many changes to the tenant's attachments the provisioning `operation` has counted.
async fn revision_of(operation: &str) -> Result<i64> {
    Ok(find("id", operation)
        .await?
        .map_or(0, |record| record.sync_revision))
}

/// How a tenant is opened to ordinary work.
#[derive(Clone)]
enum Opening<'a> {
    /// The run `run` of the provisioning `operation` marks it ready.
    Publish { operation: &'a str, run: &'a str },
    /// A ready tenant's provisioning `operation`, recorded at the database `from`, is moved to
    /// the one the tenant is at now.
    Relocate { operation: String, from: String },
    /// A ready tenant's provisioning `operation`, at the database it records, whose copies were
    /// brought up to date somewhere else meanwhile, or that `provisioning:adopt` has just
    /// recorded, is opened once they're put right here.
    Reconcile { operation: String },
}

impl Opening<'_> {
    fn operation(&self) -> &str {
        match self {
            Self::Publish { operation, .. } => operation,
            Self::Relocate { operation, .. } | Self::Reconcile { operation } => operation,
        }
    }
}

/// What [`open_tenant`] did.
enum Outcome {
    Opened,
    /// Nothing to open: the provisioning changed meanwhile.
    Changed,
    /// A change to the tenant's attachments was counted since `revision`: its copies are put
    /// right again before it opens.
    Resync,
}

/// Opens the tenant to ordinary work, after checking it in the same central transaction that
/// makes it ready: its row, locked, is still the tenant's, under its key, at the database that
/// was built; its provisioning, locked next, has counted no change to its attachments since
/// `revision`, read before its copies were put right; and every attachment it has of a synced
/// record, locked last, has its copy in place. Nothing can then move it, replace it, or detach a
/// record from it between the checks and the write, and a change made and delivered somewhere
/// else since the copies were put right, which leaves no attachment behind, is still seen.
async fn open_tenant(
    tenancy: &Tenancy,
    tenant: &Entry,
    opening: Opening<'_>,
    revision: i64,
) -> Result<Outcome> {
    let checked = location(tenancy, tenant)?;
    scope::central(async {
        db::transaction(async |_| {
            let locked = (tenancy.catalog.locked_by_id)(tenant.id.clone())
                .await?
                .filter(|found| scope::same_id(&tenant.id, &found.id, found.ulid));
            let changed = match &locked {
                None => Some("it was deleted"),
                Some(locked) if locked.key != tenant.key => Some("its key changed"),
                Some(locked) if location(tenancy, locked)? != checked => {
                    Some("its database moved")
                }
                Some(_) => None,
            };
            if let Some(changed) = changed {
                return Err(laravel::Error::msg(format!(
                    "the tenant `{}` changed while it was made ready, so it stays closed: {changed}",
                    tenant.key
                )));
            }
            // The primary key as the row has it, which a ULID's case may differ from.
            let persisted = locked.map_or_else(|| tenant.id.clone(), |locked| locked.id);
            let Some(record) = find_locked("id", opening.operation()).await? else {
                return Ok(Outcome::Changed);
            };
            if record.sync_revision != revision {
                return Ok(Outcome::Resync);
            }
            if !tenancy.synced.is_empty()
                && crate::sync::outstanding(tenant, &tenancy.synced).await?
            {
                return Err(laravel::Error::msg(format!(
                    "the tenant `{}` has synced records changed while it was made ready, so it \
                     stays closed: retry its provisioning",
                    tenant.key
                )));
            }
            let now = now();
            let written = match opening {
                Opening::Publish { operation, run } => {
                    let written = db::table(TABLE)
                        .filter(col("id").eq(operation))
                        .filter(col("run_id").eq(run))
                        .filter(col("state").eq(State::Building.as_str()))
                        .update(values! {
                            state: State::Ready.as_str(),
                            notified_at: None::<i64>,
                            dispatched_at: now,
                            updated_at: now,
                        })
                        .await?;
                    // Recorded in the transaction that makes the tenant ready, so the two commit
                    // or roll back together. Only the run that made it ready records it: a
                    // replay, or a tenant ready already, writes nothing above.
                    if written > 0 {
                        crate::lifecycle::record(&crate::lifecycle::Fact {
                            kind: crate::lifecycle::Kind::Ready,
                            operation: operation.to_owned(),
                            tenant_id: persisted.clone(),
                            tenant_key: tenant.key.clone(),
                            location: checked.clone(),
                            source: crate::lifecycle::Source::Recipe,
                        })
                        .await?;
                    }

                    written
                }
                Opening::Relocate { operation, from } => {
                    db::table(TABLE)
                        .filter(col("id").eq(operation.as_str()))
                        .filter(col("state").eq(State::Ready.as_str()))
                        .filter(col("location").eq(from.as_str()))
                        .filter(col("tenant_key").eq(tenant.key.as_str()))
                        .update(values! {
                            location: checked.as_str(),
                            unsynced_at: None::<i64>,
                            // An `on_ready` that hasn't run was meant for the database the
                            // tenant was set up in. Its setup never ran at this one, so it
                            // doesn't run here.
                            notified_at: now,
                            updated_at: now,
                        })
                        .await?
                }
                Opening::Reconcile { operation } => {
                    db::table(TABLE)
                        .filter(col("id").eq(operation.as_str()))
                        .filter(col("state").eq(State::Ready.as_str()))
                        .filter(col("location").eq(checked.as_str()))
                        .filter(col("tenant_key").eq(tenant.key.as_str()))
                        .update(values! {
                            unsynced_at: None::<i64>,
                            updated_at: now,
                        })
                        .await?
                }
            };

            Ok(if written > 0 {
                Outcome::Opened
            } else {
                Outcome::Changed
            })
        })
        .await
    })
    .await
}

/// Runs the recipe's `on_ready` for a tenant that's just become ready.
#[derive(Queueable)]
pub(crate) struct NotifyReady {
    operation: String,
}

#[job(name = "tenancy.provision.notify", tries = 3, backoff = [10.seconds(), 1.minutes()])]
impl NotifyReady {
    async fn handle(self) -> Result<()> {
        Box::pin(notify(&self.operation)).await
    }
}

async fn notify(operation: &str) -> Result<()> {
    // The tenant's `TenantReady` event is delivered first, whatever happens to `on_ready`: the
    // two are retried apart, so neither one's failure holds the other up.
    crate::lifecycle::wake(crate::lifecycle::Kind::Ready, operation.to_owned()).await;
    let tenancy = Tenancy::resolve().await;
    let Some(recipe) = tenancy.provisioning else {
        return Err(not_turned_on("provision_with::<..>", "provisioning"));
    };
    let Some(record) = find("id", operation).await? else {
        // The tenant was deleted since.
        return Ok(());
    };
    if record.state != State::Ready || record.notified_at.is_some() {
        return Ok(());
    }
    if record.recipe != ADOPTED {
        // Read from the writer, and checked to be the very tenant: MySQL can answer a lookup of
        // the primary key `AbC` with a later tenant's `abc`, and a replica can be behind.
        let tenant = (tenancy.catalog.fresh_by_id)(record.tenant_id.clone())
            .await?
            .filter(|tenant| scope::same_id(&record.tenant_id, &tenant.id, tenant.ulid));
        let Some(mut tenant) = tenant else {
            // The tenant's row went without its model's events, which forget its provisioning.
            // This provisioning alone: a tenant given the primary key since may have one of its
            // own by now.
            return scope::central(async {
                db::table(TABLE)
                    .filter(col("id").eq(record.id.as_str()))
                    .filter(col("tenant_id").eq(record.tenant_id.as_str()))
                    .delete()
                    .await
                    .map(drop)
            })
            .await;
        };
        if location(&tenancy, &tenant)? != record.location {
            // Not where it was set up: another tenant given its primary key without its model's
            // events, or a database moved since, neither of which this `on_ready` was meant for.
            laravel::report(laravel::Error::msg(format!(
                "the tenant `{}` isn't in the database it was set up in, so its `on_ready` didn't run",
                tenant.key
            )));
        } else if record.recipe == recipe.name && record.version == i64::from(recipe.version) {
            // Bound to this provisioning, so a tenant that took the primary key since, whose
            // provisioning is another, isn't told it's ready by this one's job.
            tenant.permit = Some(Permit::Notify {
                operation: record.id.clone(),
            });
            let bound = tenancy.bound(&tenant).await?;
            // Read again once bound: binding can wait for a free pool, and meanwhile the tenant
            // may have been deleted, moved or renamed, or its provisioning forgotten.
            let Some(latest) = (tenancy.catalog.fresh_by_id)(record.tenant_id.clone())
                .await?
                .filter(|latest| scope::same_id(&record.tenant_id, &latest.id, latest.ulid))
            else {
                // Deleted since, as above.
                return Ok(());
            };
            if !tenant.same_target(&latest) {
                return Err(laravel::Error::msg(format!(
                    "the tenant `{}` changed while its `on_ready` waited to start, so it will be \
                     tried again as the tenant is now",
                    tenant.key
                )));
            }
            Box::pin(scope::central_read(admit(&tenancy, &tenant))).await??;
            // The tenant's key now, which a rename since it was set up may have changed, and
            // which may have been given to another tenant since.
            let provisioned = Provisioned {
                id: record.id.clone(),
                key: tenant.key.clone(),
            };
            let on_ready = recipe.on_ready;
            // Called inside the tenant's scope, so everything it builds, even before it's
            // awaited, is the tenant's.
            scope::enter(bound, async move { on_ready(provisioned).await }).await?;
        } else {
            // Set up by steps this application no longer has, so this `on_ready` may not fit it.
            laravel::report(laravel::Error::msg(format!(
                "the tenant `{}` was set up by version {} of the recipe `{}`, and this application has \
                 version {} of `{}`, so its `on_ready` didn't run",
                tenant.key, record.version, record.recipe, recipe.version, recipe.name
            )));
        }
    }

    scope::central(async {
        db::table(TABLE)
            .filter(col("id").eq(record.id.as_str()))
            .filter(col("notified_at").is_null())
            .update(values! { notified_at: now() })
            .await
            .map(drop)
    })
    .await
}

/// What `provisioning:dispatch` did.
#[derive(Debug, Default)]
pub(crate) struct Dispatched {
    pub started: usize,
    pub notified: usize,
}

/// Starts the provisionings whose start was lost, as when a process stopped between the commit
/// that recorded them and the push of their run, unchanged for `after` seconds, so a start on
/// its way isn't made twice. Dispatches `on_ready` again for ready tenants it hasn't finished
/// for in `notify_after` seconds, which leaves time for the job's own retries.
pub(crate) async fn dispatch(after: i64, notify_after: i64) -> Result<Dispatched> {
    if Tenancy::resolve().await.provisioning.is_none() {
        return Err(not_turned_on(
            "provision_with::<..>",
            "provisioning:dispatch",
        ));
    }
    let mut dispatched = Dispatched::default();
    let before = now().saturating_sub(after);
    let notify_before = now().saturating_sub(notify_after);
    for record in stale(State::Pending, before, col("run_id").is_null()).await? {
        // A run cancelled before it claimed the provisioning has given up its unique key, and
        // a new one would set the tenant up after all.
        if cancel_unclaimed(&record, now()).await?.is_some() {
            continue;
        }
        // Sent to the back, so one whose run is already waiting doesn't keep the provisionings
        // behind it from being looked at. Two dispatches may both get here: the unique key
        // holds back a second run while one is under way.
        if !touch(&record).await? {
            continue;
        }
        if matches!(start(&record).await?, Started::New(_)) {
            dispatched.started += 1;
        }
    }
    for record in stale(State::Ready, notify_before, col("notified_at").is_null()).await? {
        // Another dispatch got to it first.
        if !touch(&record).await? {
            continue;
        }
        scope::central(
            NotifyReady {
                operation: record.id,
            }
            .dispatch()
            .into_future(),
        )
        .await?;
        dispatched.notified += 1;
    }

    Ok(dispatched)
}

/// Records the tenant, made before provisioning was turned on, as ready, once its database is
/// checked to be its own and built. Returns `false` for a tenant that has a provisioning already.
pub(crate) async fn adopt(tenancy: &Tenancy, tenant: &Entry) -> Result<bool> {
    if tenancy.provisioning.is_none() {
        return Err(not_turned_on("provision_with::<..>", "provisioning:adopt"));
    }
    // From the writer: a replica that's behind could still have the tenant at a database it has
    // since moved from, built and checked there, while the one it has now isn't.
    let tenant = &written(tenancy, tenant).await?;
    refuse_padded(tenancy, tenant, "be adopted")?;
    crate::lifecycle::refuse_retired(tenancy, tenant, "be adopted").await?;
    // A ready tenant whose database moved since is checked where it is now, and its
    // provisioning moved with it. Any other tenant that has a provisioning is left to it, and so
    // is one with a provisioning left under its primary key by another tenant: that one was set
    // up for someone else.
    let found = match find("tenant_id", &tenant.id).await? {
        Some(record) => Some(settle(record).await?),
        None => None,
    };
    // An `on_ready` that hasn't run doesn't run at a database the tenant moved to.
    let mut held_back = false;
    let opening = match found {
        // Recorded below, once its database is found built.
        None => None,
        Some(record)
            if record.state == State::Ready
                && record.tenant_key == tenant.key
                && record.location != location(tenancy, tenant)? =>
        {
            held_back = record.notified_at.is_none();
            Some(Opening::Relocate {
                operation: record.id,
                from: record.location,
            })
        }
        Some(record)
            if record.state == State::Ready
                && record.tenant_key == tenant.key
                && record.unsynced_at.is_some() =>
        {
            Some(Opening::Reconcile {
                operation: record.id,
            })
        }
        Some(record) if record.tenant_key != tenant.key => {
            return Err(laravel::Error::msg(format!(
                "the provisioning `{}` under the primary key of `{}` was recorded under the key \
                 `{}`. If the tenant was renamed without `tenant.rename(..)`, give it its old key \
                 back, then rename it with `tenant.rename(..)`. If it was left by a tenant removed \
                 without its model's events, delete that row from `{TABLE}` once you're sure \
                 it's done with, then adopt this tenant",
                record.id, tenant.key, record.tenant_key
            )));
        }
        Some(record) if matches!(record.state, State::Stopped | State::Cancelled) => {
            return Err(laravel::Error::msg(format!(
                "the provisioning of the tenant `{}` is {}, so it stays closed and can't be \
                 adopted: drop its database, delete the tenant and sign it up again",
                tenant.key,
                record.state.as_str()
            )));
        }
        Some(_) => return Ok(false),
    };
    let mut checked = tenant.clone();
    checked.permit = Some(match &opening {
        Some(Opening::Relocate { operation, .. } | Opening::Reconcile { operation }) => {
            Permit::Relocate {
                operation: operation.clone(),
            }
        }
        _ => Permit::Adopt,
    });
    // Connecting to a SQLite file that isn't there would make it.
    let database = tenancy.database(tenant)?;
    if tenancy.sqlite_file_missing(tenant, &database)? || !tenancy.is_built(&checked).await? {
        return Err(laravel::Error::msg(match opening {
            None => format!(
                "the tenant `{}` has no built database of its own, so it can't be adopted: \
                 provision it with `tenant.provision()` instead",
                tenant.key
            ),
            // Set up already: provisioning it again isn't possible, and would set up nothing
            // that's missing.
            Some(_) => format!(
                "the tenant `{}` has no built database where it is now, so it stays closed: \
                 restore and migrate its database there, then run `provisioning:adopt` again",
                tenant.key
            ),
        }));
    }
    let opening = match opening {
        Some(opening) => opening,
        None => match record_adopted(tenancy, tenant).await? {
            Some(operation) => Opening::Reconcile { operation },
            // Adopted, or provisioned, by someone else meanwhile.
            None => return Ok(false),
        },
    };

    for _ in 0..ADOPT_TRIES {
        // Counted before the copies are put right, so a change made since, even one delivered
        // somewhere else and gone by the time it opens, has them put right again.
        let revision = revision_of(opening.operation()).await?;
        // Records attached or detached while it was closed are put right before it opens.
        if !tenancy.synced.is_empty() {
            let mut syncing = tenant.clone();
            syncing.permit = Some(Permit::Sync);
            Box::pin(crate::sync::sync_tenant(tenancy, &syncing, &tenancy.synced)).await?;
        }
        match open_tenant(tenancy, tenant, opening.clone(), revision).await? {
            Outcome::Opened => {
                if held_back {
                    laravel::report(laravel::Error::msg(format!(
                        "the tenant `{}` moved to another database before its `on_ready` ran, so \
                         it won't run: its setup never ran there",
                        tenant.key
                    )));
                }
                return Ok(true);
            }
            Outcome::Changed => return Ok(false),
            Outcome::Resync => {}
        }
    }

    Err(laravel::Error::msg(format!(
        "the tenant `{}` had synced records changed each time it was checked, so it stays \
         closed: run `provisioning:adopt` again",
        tenant.key
    )))
}

/// How many times `provisioning:adopt` puts a tenant's copies right, when its attachments keep
/// changing as it does, before it gives up and leaves the tenant closed.
const ADOPT_TRIES: usize = 3;

/// Records a ready provisioning for a tenant made before provisioning was turned on, marked as
/// having copies to put right, so it stays closed until they are, and every change to its
/// attachments from now on is counted against it. Returns its ID, or `None` when the tenant has a
/// provisioning already.
async fn record_adopted(tenancy: &Tenancy, tenant: &Entry) -> Result<Option<String>> {
    let id = laravel::str::ulid().to_string();
    let now = now();
    let location = location(tenancy, tenant)?;
    // The tenant's row stays locked until the record is in, so a rename or a move since it was
    // checked is refused here, and one after it moves the record with it.
    let written = scope::central(async {
        db::transaction(async |_| {
            let current = (tenancy.catalog.locked_by_id)(tenant.id.clone())
                .await?
                .filter(|current| scope::same_id(&tenant.id, &current.id, current.ulid));
            let unchanged = current
                .as_ref()
                .is_some_and(|current| tenant.same_target(current));
            if !unchanged {
                return Err(laravel::Error::msg(format!(
                    "the tenant `{}` was renamed, moved or deleted while it was checked, so it \
                     stays closed: run `provisioning:adopt` again",
                    tenant.key
                )));
            }
            crate::lifecycle::refuse_retired_locked(tenancy, tenant, "be adopted").await?;
            insert_adopted(&id, tenant, &location, now).await
        })
        .await
    })
    .await?;

    Ok((written > 0).then_some(id))
}

/// Inserts the ready provisioning `provisioning:adopt` records for `tenant`, unless it has one.
async fn insert_adopted(id: &str, tenant: &Entry, location: &str, now: i64) -> Result<u64> {
    scope::central(async {
        db::table(TABLE)
            .insert_or_ignore([values! {
                id: id,
                tenant_id: tenant.id.as_str(),
                tenant_key: tenant.key.as_str(),
                location: location,
                recipe: ADOPTED,
                version: 0_i64,
                state: State::Ready.as_str(),
                notified_at: now,
                unsynced_at: now,
                dispatched_at: now,
                created_at: now,
                updated_at: now,
            }])
            .await
    })
    .await
}

/// The tenant as the writer has it now: the one tenant with `tenant`'s key, which must have
/// `tenant`'s primary key.
async fn written(tenancy: &Tenancy, tenant: &Entry) -> Result<Entry> {
    let keyed = (tenancy.catalog.keyed)(tenant.key.clone()).await?;
    match keyed.as_slice() {
        [found] if scope::same_id(&tenant.id, &found.id, found.ulid) => Ok(found.clone()),
        [] => Err(laravel::Error::msg(format!(
            "the tenant `{}` was deleted",
            tenant.key
        ))),
        [_] => Err(laravel::Error::msg(format!(
            "the key `{}` belongs to another tenant now",
            tenant.key
        ))),
        _ => Err(laravel::Error::msg(format!(
            "more than one tenant has the key `{}`",
            tenant.key
        ))),
    }
}

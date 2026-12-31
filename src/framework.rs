//! The things this package needs that Laravel doesn't export to packages yet.
//!
//! The database helpers here reach into `laravel-rust-database`, a crate Laravel marks as internal. That is
//! why `Cargo.toml` accepts only the framework versions the tests have passed on. Nothing outside this module touches
//! the internal crate, so recheck this file and the optional queue component on framework upgrades.

use laravel::Result;
use laravel::context::Context;
use laravel::db::{Connection, Migrations};
use laravel::http::Response;
use laravel_internals::context::{InContext, Internals as _};
use laravel_internals::db::migrations::schema_dump;
pub(crate) use laravel_internals::db::migrations::schema_dump::SchemaFile;
use laravel_internals::db::migrations::{MigrationsInternals as _, Migrator};
use laravel_internals::db::seeders::SeedersInternals as _;

/// The current context's own `T`, created the first time it's asked for.
///
/// Tasks spawned with `laravel::task::spawn` share their parent's context, so they share this value.
pub(crate) fn local<T: Default + Send + Sync + 'static>(context: &Context) -> std::sync::Arc<T> {
    context.local::<T>()
}

/// A new context of the same application, with no request, values, memos, or transaction.
pub(crate) fn fresh(context: &Context) -> Context {
    context.of_application()
}

/// As [`fresh`], but still in the context's database transactions, so the package's own reads
/// see what the caller's transaction wrote.
pub(crate) fn fresh_in_transaction(context: &Context) -> Context {
    context.fresh()
}

/// Calls `f` with the application's routes, as `route:list` shows them, with each route's
/// middleware. `None` outside the application's context. Laravel keeps the table in every
/// context, for building URLs, and panics if it's missing, which stops the request rather than
/// letting it through.
pub(crate) fn with_routes<R>(f: impl FnOnce(&laravel::routing::RouteTable) -> R) -> Option<R> {
    let context = Context::current()?;

    Some(f(context.part::<laravel::routing::RouteTable>()))
}

/// A refreshed test holds the central database in a transaction outside the test's own.
pub(crate) fn refreshing_database() -> bool {
    Context::current().is_some_and(|context| {
        context
            .services()
            .built::<laravel_internals::db::migrations::refresh::RefreshDatabase>()
            .is_some()
    })
}

/// A snapshot of everything a job or workflow would carry, including the caller's locale.
pub(crate) struct Values(std::sync::Arc<laravel_internals::context::Values>);

type Map = serde_json::Map<String, serde_json::Value>;

pub(crate) fn values(context: &Context) -> Values {
    Values(context.values())
}

impl Values {
    pub(crate) fn hidden(&self) -> &Map {
        &self.0.hidden
    }

    /// Change just the tenant entries, leaving the caller's snapshot alone.
    pub(crate) fn restore(mut self, context: &Context, edit: impl FnOnce(&mut Map, &mut Map)) {
        let values = std::sync::Arc::make_mut(&mut self.0);
        edit(&mut values.logged, &mut values.hidden);
        context.restore_values(self.0);
    }
}

/// The name of the job Laravel queues to advance a workflow run. Laravel doesn't export it.
pub(crate) const WORKFLOW_ADVANCE: &str = "laravel.workflow.advance.v1";

/// The name a tenant schema dump is kept under, as a connection's is: `tenant-schema.sql`.
pub(crate) const TENANT_DUMP: &str = "tenant";

/// The tenant schema dump: the one compiled in with `schema!`, or else
/// `database/schema/tenant-schema.sql` under the base path. `None` when there's neither.
pub(crate) async fn tenant_dump() -> Result<Option<SchemaFile>> {
    let Ok(dumps) = laravel::resolve::<laravel::db::SchemaDumps>().await else {
        return Ok(None);
    };

    dumps.for_connection(TENANT_DUMP, &laravel::config().app.base_path)
}

/// Writes the schema of `connection`'s database to `path`, with the rows of its `migrations`
/// table and no other rows.
pub(crate) async fn dump(connection: &Connection, path: &std::path::Path) -> Result<()> {
    schema_dump::dump(connection, path, true).await
}

/// Whether every one of `migrations` has run on `connection`'s database.
pub(crate) async fn is_migrated(connection: Connection, migrations: &Migrations) -> Result<bool> {
    let migrator = Migrator {
        connection,
        migrations,
    };
    let ran: std::collections::BTreeSet<String> = migrator
        .ran()
        .await?
        .into_iter()
        .map(|ran| ran.name)
        .collect();

    Ok(migrations.by_name().keys().all(|name| ran.contains(*name)))
}

/// The names of `migrations`, in the order they run.
pub(crate) fn migration_names(migrations: &Migrations) -> Vec<String> {
    migrations
        .by_name()
        .into_keys()
        .map(str::to_owned)
        .collect()
}

/// Whether any migration has run on `connection`'s database.
pub(crate) async fn has_run(connection: Connection, migrations: &Migrations) -> Result<bool> {
    Migrator {
        connection,
        migrations,
    }
    .has_run()
    .await
}

/// Builds `connection`'s database from `dump`.
pub(crate) async fn load_schema(
    connection: Connection,
    migrations: &Migrations,
    dump: &SchemaFile,
) -> Result<()> {
    Migrator {
        connection,
        migrations,
    }
    .load_schema(dump)
    .await
}

/// Runs the migrations that haven't run on `connection` yet, and returns how many ran.
pub(crate) async fn migrate(
    connection: Connection,
    migrations: &Migrations,
    starting: impl FnMut(&str),
) -> Result<usize> {
    Migrator {
        connection,
        migrations,
    }
    .migrate(starting)
    .await
}

/// Finds the `M` whose route key is `key`.
pub(crate) async fn find_by_route_key<M: laravel::model::Model>(key: String) -> Result<Option<M>> {
    laravel::model::__find_by_route_key::<M>(key).await
}

/// Finds the `M` whose primary key is `key`.
pub(crate) async fn find<M: laravel::model::Model>(key: M::Key) -> Result<Option<M>> {
    laravel::model::__query::<M>()
        .filter(M::META.key.eq(key))
        .first()
        .await
}

/// Hydrates a tenant from a joined writer row with the connection a model query records.
pub(crate) fn tenant_from_row<M: laravel::model::Model>(row: &laravel::db::Row) -> Result<M> {
    let mut model = M::from_row(row)?;
    if let Some(connection) = M::META.connection {
        model.__read_from(&std::sync::Arc::from(connection));
    }
    Ok(model)
}

/// Finds the `M` whose primary key is `key`, read from the writer: a replica that's behind could
/// still be missing a row that was only just saved, or have one that was just deleted.
pub(crate) async fn find_fresh<M: laravel::model::Model>(key: M::Key) -> Result<Option<M>> {
    Ok(laravel::model::__query::<M>()
        .filter(M::META.key.eq(key))
        .use_write_connection()
        .get()
        .await?
        .into_iter()
        .next())
}

/// Returns the `M` whose primary key is `key`, with its row locked until the current transaction
/// ends.
pub(crate) async fn find_locked<M: laravel::model::Model>(key: M::Key) -> Result<Option<M>> {
    Ok(laravel::model::__query::<M>()
        .filter(M::META.key.eq(key))
        .lock_for_update()
        .get()
        .await?
        .into_iter()
        .next())
}

/// As [`find_locked`], but `None` at once when another transaction holds a lock on the row,
/// instead of waiting for it. Laravel's own database queue needs the same MySQL 8.0 or MariaDB
/// 10.6.
pub(crate) async fn find_locked_skipping<M: laravel::model::Model>(
    key: M::Key,
) -> Result<Option<M>> {
    Ok(laravel::model::__query::<M>()
        .filter(M::META.key.eq(key))
        .lock_for_update()
        .skip_locked()
        .get()
        .await?
        .into_iter()
        .next())
}

/// Returns the `M` whose primary key is `key`, with a shared lock on its row until the current
/// transaction ends: what's committed now, which nothing can change before the transaction ends.
pub(crate) async fn find_shared<M: laravel::model::Model>(key: M::Key) -> Result<Option<M>> {
    Ok(laravel::model::__query::<M>()
        .filter(M::META.key.eq(key))
        .shared_lock()
        .get()
        .await?
        .into_iter()
        .next())
}

/// `model`'s row as it's committed now, locked until the current transaction ends, or `None`
/// once it's deleted.
pub(crate) async fn locked_row<M: laravel::model::Model>(model: &M) -> Result<Option<M>> {
    find_locked::<M>(M::META.key.get(model).clone()).await
}

/// `model`'s row, read from the writer, or `None` once it's deleted.
pub(crate) async fn fresh_row<M: laravel::model::Model>(model: &M) -> Result<Option<M>> {
    find_fresh::<M>(M::META.key.get(model).clone()).await
}

/// How many rows of `M` have `key` in their route key column, read from the writer, locked.
pub(crate) async fn count_with_route_key<M: laravel::model::Model>(key: &str) -> Result<u64> {
    let rows: Vec<(String,)> = laravel::db::table(M::META.table)
        .select([M::META.route_key])
        .filter(laravel::db::col(M::META.route_key).eq(key))
        .use_write_connection()
        .lock_for_update()
        .get()
        .await?;

    Ok(rows.len() as u64)
}

/// Writes `key` into the route key column of `model`'s row, if that column still holds
/// `previous`, with a query: no hook runs and no event is dispatched. Returns the rows written.
pub(crate) async fn write_route_key<M: laravel::model::Model>(
    model: &M,
    previous: &str,
    key: &str,
) -> Result<u64> {
    laravel::db::table(M::META.table)
        .filter(is_row_of(model))
        .filter(laravel::db::col(M::META.route_key).eq(previous))
        .update(laravel::db::Values::new().set(M::META.route_key, key))
        .await
}

/// Saves `after`, `before`'s row read again since a query changed it, as an update of `before`:
/// the model's `updating` hook runs, the update writes the columns that differ and `updated_at`,
/// and `Updated` is dispatched with `before`'s values as the old ones, as if `before` had been
/// updated through the model.
#[track_caller]
pub(crate) fn save_from<'a, M: laravel::model::Model>(
    after: &'a mut M,
    before: &M,
) -> impl Future<Output = Result<()>> + Send + 'a {
    let location = std::panic::Location::caller();
    let key = M::META.key.get(after).clone();
    let before = before.__without_relations();

    laravel_internals::model::save(after, key, before, Vec::new(), location)
}

/// Returns every `M` whose text `column` holds `value`, read from the writer: a replica that's
/// behind could leave out a row that was only just saved.
pub(crate) async fn where_text<M: laravel::model::Model>(
    column: &'static str,
    value: String,
) -> Result<Vec<M>> {
    let column = laravel::db::col(format!("{}.{column}", M::META.table));

    laravel::model::__query::<M>()
        .filter(column.eq(value))
        .use_write_connection()
        .get()
        .await
}

/// Returns every `M` whose route key is `key`, read from the writer. There's more than one when
/// the route key's column has no unique index.
pub(crate) async fn where_route_key<M: laravel::model::Model>(key: String) -> Result<Vec<M>> {
    let column = laravel::db::col(format!("{}.{}", M::META.table, M::META.route_key));

    laravel::model::__query::<M>()
        .filter(column.eq(key))
        .use_write_connection()
        .get()
        .await
}

/// Returns every `M`, by primary key, read from the writer: a replica that's behind could leave
/// out a row saved a moment ago, and a deploy step that lists tenants must see every one. The
/// order keeps a staged rollout's groups the same from one run to the next.
pub(crate) async fn all<M: laravel::model::Model>() -> Result<Vec<M>> {
    laravel::model::__query::<M>()
        .order_by(M::META.key.asc())
        .use_write_connection()
        .get()
        .await
}

/// The key of `model`, as text: how the package records a synced record outside its table.
pub(crate) fn key_text<M: laravel::model::Model>(model: &M) -> String {
    M::META.key.get(model).to_string()
}

/// Whether `M`'s primary key is a `laravel::str::Ulid`. Any other key, even text that happens to
/// look like a ULID, is told apart by case.
pub(crate) fn keyed_by_ulid<M: laravel::model::Model>() -> bool {
    std::any::TypeId::of::<M::Key>() == std::any::TypeId::of::<laravel::str::Ulid>()
}

/// Matches `model`'s row by its primary key.
pub(crate) fn is_row_of<M: laravel::model::Model>(model: &M) -> laravel::db::Condition {
    M::META.key.eq(M::META.key.get(model).clone())
}

/// Returns every `M` that matches `condition`, read from the writer.
pub(crate) async fn where_matches<M: laravel::model::Model>(
    condition: laravel::db::Condition,
) -> Result<Vec<M>> {
    laravel::model::__query::<M>()
        .filter(condition)
        .use_write_connection()
        .get()
        .await
}

/// `model`'s value for `column`.
pub(crate) fn value_of<M, T>(column: laravel::model::Column<M, T>, model: &M) -> &T {
    column.get(model)
}

/// Sets `model`'s value for `column`, without saving it.
pub(crate) fn set_value<M, T>(column: laravel::model::Column<M, T>, model: &mut M, value: T) {
    *column.__get_mut(model) = value;
}

/// Deletes `model`'s row.
pub(crate) async fn delete<M: laravel::model::Model>(model: M) -> Result<()> {
    laravel::model::__delete(model).await
}

/// Runs `future` in the current context with a finish queue of its own, then runs the
/// `context::on_finish` callbacks `future` registered, still in this context and on its database
/// connection.
///
/// Laravel runs a request's finish callbacks once the whole request is done, after the tenant's
/// middleware has returned to the central connection, and never runs the ones registered in a
/// context the package made itself. Run this way, a callback a tenant registers runs as that
/// tenant, and one registered in central work runs centrally. When `future` is dropped before it
/// finishes, its callbacks are dropped without running, as Laravel drops a cancelled request's.
pub(crate) fn finishing<F: Future>(future: F) -> impl Future<Output = F::Output> {
    // On the heap from the start, so the future that holds this one holds a pointer: a few
    // futures that start a context, nested, each holding the next, would otherwise outgrow a
    // thread's stack.
    let future = Box::pin(future);

    async move {
        let Some(context) = Context::current() else {
            return future.await;
        };
        let context = context.with_own_finish();
        let mut unfinished = Unfinished(Some(context.clone()));
        let output = Box::pin(context.clone().scope(future)).await;
        unfinished.0 = None;

        if let Some(drain) = context.finish() {
            // On a task of its own, which starts from the top of a thread's stack: the work ran
            // deep inside the request's middleware. The task shares the context, and the drain
            // puts itself back in it, on its database connection.
            if let Err(error) = laravel::task::spawn(drain).await {
                laravel::report(laravel::Error::msg(format!(
                    "the work's finish callbacks stopped: {error}"
                )));
            }
        }

        output
    }
}

/// Drops the unrun finish callbacks of work that was dropped before it finished.
struct Unfinished(Option<Context>);

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(context) = self.0.take() {
            context.close_finish();
        }
    }
}

/// Returns `response` with a body that's read in the current context, on its database connection.
pub(crate) fn read_body_in_current_context(mut response: Response) -> Response {
    let Some(context) = Context::current() else {
        return response;
    };
    let body = std::mem::take(response.body_mut());
    *response.body_mut() = InContext::wrap(body, context, tracing::Span::current());

    response
}

/// The seeder named `name`, or the default one when `name` is `None`.
pub(crate) fn find_seeder(
    seeders: &laravel::db::Seeders,
    name: Option<&str>,
) -> Result<&'static Seeder> {
    seeders.find(name)
}

/// A seeder the application registered with `#[seeder]`.
pub(crate) type Seeder = laravel_internals::db::__Seeder;

/// Runs `seeder`, and the seeders it calls, in one transaction on the current connection.
pub(crate) async fn seed(seeder: &'static Seeder) -> Result<()> {
    laravel_internals::db::seeders::run((seeder.run)(), std::collections::BTreeSet::new(), None)
        .await
        .map(drop)
}

/// Stock 0.7 has no independent worker cache. When the queue component provides the
/// inherent method, Rust selects it ahead of this trait, even in a downstream build.
pub(crate) async fn check_worker_cache() -> Option<Result<()>> {
    #[allow(dead_code, reason = "only stock Laravel needs the fallback")]
    trait StockQueue {
        async fn check_worker_cache(&self) -> Option<Result<()>> {
            None
        }
    }
    impl StockQueue for laravel::queue::QueueManager {}

    laravel::queue::manager().check_worker_cache().await
}

//! The things this package needs that Laravel doesn't export to packages yet.
//!
//! Everything here reaches into `laravel-rust-database`, a crate Laravel marks as internal. That is
//! why `Cargo.toml` accepts only the framework versions the tests have passed on. Nothing outside this module touches
//! the internal crate, so a framework upgrade means rechecking this file and nothing else.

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

/// The values the context carries, as `(logged, hidden)`.
pub(crate) fn values(context: &Context) -> (Values, Values) {
    let values = context.values();

    (values.logged.clone(), values.hidden().clone())
}

/// Replaces the values the context carries.
pub(crate) fn restore_values(context: &Context, logged: Values, hidden: Values) {
    context.restore_values(logged, hidden);
}

pub(crate) type Values = serde_json::Map<String, serde_json::Value>;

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

/// Returns every `M`.
pub(crate) async fn all<M: laravel::model::Model>() -> Result<Vec<M>> {
    laravel::model::__query::<M>().get().await
}

/// The key of `model`, as text: how the package records a synced record outside its table.
pub(crate) fn key_text<M: laravel::model::Model>(model: &M) -> String {
    M::META.key.get(model).to_string()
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

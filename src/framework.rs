//! The things this package needs that Laravel doesn't export to packages yet.
//!
//! Everything here reaches into `laravel-rust-database`, a crate Laravel marks as internal. That is
//! why `Cargo.toml` accepts only the framework versions the tests have passed on. Nothing outside this module touches
//! the internal crate, so a framework upgrade means rechecking this file and nothing else.

use laravel::Result;
use laravel::context::Context;
use laravel::db::{AnyConnection, Migrations};
use laravel::http::Response;
use laravel_internals::context::{InContext, Internals as _};
use laravel_internals::db::migrations::Migrator;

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

/// Runs the migrations that haven't run on `connection` yet, and returns how many ran.
pub(crate) async fn migrate(
    connection: AnyConnection,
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

/// Returns every `M`.
pub(crate) async fn all<M: laravel::model::Model>() -> Result<Vec<M>> {
    laravel::model::__query::<M>().get().await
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

/// A seeder the application registered with `#[seeder]`.
pub(crate) type Seeder = laravel_internals::db::__Seeder;

/// Runs `seeder`, and the seeders it calls, in one transaction on the current connection.
pub(crate) async fn seed(seeder: &'static Seeder) -> Result<()> {
    laravel_internals::db::seeders::run((seeder.run)(), std::collections::BTreeSet::new(), None)
        .await
        .map(drop)
}

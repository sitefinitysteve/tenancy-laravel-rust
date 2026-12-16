use std::any::Any;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;

use laravel::Result;
use laravel::db::Value;
use laravel::model::{Column, IntoEager, Model, ModelList};
use laravel::time::Timestamp;

use crate::events::{Announce, Happened};
use crate::tenancy::Tenancy;
use crate::{framework, scope};

/// A model whose rows are your application's tenants.
///
/// Implement it for the model you keep your tenants in. That model lives in the central database,
/// so pin it to your default connection:
///
/// ```ignore
/// use laravel::model::model;
/// use tenancy::Tenantable;
///
/// #[model(connection = "postgres", route_key = "slug")]
/// pub struct Tenant {
///     pub id: i64,
///     pub slug: String,
///     pub name: String,
/// }
///
/// impl Tenantable for Tenant {}
/// ```
///
/// A tenant is known by its key, which is its route key unless you say otherwise: the `slug` above,
/// or the primary key for a model without a `route_key`. The key names the tenant's database,
/// appears in your logs, and is what a request's subdomain is matched against.
pub trait Tenantable: Model {
    /// The tenant's key: a short, stable name made of lowercase letters, digits, `-`, and `_`.
    /// No two tenants may have the same key: give its column a unique index. Two tenants found
    /// with one key are both refused.
    ///
    /// # Panics
    ///
    /// The default panics when the route key column holds something other than text or an integer.
    fn tenant_key(&self) -> String {
        let column = Self::META.route_key;
        let field = Self::META
            .columns
            .iter()
            .find(|field| field.name == column)
            .unwrap_or_else(|| {
                panic!(
                    "`{}` has no `{column}` column to use as its tenant key",
                    Self::META.name
                )
            });

        match (field.value)(self) {
            Value::Text(Some(key)) => key.into_owned(),
            Value::SmallInteger(Some(key)) => key.to_string(),
            Value::Integer(Some(key)) => key.to_string(),
            Value::BigInteger(Some(key)) => key.to_string(),
            Value::UnsignedInteger(Some(key)) => key.to_string(),
            _ => panic!(
                "`{}::{column}` can't be a tenant key: implement `Tenantable::tenant_key` to return one",
                Self::META.name
            ),
        }
    }

    /// Where each tenant's database name comes from. By default it's the tenant's key, with
    /// `TENANCY_DATABASE_PREFIX` in front, such as `tenant_acme`.
    ///
    /// To name a tenant's database yourself, keep the name in a column of the tenant:
    ///
    /// ```ignore
    /// fn database() -> Database<Self> {
    ///     Database::column(Tenant::database)
    /// }
    /// ```
    ///
    /// A tenant whose column is `NULL` is named after its key. Because the name is a column,
    /// the package can ask the central database whether another tenant already uses it, and
    /// refuses a tenant that would share another's database.
    ///
    /// In the `testing` environment, each test puts a prefix of its own on the name, as it does
    /// on the names keys give, so two tests that store the same name don't share a database.
    #[must_use]
    fn database() -> Database<Self> {
        Database::by_key()
    }

    /// The URL of the database server the tenant's database is on, for a tenant that isn't on your
    /// central database's server, or that connects with credentials of its own:
    ///
    /// ```ignore
    /// fn database_server(&self) -> Option<String> {
    ///     self.database_server.clone()   // postgres://acme:secret@db2.internal:5432
    /// }
    /// ```
    ///
    /// The tenant's database is still named by [`database`](Self::database), or after the tenant's
    /// key. This applies when each tenant has a database, which is `TENANCY_ISOLATION=database`.
    fn database_server(&self) -> Option<String> {
        None
    }

    /// The tenant's own domain, such as `projects.acme.com`, for a tenant that has one.
    ///
    /// [`url`](TenantOperations::url) builds the tenant's URLs on it.
    fn domain(&self) -> Option<String> {
        None
    }

    /// Finds the tenant that owns `domain`, for a tenant with a domain of its own.
    ///
    /// Requests to a host that isn't one of your central domains, or a subdomain of one, are
    /// matched with this. By default no tenant has a domain of its own. Implement it for the way
    /// you store domains, such as a column on the tenant:
    ///
    /// ```ignore
    /// async fn find_by_domain(domain: &str) -> laravel::Result<Option<Self>> {
    ///     Tenant::query().filter(Tenant::domain.eq(domain)).first().await
    /// }
    /// ```
    ///
    /// The query runs on your central database. In production, add those domains to your
    /// application's trusted hosts too, or Laravel rejects their requests before they get here.
    fn find_by_domain(domain: &str) -> impl Future<Output = Result<Option<Self>>> + Send {
        let _ = domain;

        async { Ok(None) }
    }
}

/// Where each tenant's database name comes from: [`Tenantable::database`].
pub struct Database<M> {
    column: Option<&'static str>,
    model: PhantomData<fn() -> M>,
}

impl<M: Model> Database<M> {
    /// Names each tenant's database after its key, with `TENANCY_DATABASE_PREFIX` in front.
    #[must_use]
    pub const fn by_key() -> Self {
        Self {
            column: None,
            model: PhantomData,
        }
    }

    /// Names each tenant's database with this column: a `String` column, or an `Option<String>`
    /// one whose `NULL` names the database after the tenant's key.
    #[must_use]
    pub fn column<T: DatabaseName>(column: Column<M, T>) -> Self {
        Self {
            column: Some(column.name()),
            model: PhantomData,
        }
    }

    /// The column, when the name is kept in one.
    pub(crate) const fn column_name(&self) -> Option<&'static str> {
        self.column
    }
}

/// The type of a column that can hold a database's name: `String` or `Option<String>`.
pub trait DatabaseName: sealed::Sealed {}

impl DatabaseName for String {}
impl DatabaseName for Option<String> {}

mod sealed {
    pub trait Sealed {}

    impl Sealed for String {}
    impl Sealed for Option<String> {}
}

/// The text in the tenant's `column`, or `None` when it's `NULL`.
fn text_of<T: Model>(tenant: &T, column: &str) -> Option<String> {
    let field = T::META.columns.iter().find(|field| field.name == column)?;

    match (field.value)(tenant) {
        Value::Text(Some(text)) => Some(text.into_owned()),
        _ => None,
    }
}

/// Tenants that can be put down for maintenance, with `tenants:down` and `tenants:up`.
///
/// Implement it for the way you record it, such as a nullable timestamp, and turn it on with
/// [`maintenance_mode`](crate::TenancyServiceProvider::maintenance_mode):
///
/// ```ignore
/// impl MaintenanceMode for Tenant {
///     fn is_down_for_maintenance(&self) -> bool {
///         self.down_since.is_some()
///     }
///
///     async fn put_down_for_maintenance(&mut self) -> laravel::Result<()> {
///         update!(self { down_since: Some(Timestamp::now()) }).await
///     }
///
///     async fn bring_up_from_maintenance(&mut self) -> laravel::Result<()> {
///         update!(self { down_since: None }).await
///     }
/// }
/// ```
///
/// A tenant that's down answers its requests with a `503`, and its jobs and your commands still
/// run.
pub trait MaintenanceMode: Tenantable {
    /// Whether the tenant is down for maintenance.
    fn is_down_for_maintenance(&self) -> bool;

    /// Records that the tenant is down for maintenance: writes what
    /// [`is_down_for_maintenance`](Self::is_down_for_maintenance) reads.
    fn put_down_for_maintenance(&mut self) -> impl Future<Output = Result<()>> + Send;

    /// Records that the tenant is back up. The opposite of
    /// [`put_down_for_maintenance`](Self::put_down_for_maintenance).
    fn bring_up_from_maintenance(&mut self) -> impl Future<Output = Result<()>> + Send;
}

/// Tenants created ahead of time, with their databases built, waiting for a customer to claim
/// them, so a sign-up doesn't wait for a database.
///
/// Implement it for the way you record it, and turn it on with
/// [`pending_tenants`](crate::TenancyServiceProvider::pending_tenants). The
/// `tenants:pending-create` and `tenants:pending-clear` commands keep the pool, and
/// [`pull_pending`](TenantOperations::pull_pending) hands one out. A pending tenant answers its
/// requests with a `404`, as if it didn't exist.
pub trait HasPending: Tenantable {
    /// Whether the tenant is pending:
    ///
    /// ```ignore
    /// fn is_pending(&self) -> bool {
    ///     self.pending_since.is_some()
    /// }
    /// ```
    fn is_pending(&self) -> bool;

    /// Creates a pending tenant, for `tenants:pending-create`: a row that
    /// [`is_pending`](Self::is_pending) says is pending. The command builds its database.
    ///
    /// ```ignore
    /// async fn create_pending() -> laravel::Result<Self> {
    ///     create!(Tenant {
    ///         slug: laravel::str::random(12).to_lowercase(),
    ///         name: String::new(),
    ///         pending_since: Some(Timestamp::now()),
    ///     })
    ///     .await
    /// }
    /// ```
    fn create_pending() -> impl Future<Output = Result<Self>> + Send;

    /// Claims the tenant if it's still pending, and returns whether this call claimed it.
    ///
    /// Clear what [`is_pending`](Self::is_pending) reads with one update that only changes the
    /// row while it's still pending, and return whether it changed one. Two sign-ups that pick
    /// the same tenant at once then can't both have it, which would put two customers in one
    /// database:
    ///
    /// ```ignore
    /// async fn claim_pending(&mut self) -> laravel::Result<bool> {
    ///     let claimed = Tenant::query()
    ///         .filter(Tenant::id.eq(self.id))
    ///         .filter(Tenant::pending_since.is_not_null())
    ///         .update()
    ///         .pending_since(None)
    ///         .await?;
    ///     self.pending_since = None;
    ///
    ///     Ok(claimed == 1)
    /// }
    /// ```
    ///
    /// `tenants:pending-clear` claims each tenant before it deletes it, so it never deletes one a
    /// customer has just been given.
    fn claim_pending(&mut self) -> impl Future<Output = Result<bool>> + Send;

    /// Returns the pending tenants, for [`pull_pending`](TenantOperations::pull_pending) and the
    /// `tenants:pending-*` commands.
    ///
    /// By default it reads every tenant, and keeps those that [`is_pending`](Self::is_pending)
    /// says are pending. With many tenants, implement it as a query that reads only those:
    ///
    /// ```ignore
    /// async fn only_pending() -> laravel::Result<Vec<Self>> {
    ///     Tenant::query().filter(Tenant::pending_since.is_not_null()).get().await
    /// }
    /// ```
    ///
    /// The package calls it in the central context. Tenants it returns that aren't pending are
    /// skipped.
    fn only_pending() -> impl Future<Output = Result<Vec<Self>>> + Send {
        async {
            let tenants = framework::all::<Self>().await?;

            Ok(tenants.into_iter().filter(HasPending::is_pending).collect())
        }
    }
}

/// What you can do with a tenant: run work as it, build and drop its database, and build its
/// URLs. Every [`Tenantable`] model has these. Bring them into scope with
/// `use tenancy::prelude::*`.
pub trait TenantOperations: Tenantable {
    /// Runs `future` as this tenant: its queries, and its models', go to the tenant's database, its
    /// log lines carry the tenant's key, and the jobs it dispatches run as the tenant.
    ///
    /// ```ignore
    /// let projects = acme.run(async { Project::query().count().await }).await?;
    /// ```
    ///
    /// Pass an `async` block, so everything inside it is worked out as the tenant. Running as the
    /// tenant the caller already runs as changes nothing. Otherwise the future runs in a context
    /// of its own. It keeps the caller's log context, and leaves behind the caller's `once`
    /// results, its request, and any database transaction it has open.
    ///
    /// # Panics
    ///
    /// Panics outside the application, when the application doesn't register
    /// [`TenancyServiceProvider`](crate::TenancyServiceProvider), when the tenant's key isn't
    /// made of lowercase letters, digits, `-`, and `_`, and when the tenant can't run, as while
    /// it's being dropped. [`try_run`](Self::try_run) returns those errors instead.
    fn run<F>(&self, future: F) -> impl Future<Output = F::Output> + Send
    where
        F: Future + Send,
        F::Output: Send,
    {
        let tenant = Entry::of(self);

        async move {
            let bound = Tenancy::resolve()
                .await
                .bound(&tenant)
                .await
                .unwrap_or_else(|error| panic!("{error}"));

            scope::enter(bound, future).await
        }
    }

    /// Runs `future` as this tenant, like [`run`](Self::run), and returns an error where `run`
    /// would panic. Use it where one bad tenant mustn't stop the rest, such as in a loop over all
    /// of them:
    ///
    /// ```ignore
    /// for tenant in Tenant::query().get().await? {
    ///     if let Err(error) = tenant.try_run(send_digest()).await {
    ///         laravel::report(error);
    ///     }
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the tenant's key or database name isn't one a tenant may have.
    fn try_run<F>(&self, future: F) -> impl Future<Output = Result<F::Output>> + Send
    where
        F: Future + Send,
        F::Output: Send,
    {
        let tenant = Entry::of(self);

        async move {
            let bound = Tenancy::resolve().await.bound(&tenant).await?;

            Ok(scope::enter(bound, future).await)
        }
    }

    /// Creates the tenant's database, then runs your tenant migrations on it.
    ///
    /// Call it after you create the tenant:
    ///
    /// ```ignore
    /// let acme = create!(Tenant { slug: "acme", name: "Acme" }).await?;
    ///
    /// acme.create_database().await?;
    /// ```
    ///
    /// A database that already exists is kept, and only the migrations it hasn't run yet run, so
    /// calling this again after a failure picks up where it stopped.
    ///
    /// # Errors
    ///
    /// Returns an error when the tenant's key is [reserved](crate::is_reserved), the database
    /// can't be created, or a migration fails.
    fn create_database(&self) -> impl Future<Output = Result<()>> + Send {
        let tenant = Entry::of(self);

        async move {
            let tenancy = Tenancy::resolve().await;
            tenancy.refuse_reserved(&tenant.key)?;
            tenancy.build(&tenant).await?;

            Ok(())
        }
    }

    /// Runs the tenant migrations that haven't run on this tenant's database yet, and returns how
    /// many ran.
    ///
    /// # Errors
    ///
    /// Returns an error when a migration fails. The migrations before it stay applied.
    fn migrate(&self) -> impl Future<Output = Result<usize>> + Send {
        let tenant = Entry::of(self);

        async move { Tenancy::resolve().await.migrate(&tenant, |_| {}).await }
    }

    /// Drops the tenant's database, with everything in it. Delete the tenant's row afterwards.
    ///
    /// # Errors
    ///
    /// Returns an error when the database can't be dropped.
    fn drop_database(&self) -> impl Future<Output = Result<()>> + Send {
        let tenant = Entry::of(self);

        async move { Tenancy::resolve().await.drop_database(&tenant).await }
    }

    /// The tenant's own [settings](crate::settings), which you can read and write from anywhere,
    /// without running as the tenant:
    ///
    /// ```ignore
    /// acme.settings().put("plan", "pro").await?;
    /// ```
    fn settings(&self) -> crate::settings::Settings {
        crate::settings::Settings::of(Some(framework::key_text(self)))
    }

    /// Returns the URL of `path` on the tenant's domain: its [own](Tenantable::domain), or its
    /// subdomain of your first central domain.
    ///
    /// Inside a tenant's request, Laravel's URL helpers already build URLs on the tenant's domain.
    /// A job or a command has no request, so its URLs start with `APP_URL`. Use this there, such as
    /// for a link in an email:
    ///
    /// ```ignore
    /// let link = tenant.url("/invoices/42");   // https://acme.example.com/invoices/42
    /// ```
    ///
    /// If `APP_URL` includes a port, tenant URLs keep it unless [`domain`](Tenantable::domain)
    /// names a port of its own.
    fn url(&self, path: &str) -> String {
        let config = laravel::config();
        let central = crate::tenancy::central_domains(config.section::<crate::TenancyConfig>());
        let host = match self.domain() {
            Some(domain) => domain,
            None => format!(
                "{}.{}",
                self.tenant_key(),
                central.first().map(String::as_str).unwrap_or_default()
            ),
        };

        url_on(&config.app.url, &host, path)
    }

    /// Returns the tenant the current work runs as, or `None` in the central context.
    ///
    /// The tenant is read from the central database once for each request or job.
    ///
    /// # Errors
    ///
    /// Returns an error when the tenant can't be read, or when its key now belongs to another
    /// tenant, as when work outlives the tenant it was started for and the key is given to a new
    /// one.
    fn current() -> impl Future<Output = Result<Option<Self>>> + Send {
        async {
            let Some(bound) = scope::current() else {
                return Ok(None);
            };
            let tenant = laravel::once_for(bound.key.clone(), find_current::<Self>).await?;
            // Found by key, and a key can be given to a new tenant once its first owner is
            // deleted. Work that's still running for the first owner never takes the new one for
            // its own.
            if tenant
                .as_ref()
                .is_some_and(|tenant| framework::key_text(tenant) != bound.id)
            {
                return Err(laravel::Error::msg(format!(
                    "the tenant `{}` this work runs as has been deleted, and its key given to \
                         another tenant",
                    bound.key
                )));
            }

            Ok(tenant)
        }
    }

    /// Closes the tenant once `after` has passed: `tenants:prune` then deletes its row and drops
    /// its database. Until then it works as before, and [`reopen`](Self::reopen) keeps it.
    ///
    /// ```ignore
    /// use laravel::time::ToSpan;
    ///
    /// let closes_at = tenant.close_in(30.days()).await?;
    /// ```
    ///
    /// Closing a tenant that's already closing moves the time. It returns when the tenant
    /// closes, to the second, and sets it on the model too.
    ///
    /// # Errors
    ///
    /// Returns an error when the provider doesn't turn on
    /// [`closing_tenants`](crate::TenancyServiceProvider::closing_tenants), when `after` is
    /// negative, when the tenant was deleted, as by `tenants:prune`, and when the row can't be
    /// written.
    fn close_in(
        &mut self,
        after: laravel::time::Span,
    ) -> impl Future<Output = Result<Timestamp>> + Send {
        async move {
            let at = crate::closing::when(after)?;
            crate::closing::close_at(self, at).await?;

            Ok(at)
        }
    }

    /// Stops the tenant from closing, and returns whether it was closing.
    ///
    /// ```ignore
    /// if !tenant.reopen().await? {
    ///     // It wasn't closing, or `tenants:prune` got to it first.
    /// }
    /// ```
    ///
    /// It waits for a `tenants:prune` that's deleting the tenant at that moment, and then
    /// returns `false`: the tenant is gone.
    ///
    /// # Errors
    ///
    /// Returns an error when the provider doesn't turn on
    /// [`closing_tenants`](crate::TenancyServiceProvider::closing_tenants), and when the row
    /// can't be written.
    fn reopen(&mut self) -> impl Future<Output = Result<bool>> + Send {
        crate::closing::reopen(self)
    }

    /// Claims a pending tenant for a new customer, or returns `None` when there are none left.
    /// Only a tenant whose database is fully built is handed out.
    ///
    /// ```ignore
    /// let tenant = match Tenant::pull_pending().await? {
    ///     Some(tenant) => tenant,
    ///     None => create!(Tenant { /* .. */ }).await?,   // and create its database
    /// };
    /// ```
    ///
    /// Then give it the customer's name. Keep its key: the key names the database that was built
    /// for it.
    ///
    /// # Errors
    ///
    /// Returns an error when the provider doesn't turn on
    /// [`pending_tenants`](crate::TenancyServiceProvider::pending_tenants), the tenants can't be
    /// read, or [`claim_pending`](HasPending::claim_pending) fails.
    fn pull_pending() -> impl Future<Output = Result<Option<Self>>> + Send
    where
        Self: HasPending,
    {
        async {
            let tenancy = Tenancy::resolve().await;
            // Without it, requests don't treat pending tenants as pending, so none is handed out.
            if tenancy.catalog.pending.is_none() {
                return Err(not_turned_on("pending_tenants", "pull_pending"));
            }

            scope::central(async {
                for mut tenant in Self::only_pending().await? {
                    // A tenant whose database is still being built, or failed to be, isn't ready
                    // for a customer, and another sign-up may claim one first. Either is passed
                    // over.
                    if tenant.is_pending()
                        && matches!(tenancy.is_built(&Entry::of(&tenant)).await, Ok(true))
                        && tenant.claim_pending().await?
                    {
                        return Ok(Some(tenant));
                    }
                }

                Ok(None)
            })
            .await
        }
    }
}

impl<T: Tenantable> TenantOperations for T {}

/// The error for a command or method that needs an ability the provider hasn't turned on.
pub(crate) fn not_turned_on(method: &str, used_by: &str) -> laravel::Error {
    // A method that takes an argument is named with an example of one.
    let call = if method.contains('(') {
        method.to_owned()
    } else {
        format!("{method}()")
    };

    laravel::Error::msg(format!(
        "add `.{call}` to `TenancyServiceProvider` to use `{used_by}`"
    ))
}

/// Finds the tenant whose key is `key`, with the relations the provider's
/// [`find_with`](crate::TenancyServiceProvider::find_with) names, for the work that runs as it.
async fn find_current<T: Tenantable>(key: String) -> Result<Option<T>> {
    let mut tenant = find::<T>(key).await?;
    if let Some(tenant) = tenant.as_mut() {
        let tenancy = Tenancy::resolve().await;
        let load = tenancy.catalog.find_with.as_ref();
        if let Some(load) = load.and_then(|load| load.downcast_ref::<Load<T>>()) {
            // The relations live beside the tenant, in the central database, not in the
            // tenant's own.
            scope::central(load(tenant)).await?;
        }
    }

    Ok(tenant)
}

/// Finds the tenant whose key is `key`, in the central database.
pub(crate) async fn find<T: Tenantable>(key: String) -> Result<Option<T>> {
    scope::central(framework::find_by_route_key::<T>(key)).await
}

/// The URL of `path` on `host`, with the scheme of `app`, the application's URL, and its port
/// when `host` doesn't name one.
fn url_on(app: &str, host: &str, path: &str) -> String {
    let scheme = app.split_once("://").map_or("https", |(scheme, _)| scheme);
    let port = match crate::tenancy::port_of(app) {
        Some(port) if crate::tenancy::port_of(host).is_none() => format!(":{port}"),
        _ => String::new(),
    };

    format!("{scheme}://{host}{port}/{}", path.trim_start_matches('/'))
}

type Boxed<T> = Pin<Box<dyn Future<Output = Result<T>> + Send>>;

/// What the package knows about a tenant without knowing the application's model.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub key: String,
    /// The tenant's primary key, as text.
    pub id: String,
    /// Whether the tenant model's primary key is a ULID, whose text names it in either case.
    pub ulid: bool,
    pub database: Option<String>,
    pub server: Option<String>,
    pub down: bool,
    pub pending: bool,
}

impl Entry {
    /// The tenant, when it takes requests: a pending tenant answers `404`, and one that's down
    /// for maintenance answers `503`.
    pub(crate) fn open(self) -> Result<Self> {
        if self.pending {
            return Err(laravel::Error::from(crate::http::TenantNotFound));
        }
        if self.down {
            return Err(laravel::Error::from(crate::http::TenantDownForMaintenance));
        }

        Ok(self)
    }

    /// The tenant, as neither down nor pending. The [`Catalog`] knows whether it's either.
    pub(crate) fn of<T: Tenantable>(tenant: &T) -> Self {
        Self {
            key: tenant.tenant_key(),
            id: framework::key_text(tenant),
            ulid: framework::keyed_by_ulid::<T>(),
            database: T::database()
                .column_name()
                .and_then(|column| text_of(tenant, column)),
            server: tenant.database_server(),
            down: false,
            pending: false,
        }
    }
}

type Find = Arc<dyn Fn(String) -> Boxed<Option<Entry>> + Send + Sync>;

/// Loads relations into a tenant model.
pub(crate) type Load<T> = Arc<
    dyn for<'a> Fn(&'a mut T) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>
        + Send
        + Sync,
>;

/// Loads `relations` into a tenant model each time it's called.
pub(crate) fn load<T, R>(relations: R) -> Load<T>
where
    T: Tenantable,
    R: IntoEager<T> + Clone + Send + Sync + 'static,
{
    Arc::new(move |tenant: &mut T| std::slice::from_mut(tenant).load(relations.clone()))
}

/// The application's tenants, behind functions that don't name its model.
#[derive(Clone)]
pub(crate) struct Catalog {
    pub model: &'static str,
    /// The table the tenants are kept in, in the central database.
    pub table: &'static str,
    pub find: Find,
    /// Finds the tenant whose primary key, as text, is the one given.
    pub find_by_id: Find,
    pub find_by_domain: Find,
    pub all: Arc<dyn Fn() -> Boxed<Vec<Entry>> + Send + Sync>,
    /// Puts the tenant with the key down for maintenance, or brings it back up, when the provider
    /// turns maintenance mode on.
    pub maintain: Option<fn(String, bool) -> Boxed<()>>,
    /// The pool of pending tenants, when the provider turns it on.
    pub pending: Option<Pending>,
    /// Closing tenants, when the provider turns them on.
    pub closing: Option<crate::closing::Closing>,
    /// The column of the application's model that holds when a tenant closes, as a
    /// [`ClosesAt`](crate::closing::ClosesAt).
    pub closes_at: Option<Arc<dyn Any + Send + Sync>>,
    /// Deletes the row of the tenant with the key.
    pub delete: fn(String) -> Boxed<()>,
    /// Reads the tenant whose primary key, as text, is the one given, ready to have an event
    /// dispatched about it.
    pub announcer: fn(String) -> Boxed<Option<Announce>>,
    /// The URL of the path given on the current tenant's domain, or `None` when the tenant the
    /// current work runs as can't be found.
    pub url: fn(String) -> Boxed<Option<String>>,
    /// The [`Load`] of the application's model that loads the relations named by `find_with`.
    pub find_with: Option<Arc<dyn Any + Send + Sync>>,
    /// The tenants whose database column holds the name given, when the tenants keep their
    /// database names in a column. Read from the central database's writer.
    pub named: Option<Named>,
    /// Every tenant whose key is the one given: more than one when keys aren't unique. Read
    /// from the central database's writer.
    pub keyed: Named,
}

type Named = Arc<dyn Fn(String) -> Boxed<Vec<Entry>> + Send + Sync>;

/// What the provider turns on for the application's tenant model, beyond [`Tenantable`].
pub(crate) struct Abilities<T> {
    pub down: Option<fn(&T) -> bool>,
    pub pending: Option<fn(&T) -> bool>,
    pub maintain: Option<fn(String, bool) -> Boxed<()>>,
    pub pool: Option<Pending>,
    pub closes_at: Option<crate::closing::ClosesAt<T>>,
    pub find_with: Option<Load<T>>,
}

impl<T> Default for Abilities<T> {
    fn default() -> Self {
        Self {
            down: None,
            pending: None,
            maintain: None,
            pool: None,
            closes_at: None,
            find_with: None,
        }
    }
}

impl<T> Clone for Abilities<T> {
    fn clone(&self) -> Self {
        Self {
            down: self.down,
            pending: self.pending,
            maintain: self.maintain,
            pool: self.pool,
            closes_at: self.closes_at,
            find_with: self.find_with.clone(),
        }
    }
}

impl<T: MaintenanceMode> Abilities<T> {
    pub(crate) fn maintenance_mode(&mut self) {
        self.down = Some(T::is_down_for_maintenance);
        self.maintain = Some(|key, down| Box::pin(maintain::<T>(key, down)));
    }
}

impl<T: HasPending> Abilities<T> {
    pub(crate) fn pending_tenants(&mut self) {
        self.pending = Some(T::is_pending);
        self.pool = Some(Pending::of::<T>());
    }
}

/// The pool of pending tenants, behind functions that don't name the application's model.
#[derive(Clone, Copy)]
pub(crate) struct Pending {
    /// The tenants that are pending.
    pub all: fn() -> Boxed<Vec<Entry>>,
    pub create: fn() -> Boxed<Entry>,
    /// Claims the pending tenant with the key, and says whether this call claimed it.
    pub claim: fn(String) -> Boxed<bool>,
}

impl Pending {
    fn of<T: HasPending>() -> Self {
        Self {
            all: || {
                Box::pin(async {
                    let tenants = scope::central(T::only_pending()).await?;

                    // An implementation of `only_pending` that also returns tenants that aren't
                    // pending can't get them handed out or deleted.
                    Ok(tenants
                        .iter()
                        .filter(|tenant| tenant.is_pending())
                        .map(|tenant| Entry {
                            pending: true,
                            ..Entry::of(tenant)
                        })
                        .collect())
                })
            },
            create: || {
                Box::pin(async {
                    let tenant = scope::central(T::create_pending()).await?;

                    Ok(Entry {
                        pending: tenant.is_pending(),
                        ..Entry::of(&tenant)
                    })
                })
            },
            claim: |key| {
                Box::pin(async move {
                    let Some(mut tenant) = find::<T>(key).await? else {
                        return Ok(false);
                    };

                    scope::central(async {
                        Ok(tenant.is_pending() && tenant.claim_pending().await?)
                    })
                    .await
                })
            },
        }
    }
}

/// Puts the tenant with the key down for maintenance, or brings it back up.
async fn maintain<T: MaintenanceMode>(key: String, down: bool) -> Result<()> {
    let mut tenant = find::<T>(key.clone())
        .await?
        .ok_or_else(|| laravel::abort_with(404, format!("there's no tenant `{key}`")))?;

    scope::central(async {
        if down {
            tenant.put_down_for_maintenance().await
        } else {
            tenant.bring_up_from_maintenance().await
        }
    })
    .await?;

    // The command says the tenant is down, so it must be: a method that wrote something
    // `is_down_for_maintenance` doesn't read leaves it taking requests.
    let now = find::<T>(key.clone())
        .await?
        .map(|tenant| tenant.is_down_for_maintenance());
    if now != Some(down) {
        let (method, state) = if down {
            ("put_down_for_maintenance", "up")
        } else {
            ("bring_up_from_maintenance", "down")
        };

        return Err(laravel::Error::msg(format!(
            "`{method}` ran, but `is_down_for_maintenance` says `{key}` is still {state}"
        )));
    }

    let happened = if down { Happened::Down } else { Happened::Up };
    crate::events::dispatch(tenant, happened).await
}

impl Catalog {
    pub fn of<T: Tenantable>(abilities: &Abilities<T>) -> Self {
        let (down, pending) = (abilities.down, abilities.pending);
        // The tenant, as down or pending when the provider turns those on and it is.
        let entry = move |tenant: &T| Entry {
            down: down.is_some_and(|down| down(tenant)),
            pending: pending.is_some_and(|pending| pending(tenant)),
            ..Entry::of(tenant)
        };

        Self {
            model: T::META.name,
            table: T::META.table,
            find: Arc::new(move |key| {
                Box::pin(async move { Ok(find::<T>(key).await?.as_ref().map(entry)) })
            }),
            find_by_id: Arc::new(move |id| {
                Box::pin(async move {
                    let Some(key) = crate::sync::parse_key::<T::Key>(&id) else {
                        return Ok(None);
                    };
                    let tenant = scope::central(framework::find::<T>(key)).await?;

                    Ok(tenant.as_ref().map(entry))
                })
            }),
            find_by_domain: Arc::new(move |domain| {
                Box::pin(async move {
                    let tenant = scope::central(async { T::find_by_domain(&domain).await }).await?;

                    Ok(tenant.as_ref().map(entry))
                })
            }),
            all: Arc::new(move || {
                Box::pin(async move {
                    let tenants = scope::central(framework::all::<T>()).await?;

                    Ok(tenants.iter().map(entry).collect())
                })
            }),
            maintain: abilities.maintain,
            pending: abilities.pool,
            closing: abilities
                .closes_at
                .map(|_| crate::closing::Closing::of::<T>()),
            closes_at: abilities
                .closes_at
                .map(|column| Arc::new(column) as Arc<dyn Any + Send + Sync>),
            delete: |key| {
                Box::pin(async move {
                    let tenant = find::<T>(key.clone()).await?.ok_or_else(|| {
                        laravel::abort_with(404, format!("there's no tenant `{key}`"))
                    })?;

                    scope::central(framework::delete(tenant)).await
                })
            },
            announcer: |id| {
                Box::pin(async move {
                    let Some(key) = crate::sync::parse_key::<T::Key>(&id) else {
                        return Ok(None);
                    };
                    let tenant = scope::central(framework::find::<T>(key)).await?;

                    Ok(tenant.map(crate::events::announce))
                })
            },
            url: |path| {
                Box::pin(async move { Ok(T::current().await?.map(|tenant| tenant.url(&path))) })
            },
            named: T::database().column_name().map(|column| {
                Arc::new(move |name: String| -> Boxed<Vec<Entry>> {
                    Box::pin(async move {
                        let tenants =
                            scope::central(framework::where_text::<T>(column, name)).await?;

                        Ok(tenants.iter().map(entry).collect())
                    })
                }) as Named
            }),
            keyed: Arc::new(move |key: String| -> Boxed<Vec<Entry>> {
                Box::pin(async move {
                    let tenants = scope::central(framework::where_route_key::<T>(key)).await?;

                    Ok(tenants.iter().map(entry).collect())
                })
            }),
            find_with: abilities
                .find_with
                .clone()
                .map(|load| Arc::new(load) as Arc<dyn Any + Send + Sync>),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::url_on;

    #[test]
    fn a_tenants_url_keeps_the_applications_port() {
        let app = "http://localhost:8000";

        assert_eq!(
            url_on(app, "acme.localhost", "/invoices/42"),
            "http://acme.localhost:8000/invoices/42"
        );
        // A tenant's own domain is served on the same port.
        assert_eq!(
            url_on(app, "acme.test", "invoices/42"),
            "http://acme.test:8000/invoices/42"
        );
        // Unless it names one of its own.
        assert_eq!(url_on(app, "acme.test:9000", "/"), "http://acme.test:9000/");
        assert_eq!(
            url_on("https://example.com", "projects.acme.com", "/"),
            "https://projects.acme.com/"
        );
    }
}

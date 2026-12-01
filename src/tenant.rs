use std::future::Future;
use std::pin::Pin;

use laravel::Result;
use laravel::db::Value;
use laravel::model::Model;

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

    /// The name of the tenant's database, for a tenant whose database isn't named after its key.
    fn database(&self) -> Option<String> {
        None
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

    /// Whether the tenant is down for maintenance. Its requests get a `503` while it is, and its
    /// jobs and your commands still run.
    ///
    /// By default no tenant is. Implement it for the way you record it, such as a nullable
    /// timestamp on the tenant:
    ///
    /// ```ignore
    /// fn is_down_for_maintenance(&self) -> bool {
    ///     self.down_since.is_some()
    /// }
    /// ```
    fn is_down_for_maintenance(&self) -> bool {
        false
    }

    /// Whether the tenant is pending: created ahead of time, with its database built, and waiting
    /// for a customer to claim it. A pending tenant's requests get a `404`, as if it didn't exist.
    ///
    /// By default no tenant is. Implement it for the way you record it:
    ///
    /// ```ignore
    /// fn is_pending(&self) -> bool {
    ///     self.pending_since.is_some()
    /// }
    /// ```
    fn is_pending(&self) -> bool {
        false
    }

    /// The tenant's own domain, such as `projects.acme.com`, for a tenant that has one.
    ///
    /// [`url`](Self::url) builds the tenant's URLs on it.
    fn domain(&self) -> Option<String> {
        None
    }

    /// Returns the URL of `path` on the tenant's domain: its [own](Self::domain), or its subdomain
    /// of your first central domain.
    ///
    /// Inside a tenant's request, Laravel's URL helpers already build URLs on the tenant's domain.
    /// A job or a command has no request, so its URLs start with `APP_URL`. Use this there, such as
    /// for a link in an email:
    ///
    /// ```ignore
    /// let link = tenant.url("/invoices/42");   // https://acme.example.com/invoices/42
    /// ```
    fn url(&self, path: &str) -> String {
        let config = laravel::config();
        let app = &config.app.url;
        let scheme = app.split_once("://").map_or("https", |(scheme, _)| scheme);
        let host = self.domain().unwrap_or_else(|| {
            let central = crate::tenancy::central_domains(config.section::<crate::TenancyConfig>());
            let port = crate::tenancy::port_of(app)
                .map(|port| format!(":{port}"))
                .unwrap_or_default();

            format!(
                "{}.{}{port}",
                self.tenant_key(),
                central.first().map(String::as_str).unwrap_or_default()
            )
        });

        format!("{scheme}://{host}/{}", path.trim_start_matches('/'))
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

    /// Runs `future` as this tenant: its queries, and its models', go to the tenant's database, its
    /// log lines carry the tenant's key, and the jobs it dispatches run as the tenant.
    ///
    /// ```ignore
    /// let projects = acme.run(async { Project::query().count().await }).await?;
    /// ```
    ///
    /// Running as the tenant the caller already runs as changes nothing. Otherwise the future runs
    /// in a context of its own. It keeps the caller's log context, and leaves behind the caller's
    /// `once` results, its request, and any database transaction it has open.
    ///
    /// # Panics
    ///
    /// Panics outside the application, when the application doesn't register
    /// [`TenancyServiceProvider`](crate::TenancyServiceProvider), and when the tenant's key isn't
    /// made of lowercase letters, digits, `-`, and `_`.
    fn run<F>(&self, future: F) -> impl Future<Output = F::Output> + Send
    where
        F: Future + Send,
    {
        let tenant = Entry::of(self);

        async move {
            let bound = Tenancy::resolve()
                .await
                .bind_entry(&tenant)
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
    {
        let tenant = Entry::of(self);

        async move {
            let bound = Tenancy::resolve().await.bind_entry(&tenant).await?;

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
    /// Returns an error when the database can't be created, or a migration fails.
    fn create_database(&self) -> impl Future<Output = Result<()>> + Send {
        let tenant = Entry::of(self);

        async move {
            let tenancy = Tenancy::resolve().await;
            tenancy.create_database(&tenant).await?;
            tenancy.migrate(&tenant, |_| {}).await?;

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

    /// Returns the tenant the current work runs as, or `None` in the central context.
    ///
    /// The tenant is read from the central database once for each request or job.
    fn current() -> impl Future<Output = Result<Option<Self>>> + Send {
        async {
            match scope::key() {
                Some(key) => laravel::once_for(key, find::<Self>).await,
                None => Ok(None),
            }
        }
    }
}

/// Finds the tenant whose key is `key`, in the central database.
pub(crate) async fn find<T: Tenantable>(key: String) -> Result<Option<T>> {
    scope::central(framework::find_by_route_key::<T>(key)).await
}

/// The tenant's primary key, as text.
fn primary_key<T: Tenantable>(tenant: &T) -> String {
    let column = T::META.key.name();
    let value = T::META
        .columns
        .iter()
        .find(|field| field.name == column)
        .map(|field| (field.value)(tenant));

    match value {
        Some(Value::Text(Some(key))) => key.into_owned(),
        Some(Value::SmallInteger(Some(key))) => key.to_string(),
        Some(Value::Integer(Some(key))) => key.to_string(),
        Some(Value::BigInteger(Some(key))) => key.to_string(),
        Some(Value::UnsignedInteger(Some(key))) => key.to_string(),
        Some(other) => format!("{other:?}"),
        None => String::new(),
    }
}

type Boxed<T> = Pin<Box<dyn Future<Output = Result<T>> + Send>>;

/// What the package knows about a tenant without knowing the application's model.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub key: String,
    /// The tenant's primary key, as text.
    pub id: String,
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
            return Err(laravel::abort(404));
        }
        if self.down {
            return Err(laravel::abort(503));
        }

        Ok(self)
    }

    fn of<T: Tenantable>(tenant: &T) -> Self {
        Self {
            key: tenant.tenant_key(),
            id: primary_key(tenant),
            database: tenant.database(),
            server: tenant.database_server(),
            down: tenant.is_down_for_maintenance(),
            pending: tenant.is_pending(),
        }
    }
}

/// The application's tenants, behind functions that don't name its model.
#[derive(Clone, Copy)]
pub(crate) struct Catalog {
    pub model: &'static str,
    pub find: fn(String) -> Boxed<Option<Entry>>,
    pub find_by_domain: fn(String) -> Boxed<Option<Entry>>,
    pub all: fn() -> Boxed<Vec<Entry>>,
}

impl Catalog {
    pub fn of<T: Tenantable>() -> Self {
        Self {
            model: T::META.name,
            find: |key| Box::pin(async move { Ok(find::<T>(key).await?.as_ref().map(Entry::of)) }),
            find_by_domain: |domain| {
                Box::pin(async move {
                    let tenant = scope::central(async { T::find_by_domain(&domain).await }).await?;

                    Ok(tenant.as_ref().map(Entry::of))
                })
            },
            all: || {
                Box::pin(async {
                    let tenants = scope::central(framework::all::<T>()).await?;

                    Ok(tenants.iter().map(Entry::of).collect())
                })
            },
        }
    }
}

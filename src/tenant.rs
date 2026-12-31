use std::any::Any;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::{Arc, PoisonError};

use laravel::Result;
use laravel::axum::http::header::RETRY_AFTER;
use laravel::db::{self, Value};
use laravel::model::{Column, IntoEager, Model, ModelList};
use laravel::time::Timestamp;

use crate::events::Happened;
use crate::tenancy::Tenancy;
use crate::{framework, scope};

/// A route key column's value as the default [`Tenantable::tenant_key`] gives it, or `None` for
/// a value that isn't text or an integer.
pub(crate) fn route_key_text(value: &Value<'_>) -> Option<String> {
    match value {
        Value::Text(Some(key)) => Some(key.to_string()),
        Value::SmallInteger(Some(key)) => Some(key.to_string()),
        Value::Integer(Some(key)) => Some(key.to_string()),
        Value::BigInteger(Some(key)) => Some(key.to_string()),
        Value::UnsignedInteger(Some(key)) => Some(key.to_string()),
        _ => None,
    }
}

/// A model whose rows are your application's tenants.
///
/// Implement it for the model you keep your tenants in. That model lives in the central database,
/// so pin it to your default connection:
///
/// ```no_run
/// # use laravel::prelude::*;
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
/// # fn main() {}
/// ```
///
/// A tenant is known by its key, which is its route key unless you say otherwise: the `slug` above,
/// or the primary key for a model without a `route_key`. The key names the tenant's database,
/// appears in your logs, and is what a request's subdomain is matched against.
///
/// A tenant is told apart from every tenant before it by its primary key. Never give a new tenant
/// a primary key an earlier tenant had, even after that tenant is deleted, and never change a
/// tenant's primary key: a tenant with the primary key and key of a deleted one can't be told
/// from it, and can be handed what it left behind. Use ULIDs, UUIDs, or an auto-incrementing key
/// that never hands out a value twice. Delete tenants through the model, whose events take what's
/// recorded under a tenant's primary key with it, and rename them with
/// [`rename`](TenantOperations::rename).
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

        match route_key_text(&(field.value)(self)) {
            Some(key) => key,
            None => panic!(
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
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # use tenancy::Database;
    /// # use laravel::model::Column;
    /// # impl Tenantable for Tenant {
    /// fn database() -> Database<Self> {
    ///     Database::column(Tenant::database)
    /// }
    /// # }
    /// # fn main() {}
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

    /// Choose a PostgreSQL schema or a dedicated PostgreSQL database for each tenant.
    /// Return the column added by [`crate::add_isolation_column`]. Its value is fixed at signup.
    /// Without a column, every tenant uses `TENANCY_ISOLATION`.
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # #[laravel::model::model(connection = "central", route_key = "slug")]
    /// # pub struct Tenant { pub id: i64, pub slug: String, pub isolation: String, pub domain: String }
    /// # use tenancy::Tenantable;
    /// # use tenancy::Database;
    /// # use laravel::model::Column;
    /// # impl Tenantable for Tenant {
    /// fn isolation_column() -> Option<Column<Self, String>> {
    ///     Some(Tenant::isolation)
    /// }
    /// # }
    /// # fn main() {}
    /// ```
    #[must_use]
    fn isolation_column() -> Option<Column<Self, String>> {
        None
    }

    /// The URL of the database server the tenant's database is on, for a tenant that isn't on your
    /// central database's server, or that connects with credentials of its own:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # use tenancy::Database;
    /// # use laravel::model::Column;
    /// # impl Tenantable for Tenant {
    /// fn database_server(&self) -> Option<String> {
    ///     self.database_server.clone()   // postgres://acme:secret@db2.internal:5432
    /// }
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// The tenant's database is still named by [`database`](Self::database), or after the tenant's
    /// key. Only a tenant with a dedicated database can have a server of its own.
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
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # #[laravel::model::model(connection = "central", route_key = "slug")]
    /// # pub struct Tenant { pub id: i64, pub slug: String, pub isolation: String, pub domain: String }
    /// # use tenancy::Tenantable;
    /// # use tenancy::Database;
    /// # use laravel::model::Column;
    /// # impl Tenantable for Tenant {
    /// async fn find_by_domain(domain: &str) -> laravel::Result<Option<Self>> {
    ///     Tenant::query().filter(Tenant::domain.eq(domain)).first().await
    /// }
    /// # }
    /// # fn main() {}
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
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
/// # impl Tenantable for Tenant {}
/// # use tenancy::MaintenanceMode;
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
/// # fn main() {}
/// ```
///
/// A tenant that's down answers its requests with a `503`, and its jobs and your commands still
/// run.
///
/// The commands call the two methods inside a central transaction, with the tenant's row locked.
/// Write through the model, or a query on its connection, so the write joins that transaction: a
/// write through another connection to the central database would wait for the lock.
pub trait MaintenanceMode: Tenantable {
    /// Whether the tenant is down for maintenance.
    fn is_down_for_maintenance(&self) -> bool;

    /// Records that the tenant is down for maintenance: writes what
    /// [`is_down_for_maintenance`](Self::is_down_for_maintenance) reads.
    fn put_down_for_maintenance(&mut self) -> impl Future<Output = Result<()>> + Send;

    /// Records that the tenant is back up. The opposite of
    /// [`put_down_for_maintenance`](Self::put_down_for_maintenance).
    fn bring_up_from_maintenance(&mut self) -> impl Future<Output = Result<()>> + Send;

    /// When you expect the tenant back up, or `None`, the default, when you can't say. While the
    /// tenant is down, its `503` responses carry the seconds left until then in `Retry-After`:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # use tenancy::MaintenanceMode;
    /// impl MaintenanceMode for Tenant {
    ///     fn maintenance_ends_at(&self) -> Option<Timestamp> {
    ///         self.down_since.map(|since| since + 30.minutes())
    ///     }
    ///
    ///     // ...
    /// #     fn is_down_for_maintenance(&self) -> bool { self.down_since.is_some() }
    /// #     async fn put_down_for_maintenance(&mut self) -> laravel::Result<()> { Ok(()) }
    /// #     async fn bring_up_from_maintenance(&mut self) -> laravel::Result<()> { Ok(()) }
    /// }
    /// # fn main() {}
    /// ```
    ///
    /// It's only a hint for whoever sent the request. The tenant stays down until it's brought back
    /// up, and once the time has passed, the header is left out.
    fn maintenance_ends_at(&self) -> Option<Timestamp> {
        None
    }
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
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # impl HasPending for Tenant {
    /// # async fn create_pending() -> laravel::Result<Self> { Err(laravel::abort(500)) }
    /// # async fn claim_pending(&mut self) -> laravel::Result<bool> { Ok(false) }
    /// fn is_pending(&self) -> bool {
    ///     self.pending_since.is_some()
    /// }
    /// # }
    /// # fn main() {}
    /// ```
    fn is_pending(&self) -> bool;

    /// Creates a pending tenant, for `tenants:pending-create`: a row that
    /// [`is_pending`](Self::is_pending) says is pending. The command builds its database.
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # impl HasPending for Tenant {
    /// # fn is_pending(&self) -> bool { self.pending_since.is_some() }
    /// # async fn claim_pending(&mut self) -> laravel::Result<bool> { Ok(false) }
    /// async fn create_pending() -> laravel::Result<Self> {
    ///     create!(Tenant {
    ///         slug: laravel::str::random(12).to_lowercase(),
    ///         name: String::new(),
    ///         pending_since: Some(Timestamp::now()),
    ///     })
    ///     .await
    /// }
    /// # }
    /// # fn main() {}
    /// ```
    fn create_pending() -> impl Future<Output = Result<Self>> + Send;

    /// Claims the tenant if it's still pending, and returns whether this call claimed it.
    ///
    /// Clear what [`is_pending`](Self::is_pending) reads with one update that only changes the
    /// row while it's still pending, and return whether it changed one. Two sign-ups that pick
    /// the same tenant at once then can't both have it, which would put two customers in one
    /// database:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # impl HasPending for Tenant {
    /// # fn is_pending(&self) -> bool { self.pending_since.is_some() }
    /// # async fn create_pending() -> laravel::Result<Self> { Err(laravel::abort(500)) }
    /// async fn claim_pending(&mut self) -> laravel::Result<bool> {
    ///     let claimed = Tenant::query()
    ///         .filter(Tenant::id.eq(self.id))
    ///         .filter(Tenant::pending_since.is_not_null())
    ///         .update()
    ///         .pending_since(None::<Timestamp>)
    ///         .await?;
    ///     self.pending_since = None;
    ///
    ///     Ok(claimed == 1)
    /// }
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// Make the update on the model's own connection, as above, with nothing else: no other
    /// connection, no remote calls, and nothing that commits on its own.
    /// [`pull_pending`](TenantOperations::pull_pending) and `tenants:pending-clear` call it inside
    /// a central transaction with the tenant's row locked, so an update made through another
    /// connection would wait for that lock for good.
    ///
    /// `tenants:pending-clear` claims each tenant before it deletes it, so it never deletes one a
    /// customer has just been given.
    fn claim_pending(&mut self) -> impl Future<Output = Result<bool>> + Send;

    /// Returns the pending tenants, for [`pull_pending`](TenantOperations::pull_pending) and the
    /// `tenants:pending-*` commands.
    ///
    /// By default it reads every tenant from the central database's writer, and keeps those that
    /// [`is_pending`](Self::is_pending) says are pending. With many tenants, implement it as a
    /// query that reads only those. Read from the writer too, so a tenant made a moment ago isn't
    /// missed while a replica catches up:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # impl HasPending for Tenant {
    /// # fn is_pending(&self) -> bool { self.pending_since.is_some() }
    /// # async fn create_pending() -> laravel::Result<Self> { Err(laravel::abort(500)) }
    /// # async fn claim_pending(&mut self) -> laravel::Result<bool> { Ok(false) }
    /// async fn only_pending() -> laravel::Result<Vec<Self>> {
    ///     Tenant::query()
    ///         .filter(Tenant::pending_since.is_not_null())
    ///         .use_write_connection()
    ///         .get()
    ///         .await
    /// }
    /// # }
    /// # fn main() {}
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
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # #[laravel::model::model]
    /// # pub struct Project { pub id: i64, pub name: String }
    /// # async fn example(acme: Tenant) -> laravel::Result<()> {
    /// let projects = acme.run(async { Project::query().count().await }).await?;
    /// # Ok(())
    /// # }
    /// # fn main() {}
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
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # async fn send_digest() -> laravel::Result<()> { Ok(()) }
    /// # async fn example() -> laravel::Result<()> {
    /// for tenant in Tenant::query().get().await? {
    ///     if let Err(error) = tenant.try_run(send_digest()).await {
    ///         laravel::report(error);
    ///     }
    /// }
    /// # Ok(())
    /// # }
    /// # fn main() {}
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
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # async fn example() -> laravel::Result<()> {
    /// let acme = create!(Tenant { slug: "acme", name: "Acme" }).await?;
    ///
    /// acme.create_database().await?;
    /// # Ok(())
    /// # }
    /// # fn main() {}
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
            let tenant = tenant.for_database(&tenancy, self);
            // Boxed, like the other two: a build in a caller's transaction, with listeners that
            // run at once, nests deep enough to overflow a thread's stack in a debug build.
            Box::pin(tenancy.build(&tenant)).await?;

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

        async move {
            let tenancy = Tenancy::resolve().await;
            let tenant = tenant.for_database(&tenancy, self);
            Box::pin(tenancy.migrate(&tenant, |_| {})).await
        }
    }

    /// Drops the tenant's database, with everything in it. Delete the tenant's row afterwards.
    ///
    /// # Errors
    ///
    /// Returns an error when the database can't be dropped.
    fn drop_database(&self) -> impl Future<Output = Result<()>> + Send {
        let tenant = Entry::of(self);

        async move {
            let tenancy = Tenancy::resolve().await;
            let tenant = tenant.for_database(&tenancy, self);
            Box::pin(tenancy.drop_database(&tenant)).await
        }
    }

    /// The tenant's own [settings](crate::settings()), which you can read and write from anywhere,
    /// without running as the tenant:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # async fn example(acme: Tenant) -> laravel::Result<()> {
    /// acme.settings().put("plan", "pro").await?;
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    fn settings(&self) -> crate::settings::Settings {
        crate::settings::Settings::of(Some(framework::key_text(self)))
    }

    /// Assign a public address from central work. A replaced address stays retired.
    fn set_public_slug(&self, slug: &str) -> impl Future<Output = Result<()>> + Send {
        crate::slugs::set::<Self>(Entry::of(self), slug)
    }

    /// Build a link using the active public slug on the first central domain.
    fn public_url(&self, path: &str) -> impl Future<Output = Result<String>> + Send {
        crate::slugs::url(Entry::of(self), path)
    }

    /// Sets the tenant up in the background with your [recipe](crate::provisioning::Provision):
    /// builds and migrates its database, runs the recipe's steps, then makes it ready. Until it's
    /// ready, the tenant answers `404`, and no work runs as it.
    ///
    /// Call it centrally, ideally in the transaction that creates the tenant, so a rollback
    /// leaves neither:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # use laravel::db;
    /// # async fn example() -> laravel::Result<()> {
    /// let provisioning = tenancy::central(async {
    ///     db::transaction(async |_| {
    ///         let acme = create!(Tenant { slug: "acme", name: "Acme" }).await?;
    ///
    ///         acme.provision().await
    ///     })
    ///     .await
    /// })
    /// .await?;
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// A tenant has one provisioning in its life. Calling this again returns it, and starts it
    /// again if its start was lost. It returns an error in a tenant's work, including a job a
    /// tenant dispatched without `TenantAware`.
    ///
    /// A value kept past its tenant's deletion gets an error here, where
    /// [`provisioning`](Self::provisioning) answers `None`:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # async fn example(mut tenant: Tenant) -> laravel::Result<()> {
    /// assert!(tenant.provision().await.is_err());
    /// assert!(tenant.provisioning().await?.is_none());
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the provider doesn't turn provisioning on, in a tenant's work, when
    /// the tenant's key is [reserved](crate::is_reserved), when the tenant was deleted since this
    /// value was loaded, and when it changed since, such as a rename, a move to another database,
    /// or its primary key given to another tenant: load it again. It also returns an error when
    /// the provisioning under the tenant's primary key was recorded under another key or for
    /// another database than the tenant has now: check it with `provisioning:adopt`.
    ///
    /// Inside a transaction, the provisioning starts once the transaction commits. If starting
    /// it fails then, the transaction returns a `laravel::db::AfterCommitError` though the tenant
    /// and its provisioning were saved. The scheduled commands pick it up: `provisioning:dispatch`
    /// starts a run that wasn't saved, and `workflow:recover` wakes one that was saved but not
    /// queued.
    fn provision(&self) -> impl Future<Output = Result<crate::provisioning::Provisioning>> + Send {
        let tenant = Entry::of(self);

        // Boxed: it holds a central transaction, which callers often call it inside of.
        Box::pin(crate::provisioning::provision(tenant))
    }

    /// The tenant's provisioning, or `None` for a tenant that has none, as one made before
    /// provisioning was turned on, or one deleted since this value was loaded.
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # async fn example(acme: Tenant) -> laravel::Result<()> {
    /// let ready = acme.provisioning().await?.is_some_and(|provisioning| provisioning.is_ready());
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the provider doesn't turn provisioning on, in a tenant's work, and
    /// when the tenant changed since this value was loaded, such as a rename, a move to another
    /// database, or its primary key given to another tenant: load it again.
    fn provisioning(
        &self,
    ) -> impl Future<Output = Result<Option<crate::provisioning::Provisioning>>> + Send {
        let tenant = Entry::of(self);

        async move { crate::provisioning::of_tenant(&tenant).await }
    }

    /// Gives the tenant the key `key`, and takes what's recorded under its old key with it: its
    /// provisioning, and its attachments of synced records.
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # async fn example(mut tenant: Tenant) -> laravel::Result<()> {
    /// tenant.rename("acme-corp").await?;
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// The tenant's row stays locked until the rename is done, and the rename is refused unless
    /// the row still has the key this value was loaded with. So a value kept past another rename,
    /// or past its tenant's deletion, never renames a tenant it no longer describes, or hands it
    /// what another left. The key is written with a query, what's recorded under the old key is
    /// moved to it, and then the model is saved, so its `updating` hook runs and `Updated` is
    /// dispatched as for any update. A listener that runs inside the transaction finds the
    /// tenant's provisioning and attachments under the new key. Afterwards this value holds the
    /// tenant as it's saved: with the key the hook gave it, if it gave another, and whatever else
    /// the hook changed. A hook that puts the old key back renames nothing. The row has the
    /// hook's key while its update is dispatched, before that key is checked, so a listener that
    /// runs inside the transaction can't run as the tenant, build or drop its database, read its
    /// provisioning, or attach or detach its records under any key but the one you asked for.
    ///
    /// The rename runs in a central transaction wherever you call it, a tenant's work included.
    /// Inside a central transaction of yours it joins it, and your transaction decides: if it
    /// rolls back, so does the rename, though this value keeps the new key (load the tenant
    /// again), and a listener that runs after commit fails when your transaction commits, which
    /// then returns its error.
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # use laravel::db;
    /// # async fn update_billing(_: &Tenant) -> laravel::Result<()> {Ok(())}
    /// # async fn example(mut tenant: Tenant) -> laravel::Result<()> {
    /// db::transaction(async |_| {
    ///     tenant.rename("acme-corp").await?;
    ///     update_billing(&tenant).await
    /// })
    /// .await?;
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// Rename tenants only this way. An update that changes the route key, such as
    /// `update!(tenant { slug: "acme-corp" })`, can't tell which key the row had before it, so
    /// with syncing or provisioning turned on it returns an error, and nothing is carried to the
    /// new key. Inside a transaction the update is rolled back when you return that error.
    ///
    /// A database named from the tenant's key, as it is by default, gets a new name when the key
    /// changes. With provisioning, the tenant is then closed until its database is moved there
    /// and `provisioning:adopt` checks it. A database named in a column stays where it is.
    ///
    /// # Errors
    ///
    /// Returns an error, and renames nothing, when the tenant was deleted or renamed since this
    /// value was loaded (load it again), when `key` can't be a tenant key or is
    /// [reserved](crate::is_reserved), when another tenant has it, when a provisioning or an
    /// attachment that a tenant removed without its model's events left under the tenant's
    /// primary key is recorded under `key`, when the model's route key is its primary key or
    /// isn't text, when you implement [`tenant_key`](Tenantable::tenant_key) yourself, and when
    /// the `updating` hook or an `Updated` listener that runs inside the transaction fails. The
    /// same checks apply to a key the hook gives instead. Keep a unique index on the route key
    /// column: the check for another tenant with the key can't stop two renames to it at once.
    /// An `Updated` listener that runs once the transaction commits fails after the rename is
    /// made: its error is returned, a [`laravel::db::AfterCommitError`], and this value holds the
    /// renamed tenant.
    fn rename(&mut self, key: &str) -> impl Future<Output = Result<()>> + Send {
        Box::pin(rename(self, key.to_owned()))
    }

    /// Returns the URL of `path` on the tenant's domain: its [own](Tenantable::domain), or its
    /// subdomain of your first central domain.
    ///
    /// Inside a tenant's request, Laravel's URL helpers already build URLs on the tenant's domain.
    /// A job or a command has no request, so its URLs start with `APP_URL`. Use this there, such as
    /// for a link in an email:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # async fn example(mut tenant: Tenant) -> laravel::Result<()> {
    /// let link = tenant.url("/invoices/42");   // https://acme.example.com/invoices/42
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// If `APP_URL` includes a port, tenant URLs keep it unless [`domain`](Tenantable::domain)
    /// names a port of its own.
    fn url(&self, path: &str) -> String {
        let config = laravel::config();
        let central = crate::tenancy::subdomain_roots(config.section::<crate::TenancyConfig>());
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
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # async fn example(mut tenant: Tenant) -> laravel::Result<()> {
    /// use laravel::time::ToSpan;
    ///
    /// let closes_at = tenant.close_in(30.days()).await?;
    /// # Ok(())
    /// # }
    /// # fn main() {}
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
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # async fn example(mut tenant: Tenant) -> laravel::Result<()> {
    /// if !tenant.reopen().await? {
    ///     // It wasn't closing, or `tenants:prune` got to it first.
    /// }
    /// # Ok(())
    /// # }
    /// # fn main() {}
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

    /// Closes a ready tenant to ordinary work until you resume or finalize its hold.
    /// Call it again to recover the handle after restarting.
    fn hold(&self, reason: &str) -> impl Future<Output = Result<crate::lifecycle::Hold>> + Send {
        let tenant = Entry::of(self);
        async move {
            let pending = (Tenancy::resolve().await.catalog.pending_of)(self as &dyn Any);
            Box::pin(crate::lifecycle::hold(Entry { pending, ..tenant }, reason)).await
        }
    }

    /// Tears the tenant down for good: no new work runs as it from the moment the teardown is
    /// claimed, then its database, schema or file, and its accounts, are dropped, and its row is
    /// kept, closed, for billing or audit. Returns the teardown, which finishes here unless an
    /// attempt fails, or another process is working on it at that moment: then it's returned
    /// as it is, and that process finishes it.
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # async fn example(acme: Tenant) -> laravel::Result<()> {
    /// let teardown = acme.deprovision().await?;
    /// if !teardown.is_complete() {
    ///     // Another process, such as `tenants:prune`, is tearing it down now.
    /// }
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// Calling it again returns the same teardown, and never starts another. A teardown that
    /// fails partway keeps the tenant closed, and `tenants:prune`, which the provider schedules
    /// hourly, takes it up again where it stopped. A
    /// [`TenantDeprovisioned`](crate::events::TenantDeprovisioned) event is delivered once it
    /// finishes. A tenant can't be opened again: give the customer a new tenant.
    ///
    /// # Errors
    ///
    /// Returns an error when the provider doesn't turn on
    /// [`deprovisioning`](crate::TenancyServiceProvider::deprovisioning) or
    /// [`closing_tenants`](crate::TenancyServiceProvider::closing_tenants), in a tenant's work or
    /// a central transaction, for a pending tenant, for a tenant still being provisioned, when the
    /// tenant changed since this value was loaded, and when an attempt fails: the teardown is
    /// then claimed, and [`deprovisioning`](Self::deprovisioning) finds it.
    fn deprovision(&self) -> impl Future<Output = Result<crate::lifecycle::Deprovisioning>> + Send {
        let tenant = Entry::of(self);

        async move {
            // A value loaded while the tenant was pending, kept after a sign-up was handed it,
            // would otherwise retire that customer: the row it finds is theirs now.
            let pending = (Tenancy::resolve().await.catalog.pending_of)(self as &dyn Any);
            Box::pin(crate::lifecycle::deprovision(Entry { pending, ..tenant })).await
        }
    }

    /// The tenant's teardown, or `None` for a tenant that has none, read from the central
    /// database's writer.
    ///
    /// # Errors
    ///
    /// Returns an error when the provider doesn't turn on
    /// [`deprovisioning`](crate::TenancyServiceProvider::deprovisioning) or
    /// [`closing_tenants`](crate::TenancyServiceProvider::closing_tenants), and when the record
    /// can't be read.
    fn deprovisioning(
        &self,
    ) -> impl Future<Output = Result<Option<crate::lifecycle::Deprovisioning>>> + Send {
        let tenant = Entry::of(self);

        async move { Box::pin(crate::lifecycle::deprovisioning(tenant)).await }
    }

    /// Claims a pending tenant for a new customer, or returns `None` when none is free. Only a
    /// tenant whose database is fully built is handed out, and one another transaction holds a
    /// lock on, such as another sign-up's, is passed over rather than waited for, so `None` can
    /// mean the free ones are all being claimed right now.
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # impl HasPending for Tenant { fn is_pending(&self) -> bool {self.pending_since.is_some()} async fn create_pending() -> laravel::Result<Self> { Err(laravel::abort(500)) } async fn claim_pending(&mut self) -> laravel::Result<bool> {Ok(false)} }
    /// # async fn example() -> laravel::Result<()> {
    /// let tenant = match Tenant::pull_pending().await? {
    ///     Some(tenant) => tenant,
    ///     None => create!(Tenant { slug: "acme", name: "Acme" }).await?,   // and create its database
    /// };
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// Then give it the customer's name. Keep its key: the key names the database that was built
    /// for it.
    ///
    /// Called in central work inside a central transaction, the claim commits or rolls back with
    /// it. Called from another tenant's work, with another connection selected, or in strict mode
    /// outside [`central`](crate::central), it claims in a central context of its own and commits
    /// on its own. Either
    /// way, what's written to the tenant's database isn't part of your central transaction: if
    /// the claim rolls back, the tenant goes back to the pool with whatever was written to it.
    /// Write the customer's own
    /// data only once your outermost central transaction has committed: after it returns, or
    /// from a callback registered with `tx.after_commit(..)` on the handle of the transaction or
    /// savepoint that called this, which goes if that savepoint rolls back. An ambient
    /// `laravel::db::after_commit` inside a transaction on another connection runs when that one
    /// commits, even if your central transaction then rolls back.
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
                // Checked first: a hand-out records its event there, and a missing table would
                // otherwise look like a pool with nothing ready in it.
                crate::lifecycle::require(&tenancy).await?;
                for candidate in Self::only_pending().await? {
                    let selected = Entry::of(&candidate);
                    // A tenant this application is handing out already, in a transaction that
                    // hasn't ended, is passed over: its row is locked until then, and the work
                    // waiting for it may be the work holding it.
                    if !candidate.is_pending()
                        || !tenancy.uses_default_isolation(&selected)
                        || crate::events::is_handing_out(&tenancy, &selected.id)
                    {
                        continue;
                    }
                    // A tenant whose database is still being built, or failed to be, isn't ready
                    // for a customer. Checked before anything is locked, as it reaches the
                    // tenant's database server.
                    // Checked afresh, even on a warm pool: a warm pool says where the tenant was a
                    // moment ago, not that the database there is still its own.
                    let guard = match tenancy.lock_target(&selected) {
                        Ok(guard) => guard,
                        Err(error) if error.is::<crate::MigrationBusy>() => continue,
                        Err(error) => return Err(error),
                    };
                    if !matches!(tenancy.is_built_checked(&selected).await, Ok(true)) {
                        continue;
                    }
                    let Some(id) = crate::sync::parse_key::<Self::Key>(&selected.id) else {
                        continue;
                    };
                    // Claimed with its row locked, and only while it's still the tenant that was
                    // checked: the same primary key, as text too, the same key, database and
                    // server. Another sign-up may have claimed it, or another tenant replaced it,
                    // meanwhile.
                    // Boxed, so a sign-up inside transactions of its own keeps a small future.
                    let claimed = Box::pin(laravel::db::transaction(async |tx| {
                        let same = |found: &Entry| selected.same_target(found);
                        // A row another transaction holds a lock on is passed over rather than
                        // waited for: the work holding it may be the work waiting for this
                        // sign-up, as when an event of the caller's checked the tenant in a
                        // central transaction that's still open.
                        let Some(mut tenant) =
                            framework::find_locked_skipping::<Self>(id.clone()).await?
                        else {
                            return Ok(None);
                        };
                        if !same(&Entry::of(&tenant))
                            || !tenant.is_pending()
                            || !tenant.claim_pending().await?
                        {
                            return Ok(None);
                        }
                        // A closing date the pending tenant had isn't the customer's: cleared in
                        // the claim's transaction, so `tenants:prune` never tears down the tenant
                        // it was handed to, even one that listed it a moment before.
                        (tenancy.catalog.teardown.clear_closing)(Entry::of(&tenant)).await?;
                        // Read back what the claim wrote: a claim that wrote with a query leaves
                        // `tenant` as it was.
                        let claimed = framework::find_locked::<Self>(id.clone())
                            .await?
                            .filter(|claimed| same(&Entry::of(claimed)))
                            .ok_or_else(|| {
                                laravel::Error::msg(format!(
                                    "the pending tenant `{}` changed while it was claimed, so it \
                                     wasn't handed out",
                                    selected.key
                                ))
                            })?;
                        if claimed.is_pending() {
                            return Err(laravel::Error::msg(format!(
                                "`claim_pending` returned `true`, but `is_pending` says `{}` is \
                                 still pending, so it wasn't handed out",
                                selected.key
                            )));
                        }
                        let handing_out = crate::events::handed_out(&tenancy, &selected.id);
                        crate::events::until_central_transaction_ends(handing_out).await?;
                        if let Some(guard) = guard {
                            // Release before waking listeners, or on rollback of the outer claim.
                            tx.after_commit(move || async move {
                                drop(guard);
                                Ok(())
                            })
                            .await?;
                        }
                        // Recorded in the claim's transaction, from the row as the claim left it,
                        // so the event goes out only if the claim commits. Its delivery is
                        // started once this transaction's outermost one commits, and dropped
                        // with it if it rolls back.
                        let handed = Entry::of(&claimed);
                        let operation = laravel::str::ulid().to_string();
                        crate::lifecycle::record(&crate::lifecycle::Fact {
                            kind: crate::lifecycle::Kind::Ready,
                            operation: operation.clone(),
                            tenant_id: handed.id.clone(),
                            tenant_key: handed.key.clone(),
                            location: tenancy.location(&handed)?,
                            source: crate::lifecycle::Source::Pool,
                        })
                        .await?;
                        tx.after_commit(move || async move {
                            crate::lifecycle::wake(crate::lifecycle::Kind::Ready, operation).await;
                            Ok(())
                        })
                        .await?;

                        Ok(Some(claimed))
                    }))
                    .await?;
                    if claimed.is_some() {
                        return Ok(claimed);
                    }
                }

                Ok(None)
            })
            .await
        }
    }
}

impl<T: Tenantable> TenantOperations for T {}

tokio::task_local! {
    /// The primary key of each tenant [`rename`] is saving in this task, and the key it asked
    /// for: its `Updated` event is the rename's own, made once the row was found locked with the
    /// key the rename started from. A rename started by a listener of another's holds both.
    static RENAMING: Vec<(String, String)>;
}

/// The renames under way in the current task.
fn renaming() -> Vec<(String, String)> {
    RENAMING.try_with(Clone::clone).unwrap_or_default()
}

/// Whether [`rename`] is saving the tenant whose primary key is `id`, in the current task.
pub(crate) fn is_renaming(id: &str) -> bool {
    renaming().iter().any(|(renaming, _)| renaming == id)
}

/// Refuses `tenant` under another key than the one [`rename`] asked for, while it saves the
/// tenant in the current task: the model's `updating` hook may have given the row a key nothing
/// has checked yet, such as one a removed tenant's provisioning or attachments are recorded
/// under, and the tenant's own are under the key asked for. Only the rename's own task sees the
/// row before it commits, so only its work, such as the model's `Updated` listeners, is refused.
pub(crate) fn refuse_mid_rename(tenant: &Entry) -> Result<()> {
    let asked = renaming()
        .into_iter()
        .find(|(id, key)| *id == tenant.id && *key != tenant.key)
        .map(|(_, key)| key);
    match asked {
        Some(asked) => Err(laravel::Error::msg(format!(
            "the tenant `{}` is being renamed to `{asked}`, so nothing runs for it under another \
             key until the rename is done",
            tenant.key
        ))),
        None => Ok(()),
    }
}

fn cant_rename(key: &str, why: impl std::fmt::Display) -> laravel::Error {
    laravel::Error::msg(format!("the tenant `{key}` can't be renamed: {why}"))
}

/// The error for a tenant whose key `Tenantable::tenant_key` builds, which a rename can't give.
fn custom_key<T: TenantOperations>(key: &str) -> laravel::Error {
    cant_rename(
        key,
        format!(
            "`{}` builds its key in `Tenantable::tenant_key`, so it can't be given one",
            T::META.name
        ),
    )
}

/// Moves what's recorded for the tenant whose primary key is `id` under the key `from` to `to`.
async fn follow(tenancy: &Tenancy, id: &str, from: &str, to: &str) -> Result<()> {
    if from == to {
        return Ok(());
    }
    if tenancy.provisioning.is_some() {
        crate::provisioning::follow_rename(id, from, to).await?;
    }
    if !tenancy.synced.is_empty() {
        crate::sync::follow_rename(id, from, to).await?;
    }

    Ok(())
}

/// Refuses to give the tenant, whose own records are under `previous`, the key `key`, when a
/// provisioning or an attachment is recorded for its primary key under `key`: one a tenant
/// removed without its model's events left, which the new key would hand it.
async fn refuse_reclaiming(
    tenancy: &Tenancy,
    loaded: &Entry,
    previous: &str,
    key: &str,
) -> Result<()> {
    let provisioned = tenancy.provisioning.is_some()
        && crate::provisioning::claims(&loaded.id, previous, key).await?;
    let synced =
        !tenancy.synced.is_empty() && crate::sync::claims(&loaded.id, previous, key).await?;
    if provisioned || synced {
        return Err(cant_rename(
            &loaded.key,
            format!(
                "what a tenant removed without its model's events left under this primary key is \
                 recorded under `{key}`, which the new key would hand it"
            ),
        ));
    }

    Ok(())
}

async fn rename<T: TenantOperations>(tenant: &mut T, key: String) -> Result<()> {
    let tenancy = Tenancy::resolve().await;
    let loaded = Entry::of(tenant);
    if T::META.route_key == T::META.key.name() {
        return Err(cant_rename(
            &loaded.key,
            format!(
                "`{}` has no route key, so its key is its primary key, which never changes",
                T::META.name
            ),
        ));
    }
    if !crate::tenancy::is_key(&key) {
        return Err(cant_rename(
            &loaded.key,
            format!(
                "`{key}` can't be a tenant key: a key is made of lowercase letters, digits, `-`, \
                 and `_`, and is at most 48 characters long"
            ),
        ));
    }
    if crate::tenancy::reserved(&tenancy.config, &key) {
        return Err(cant_rename(&loaded.key, format!("`{key}` is reserved")));
    }
    // A listener of the tenant's own rename, which sees it under a key that isn't settled yet.
    if is_renaming(&loaded.id) {
        return Err(cant_rename(&loaded.key, "it's being renamed already"));
    }
    if tenancy.provisioning.is_some() {
        crate::provisioning::settle_for(&loaded.id).await?;
    }
    let handle = tenant.clone();
    // What the transaction saved, kept for an error that comes after it commits.
    let committed: std::sync::Mutex<Option<T>> = std::sync::Mutex::new(None);
    // Built inside the central context: a transaction takes its connection when it's built, and
    // in a tenant's work the default connection is the tenant's. The tenant's row, locked, and
    // every write below, would then be outside it, and an error would undo none of them.
    let result =
        scope::central(async {
            db::transaction(async |_| {
            // A database that compares keys without case can find a later tenant whose primary
            // key differs from this value's only in case: that one isn't this value's tenant.
            let Some(before) = framework::locked_row(&handle)
                .await?
                .filter(|row| scope::same_id(&Entry::of(row).id, &loaded.id, loaded.ulid))
            else {
                return Err(cant_rename(&loaded.key, "it was deleted"));
            };
            // A value loaded while the tenant was pending names, once a sign-up was handed it, the
            // customer's tenant: renaming it would give back the customer's model in its place.
            let pending = |tenant: &T| (tenancy.catalog.pending_of)(tenant as &dyn std::any::Any);
            if pending(&handle) != pending(&before) {
                return Err(cant_rename(
                    &loaded.key,
                    "it was handed to a sign-up since this value was loaded: load it again",
                ));
            }
            // Checked against the row, locked: a value kept past another rename, or one loaded for a
            // tenant removed since, whose primary key another tenant was given, would otherwise
            // rename that tenant, and hand it what's recorded under the key the value has.
            let previous = before.tenant_key();
            if previous != loaded.key {
                return Err(cant_rename(
                    &loaded.key,
                    format!(
                        "it's `{previous}` now, renamed since this value was loaded: load it again"
                    ),
                ));
            }
            if previous == key {
                return Ok(None);
            }
            let route = T::META
                .columns
                .iter()
                .find(|field| field.name == T::META.route_key)
                .map(|field| (field.value)(&before));
            let route = match route {
                Some(Value::Text(Some(route))) => route.to_string(),
                _ => {
                    return Err(cant_rename(
                        &loaded.key,
                        format!("`{}::{}` isn't text", T::META.name, T::META.route_key),
                    ));
                }
            };
            // The default key is the route key's text. A key built from other columns can't be
            // given by writing one.
            if route != previous {
                return Err(custom_key::<T>(&loaded.key));
            }
            // Refused here, not only by a unique index, which a table may not have.
            if framework::count_with_route_key::<T>(&key).await? != 0 {
                return Err(cant_rename(&loaded.key, format!("another tenant is `{key}`")));
            }
            // It was recorded with the tenant's key and database, which its run saves as it
            // starts, and would stop for good at a new one.
            if tenancy.provisioning.is_some()
                && crate::provisioning::is_under_way(&loaded.id).await?
            {
                return Err(cant_rename(
                    &loaded.key,
                    "it's being provisioned: rename it once it's ready, or once its provisioning \
                     is cancelled",
                ));
            }
            // A teardown records the key and target it tears down, and finds the tenant by them.
            if crate::lifecycle::deprovisioning_of(&tenancy, &loaded).await? {
                return Err(cant_rename(
                    &loaded.key,
                    "it's being torn down, or was, and its primary key is closed for good",
                ));
            }
            refuse_reclaiming(&tenancy, &loaded, &previous, &key).await?;
            if framework::write_route_key(&before, &route, &key).await? != 1 {
                return Err(cant_rename(
                    &loaded.key,
                    "its row changed while it was renamed",
                ));
            }
            let Some(mut after) = framework::fresh_row(&before).await? else {
                return Err(cant_rename(&loaded.key, "it was deleted"));
            };
            // A key built from other columns can start out equal to the route key, and then not
            // follow it.
            if after.tenant_key() != key {
                return Err(custom_key::<T>(&loaded.key));
            }
            // Before the model is saved, so its `Updated` listeners, inside the transaction, find
            // what's recorded for the tenant under the key the event gives it.
            follow(&tenancy, &loaded.id, &previous, &key).await?;
            let mut saving = renaming();
            saving.push((loaded.id.clone(), key.clone()));
            RENAMING
                .scope(saving, framework::save_from(&mut after, &before))
                .await?;
            // The model's `updating` hook put the old key back. Nothing is renamed, as nothing is
            // when a hook undoes an update, but what else the hook changed is saved.
            if after.tenant_key() == previous
                && framework::write_route_key(&after, &key, &route).await? != 1
            {
                return Err(cant_rename(
                    &loaded.key,
                    "its row changed while it was renamed",
                ));
            }
            // Read again: the hook may have given it another key, or changed other columns.
            let Some(saved) = framework::fresh_row(&after).await? else {
                return Err(cant_rename(&loaded.key, "it was deleted"));
            };
            let renamed = Entry::of(&saved);
            tenancy.database(&renamed)?;
            if renamed.key != key && renamed.key != previous {
                // The hook gave it another key, which is checked as the one asked for was.
                if crate::tenancy::reserved(&tenancy.config, &renamed.key) {
                    return Err(cant_rename(
                        &loaded.key,
                        format!("`{}` is reserved", renamed.key),
                    ));
                }
                if framework::count_with_route_key::<T>(&renamed.key).await? != 1 {
                    return Err(cant_rename(
                        &loaded.key,
                        format!("another tenant is `{}`", renamed.key),
                    ));
                }
                // What's the tenant's own is under the key asked for now.
                refuse_reclaiming(&tenancy, &loaded, &key, &renamed.key).await?;
            }
            follow(&tenancy, &loaded.id, &key, &renamed.key).await?;

            *committed.lock().unwrap_or_else(PoisonError::into_inner) = Some(saved.clone());

            Ok(Some(saved))
        })
        .await
        })
        .await;
    match result {
        Ok(Some(saved)) => *tenant = saved,
        Ok(None) => {}
        // An `Updated` listener that runs once the transaction commits failed: the tenant was
        // renamed, and this value says so.
        Err(error) if error.is::<db::AfterCommitError>() => {
            if let Some(saved) = committed
                .into_inner()
                .unwrap_or_else(PoisonError::into_inner)
            {
                *tenant = saved;
            }
            return Err(error);
        }
        Err(error) => return Err(error),
    }

    Ok(())
}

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
    // From the writer, as binding read it: a replica that's behind could miss a tenant saved a
    // moment ago, which the work is already bound to.
    let mut tenant = find_fresh::<T>(key).await?;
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

/// Finds the tenant whose key is `key`, read from the central database's writer, for commands
/// that change it: a replica that's behind could miss a tenant saved a moment ago, or hold one
/// from before its last change. With more than one tenant under the key, the first is returned,
/// as `find` returns it.
pub(crate) async fn find_fresh<T: Tenantable>(key: String) -> Result<Option<T>> {
    Ok(scope::central(framework::where_route_key::<T>(key))
        .await?
        .into_iter()
        .next())
}

/// The URL of `path` on `host`, with the scheme of `app`, the application's URL, and its port
/// when `host` doesn't name one.
pub(crate) fn url_on(app: &str, host: &str, path: &str) -> String {
    let scheme = app.split_once("://").map_or("https", |(scheme, _)| scheme);
    let port = match crate::tenancy::port_of(app) {
        Some(port) if crate::tenancy::port_of(host).is_none() => format!(":{port}"),
        _ => String::new(),
    };

    format!("{scheme}://{host}{port}/{}", path.trim_start_matches('/'))
}

type Boxed<T> = Pin<Box<dyn Future<Output = Result<T>> + Send>>;

/// A missing declaration and a bad stored value must never mean the same thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Selection {
    Configured,
    Stored(crate::Isolation),
    Invalid,
}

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
    pub isolation: Selection,
    pub down: bool,
    /// When a tenant that's down is expected back up, for the `Retry-After` of its responses.
    pub down_until: Option<Timestamp>,
    pub pending: bool,
    /// What lets the package's own provisioning bind the tenant before it's ready. Only
    /// `provisioning` sets it, and never on an entry it hands out.
    pub permit: Option<crate::provisioning::Permit>,
}

impl Entry {
    // A pending model kept past handout still names the same row and storage.
    // Compare its original pending state when coordinating with a sign-up.
    fn for_database(mut self, tenancy: &Tenancy, model: &dyn Any) -> Self {
        if tenancy.migration_locks.is_some() {
            self.pending = (tenancy.catalog.pending_of)(model);
        }
        self
    }

    /// Whether work that waited for a lock or a connection still has its original tenant.
    pub(crate) fn same_target(&self, current: &Self) -> bool {
        scope::same_id(&self.id, &current.id, current.ulid)
            && self.key == current.key
            && self.isolation == current.isolation
            && self.database == current.database
            && self.server == current.server
    }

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

    /// The tenant, as [`open`](Self::open) gives it, for the request that named it. Only here does
    /// a `503` say when to try again: anywhere else, the error could become the response of
    /// another tenant's request, or a central one's, and that response would carry this tenant's
    /// maintenance.
    pub(crate) fn open_to_request(self) -> Result<Self> {
        let until = self.down_until;

        self.open().map_err(|error| {
            // A pending tenant's `404` never says that it's down as well.
            if !error.is::<crate::http::TenantDownForMaintenance>() {
                return error;
            }
            match until.and_then(seconds_until) {
                Some(seconds) => error.with_header(RETRY_AFTER, seconds),
                None => error,
            }
        })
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
            isolation: match T::isolation_column() {
                None => Selection::Configured,
                Some(column) => match framework::value_of(column, tenant).as_str() {
                    "schema" => Selection::Stored(crate::Isolation::Schema),
                    "database" => Selection::Stored(crate::Isolation::Database),
                    _ => Selection::Invalid,
                },
            },
            down: false,
            down_until: None,
            pending: false,
            permit: None,
        }
    }
}

/// The whole seconds left until `at` by Laravel's clock, rounded up so nobody is told to come back
/// early, or `None` once it has passed.
fn seconds_until(at: Timestamp) -> Option<i64> {
    let left = at.duration_since(laravel::now().timestamp());

    (left.is_positive()).then(|| left.as_secs() + i64::from(left.subsec_nanos() > 0))
}

type Admission = Arc<
    dyn Fn(String) -> Boxed<(Option<Entry>, Option<crate::provisioning::Record>)> + Send + Sync,
>;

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
    pub isolation_column: Option<&'static str>,
    pub model: &'static str,
    /// The table the tenants are kept in, in the central database.
    pub table: &'static str,
    pub primary_key: &'static str,
    pub route_key: &'static str,
    pub find: Find,
    /// Finds the tenant whose primary key, as text, is the one given, read from the central
    /// database's writer.
    pub fresh_by_id: Find,
    pub admission: Admission,
    /// Finds the tenant whose primary key, as text, is the one given, and locks its row until the
    /// current transaction ends, as `tenants:prune` does before it deletes one.
    pub locked_by_id: Find,
    /// Finds the tenant whose primary key, as text, is the one given, as it's committed now, with
    /// a shared lock on its row until the current transaction ends.
    pub shared_by_id: Find,
    pub find_by_domain: Find,
    pub all: Arc<dyn Fn() -> Boxed<Vec<Entry>> + Send + Sync>,
    /// Puts the tenant with the key down for maintenance, or brings it back up, when the provider
    /// turns maintenance mode on.
    pub maintain: Option<fn(Entry, bool) -> Boxed<()>>,
    /// The pool of pending tenants, when the provider turns it on.
    pub pending: Option<Pending>,
    /// Closing tenants, when the provider turns them on.
    pub closing: Option<crate::closing::Closing>,
    /// Whether the provider turns on `.deprovisioning()`.
    pub deprovisioning: bool,
    /// What teardown does to the application's model.
    pub teardown: crate::lifecycle::Teardown,
    /// The column of the application's model that holds when a tenant closes, as a
    /// [`ClosesAt`](crate::closing::ClosesAt).
    pub closes_at: Option<Arc<dyn Any + Send + Sync>>,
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
    /// Whether a value of the application's model is pending, as it was loaded, when the
    /// provider turns pending tenants on.
    pub pending_of: PendingOf,
}

type Named = Arc<dyn Fn(String) -> Boxed<Vec<Entry>> + Send + Sync>;
type PendingOf = Arc<dyn Fn(&dyn Any) -> bool + Send + Sync>;

/// What the provider turns on for the application's tenant model, beyond [`Tenantable`].
pub(crate) struct Abilities<T> {
    pub down: Option<fn(&T) -> bool>,
    pub down_until: Option<fn(&T) -> Option<Timestamp>>,
    pub pending: Option<fn(&T) -> bool>,
    pub maintain: Option<fn(Entry, bool) -> Boxed<()>>,
    pub pool: Option<Pending>,
    pub closes_at: Option<crate::closing::ClosesAt<T>>,
    pub deprovisioning: bool,
    pub find_with: Option<Load<T>>,
}

impl<T> Default for Abilities<T> {
    fn default() -> Self {
        Self {
            down: None,
            down_until: None,
            pending: None,
            maintain: None,
            pool: None,
            closes_at: None,
            deprovisioning: false,
            find_with: None,
        }
    }
}

impl<T> Clone for Abilities<T> {
    fn clone(&self) -> Self {
        Self {
            down: self.down,
            down_until: self.down_until,
            pending: self.pending,
            maintain: self.maintain,
            pool: self.pool,
            closes_at: self.closes_at,
            deprovisioning: self.deprovisioning,
            find_with: self.find_with.clone(),
        }
    }
}

impl<T: MaintenanceMode> Abilities<T> {
    pub(crate) fn maintenance_mode(&mut self) {
        self.down = Some(T::is_down_for_maintenance);
        self.down_until = Some(T::maintenance_ends_at);
        self.maintain = Some(|tenant, down| Box::pin(maintain::<T>(tenant, down)));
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
    /// Claims the pending tenant and deletes its row, in one transaction with the row locked,
    /// and says what it did. The tenant is found again by its primary key and
    /// must still have the key, database and server it was selected with, and still be pending.
    pub remove: fn(Entry) -> Boxed<Removal>,
}

/// What [`Pending::remove`] did.
pub(crate) enum Removal {
    /// The tenant was claimed or changed since it was selected, and is left as it is.
    Kept,
    /// The row is gone, and with it the tenant. A listener of the deletion that failed once it
    /// committed left its error.
    Removed(Option<laravel::Error>),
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
            remove: |selected| {
                Box::pin(async move {
                    let Some(id) = crate::sync::parse_key::<T::Key>(&selected.id) else {
                        return Ok(Removal::Kept);
                    };
                    let tenancy = Tenancy::resolve().await;

                    // Found, claimed and deleted in one transaction, by its primary key, with its
                    // row locked: a sign-up can't be handed it in between, and a rename can't give
                    // its key to another tenant before the row goes. Built inside the central
                    // context, as a transaction takes its connection when it's built: outside it,
                    // in strict mode, there's no connection to take.
                    // Which way this transaction went: an `AfterCommitError` alone doesn't say, as
                    // a listener's own transaction on another connection can return one that
                    // rolls this one back.
                    let observed = std::sync::Mutex::new(None);
                    let removed = scope::central(async {
                        laravel::db::transaction(async |tx| {
                            *observed.lock().unwrap_or_else(PoisonError::into_inner) =
                                Some(tx.observe());
                            let Some(mut tenant) = framework::find_locked::<T>(id.clone()).await?
                            else {
                                return Ok(false);
                            };
                            // The same tenant, compared field by field as it's stored rather than by
                            // where its database is, so a tenant whose stored database name isn't a
                            // valid one can still be removed.
                            let found = Entry::of(&tenant);
                            if !selected.same_target(&found)
                                || !tenant.is_pending()
                                || !tenant.claim_pending().await?
                            {
                                return Ok(false);
                            }
                            // Events kept about its database don't run as it from now on.
                            drop(crate::events::handed_out(&tenancy, &found.id));
                            framework::delete(tenant).await?;

                            Ok(true)
                        })
                        .await
                    })
                    .await;

                    match removed {
                        Ok(true) => Ok(Removal::Removed(None)),
                        Ok(false) => Ok(Removal::Kept),
                        // Committed: only a listener of the deletion failed after, and the row
                        // is gone.
                        Err(error)
                            if error.is::<laravel::db::AfterCommitError>()
                                && observed
                                    .into_inner()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .is_some_and(|observer| {
                                        observer.outcome()
                                            == Some(laravel::db::TransactionOutcome::Committed)
                                    }) =>
                        {
                            Ok(Removal::Removed(Some(error)))
                        }
                        Err(error) => Err(error),
                    }
                })
            },
        }
    }
}

/// Puts the tenant down for maintenance, or brings it back up.
///
/// `selected` is the tenant as the command found it. The change is made to that tenant alone,
/// found again by its primary key and locked until the change commits: a key given to another
/// tenant since, or a tenant renamed or moved since, is refused, and of two changes at once, only
/// the one that changed something is announced.
async fn maintain<T: MaintenanceMode>(selected: Entry, down: bool) -> Result<()> {
    let tenancy = Tenancy::resolve().await;
    let key = selected.key.clone();
    let gone = || laravel::abort_with(404, format!("there's no tenant `{key}`"));
    let Some(id) = crate::sync::parse_key::<T::Key>(&selected.id) else {
        return Err(gone());
    };
    let location = tenancy.location(&selected)?;

    // Built inside the central context, like a rename's: a transaction takes its connection when
    // it's built.
    let subject = scope::central(async {
        laravel::db::transaction(async |_| {
            let Some(mut tenant) = framework::find_locked::<T>(id.clone()).await? else {
                return Err(gone());
            };
            // The same tenant, by its primary key as text too: a database that compares text
            // without case finds a later tenant whose key differs only in case.
            let same = |found: &Entry| -> Result<bool> {
                Ok(scope::same_id(&selected.id, &found.id, found.ulid)
                    && found.key == selected.key
                    && tenancy.location(found)? == location)
            };
            let found = Entry::of(&tenant);
            if !same(&found)? {
                return Err(laravel::Error::msg(format!(
                    "the tenant `{key}` changed after it was selected: it's `{}` now, under the \
                     primary key `{}`, or its database moved, so it's left as it is",
                    found.key, found.id
                )));
            }

            let was = tenant.is_down_for_maintenance();
            if down {
                tenant.put_down_for_maintenance().await?;
            } else {
                tenant.bring_up_from_maintenance().await?;
            }

            // The command says the tenant is down, so it must be: a method that wrote something
            // `is_down_for_maintenance` doesn't read leaves it taking requests.
            // Read again by primary key: a method that writes with a query leaves `tenant` as it
            // was.
            let tenant = framework::find_locked::<T>(id.clone())
                .await?
                .ok_or_else(gone)?;
            // A method that wrote the key or the database would leave another tenant behind.
            if !same(&Entry::of(&tenant))? {
                return Err(laravel::Error::msg(format!(
                    "the tenant `{key}` isn't the tenant it was after its maintenance method ran, \
                     so the change is undone"
                )));
            }
            if tenant.is_down_for_maintenance() != down {
                let (method, state) = if down {
                    ("put_down_for_maintenance", "up")
                } else {
                    ("bring_up_from_maintenance", "down")
                };

                return Err(laravel::Error::msg(format!(
                    "`{method}` ran, but `is_down_for_maintenance` says `{key}` is still {state}"
                )));
            }

            // Only a transition is announced, not a repeat.
            if was == down {
                return Ok(None);
            }
            crate::events::subject(&tenancy, &Entry::of(&tenant)).await
        })
        .await
    })
    .await?;

    let happened = if down { Happened::Down } else { Happened::Up };
    match subject {
        Some(subject) => crate::events::dispatch(subject, happened).await,
        None => Ok(()),
    }
}

impl Catalog {
    pub fn of<T: Tenantable>(abilities: &Abilities<T>) -> Self {
        let (down, pending) = (abilities.down, abilities.pending);
        let down_until = abilities.down_until;
        // The tenant, as down or pending when the provider turns those on and it is.
        let entry = move |tenant: &T| Entry {
            down: down.is_some_and(|down| down(tenant)),
            down_until: down_until.and_then(|until| until(tenant)),
            pending: pending.is_some_and(|pending| pending(tenant)),
            ..Entry::of(tenant)
        };

        Self {
            pending_of: Arc::new(move |tenant: &dyn Any| {
                tenant
                    .downcast_ref::<T>()
                    .is_some_and(|tenant| pending.is_some_and(|pending| pending(tenant)))
            }),
            isolation_column: T::isolation_column().map(|column| column.name()),
            model: T::META.name,
            table: T::META.table,
            primary_key: T::META.key.name(),
            route_key: T::META.route_key,
            find: Arc::new(move |key| {
                Box::pin(async move { Ok(find::<T>(key).await?.as_ref().map(entry)) })
            }),
            admission: Arc::new(move |id| {
                Box::pin(async move {
                    let (current, record) = crate::provisioning::joined::<T>(id).await?;
                    Ok((current.as_ref().map(entry), record))
                })
            }),
            fresh_by_id: Arc::new(move |id| {
                Box::pin(async move {
                    let Some(key) = crate::sync::parse_key::<T::Key>(&id) else {
                        return Ok(None);
                    };
                    let tenant = scope::central(framework::find_fresh::<T>(key)).await?;

                    Ok(tenant.as_ref().map(entry))
                })
            }),
            locked_by_id: Arc::new(move |id| {
                Box::pin(async move {
                    let Some(key) = crate::sync::parse_key::<T::Key>(&id) else {
                        return Ok(None);
                    };
                    let tenant = scope::central(framework::find_locked::<T>(key)).await?;

                    Ok(tenant.as_ref().map(entry))
                })
            }),
            shared_by_id: Arc::new(move |id| {
                Box::pin(async move {
                    let Some(key) = crate::sync::parse_key::<T::Key>(&id) else {
                        return Ok(None);
                    };
                    let tenant = scope::central(framework::find_shared::<T>(key)).await?;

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
            deprovisioning: abilities.deprovisioning,
            teardown: crate::lifecycle::Teardown::of::<T>(),
            closes_at: abilities
                .closes_at
                .map(|column| Arc::new(column) as Arc<dyn Any + Send + Sync>),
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
    fn post_wait_target_checks_match_the_lean_model() {
        use super::{Entry, Selection};

        for line in include_str!("../proofs/targets.txt").lines() {
            let [typed, recorded, current, expected] = line
                .split_whitespace()
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            let before = Entry {
                key: "acme".into(),
                id: recorded.into(),
                ulid: typed.parse().unwrap(),
                database: None,
                server: None,
                isolation: Selection::Stored(crate::Isolation::Database),
                down: false,
                down_until: None,
                pending: false,
                permit: None,
            };
            // Exercise every subset of the four routing fields for each identity pair.
            assert_eq!(expected.len(), 16);
            for (mask, result) in expected.bytes().enumerate() {
                let mut after = before.clone();
                after.id = current.into();
                if mask & 1 != 0 {
                    after.key = "globex".into();
                }
                if mask & 2 != 0 {
                    after.isolation = Selection::Stored(crate::Isolation::Schema);
                }
                if mask & 4 != 0 {
                    after.database = Some("moved".into());
                }
                if mask & 8 != 0 {
                    after.server = Some("other".into());
                }
                assert_eq!(
                    before.same_target(&after),
                    result == b'1',
                    "{line}, mask {mask}"
                );
            }
        }
    }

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

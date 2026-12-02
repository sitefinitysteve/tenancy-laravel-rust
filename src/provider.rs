use std::marker::PhantomData;

use laravel::config::app::Environment;
use laravel::config::queue::{ConnectionConfig as QueueConnection, FailedJobs};
use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::db::Migrations;
use laravel::foundation::ServiceProvider;

use crate::config::TenancyConfig;
use crate::http::{IdentifyTenant, ScopeSessionsToDomain};
use crate::tenancy::Tenancy;
use crate::tenant::{Catalog, Tenantable};
use crate::testing::databases;

/// Installs tenancy into an application, for the tenants kept in the model `T`.
///
/// ```ignore
/// use tenancy::TenancyServiceProvider;
///
/// Application::configure()
///     .with_providers(|providers| {
///         providers.add(
///             TenancyServiceProvider::<Tenant>::new()
///                 .migrations(laravel::db::migrations!("database/migrations/tenant")),
///         );
///     })
/// ```
pub struct TenancyServiceProvider<T> {
    migrations: Migrations,
    tenants: PhantomData<fn() -> T>,
}

impl<T: Tenantable> TenancyServiceProvider<T> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            migrations: Migrations::default(),
            tenants: PhantomData,
        }
    }

    /// Sets the migrations that build each tenant's database.
    ///
    /// Keep them in `database/migrations/tenant`. Your application's own `migrations!` call doesn't
    /// read subdirectories, so the two sets never mix.
    #[must_use]
    pub fn migrations(mut self, migrations: Migrations) -> Self {
        self.migrations = migrations;
        self
    }
}

impl<T: Tenantable> Default for TenancyServiceProvider<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Tenantable> ServiceProvider for TenancyServiceProvider<T> {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);

        // Workers look for jobs in the central database, so that's where a tenant's jobs wait,
        // along with its failed jobs and batches. Without this, the database queue would follow
        // the tenant's connection, and store each job where no worker looks.
        let central = config
            .section::<TenancyConfig>()
            .central_connection
            .clone()
            .unwrap_or_else(|| config.database.default.clone());
        for connection in config.queue.connections.values_mut() {
            if let QueueConnection::Database(queue) = connection {
                queue.connection.get_or_insert_with(|| central.clone());
            }
        }
        if let FailedJobs::Database(failed) = &mut config.queue.failed {
            failed.connection.get_or_insert_with(|| central.clone());
        }
        config.queue.batches.connection.get_or_insert(central);
    }

    fn register(&self, app: &mut Registrar) {
        let config = app.config();
        let name = config
            .section::<TenancyConfig>()
            .central_connection
            .clone()
            .unwrap_or_else(|| config.database.default.clone());
        let central = config.database.connections.get(&name).cloned();
        let configured = config.section::<TenancyConfig>().database_prefix.clone();
        let mut settings = config.section::<TenancyConfig>().clone();
        let testing = config.app.env == Environment::Testing;
        if testing {
            // Each test's tenants get databases of their own, which later test runs clean up.
            settings.database_prefix = databases::prefix(&settings.database_prefix);
        }

        app.discover(env!("CARGO_CRATE_NAME"));

        // On every request, whichever group its route is in, so that no route on a tenant's
        // domain runs as the central application. It goes after Laravel's own global middleware,
        // which reject a host you don't trust before anything is looked up for it, and ahead of
        // the `web` group, so a tenant's session is read from the tenant's database.
        app.middleware().append(IdentifyTenant::BY_HOST);
        app.middleware().web(|web| {
            // After the session starts, so a session can't follow its cookie to another tenant.
            web.append(ScopeSessionsToDomain);
        });
        app.middleware().api(|api| {
            api.prepend(IdentifyTenant::BY_HEADER);
        });

        if let Some(central) = central {
            app.instance(Tenancy::new(
                settings,
                Catalog::of::<T>(),
                self.migrations.clone(),
                (name, central),
                testing.then_some(configured),
            ));
        }
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let tenancy = app.resolve::<Tenancy>().await.map_err(|_| {
            laravel::abort_with(
                500,
                "tenancy needs a central database connection: set `DB_CONNECTION` and `DATABASE_URL`, \
                 or name a connection your application configures with `TENANCY_CENTRAL_CONNECTION`",
            )
        })?;
        let (central, _) = &tenancy.central;

        if T::META.connection != Some(central.as_str()) {
            return Err(laravel::abort_with(
                500,
                format!(
                    "`{model}` holds your tenants, so it belongs to the central database: \
                     declare it with `#[model(connection = \"{central}\")]`",
                    model = T::META.name,
                ),
            ));
        }
        tenancy
            .migrations
            .validate()
            .map_err(|error| laravel::abort_with(500, format!("tenant {error}")))?;
        tenancy.isolation()?;
        tenancy.search_path()?;
        tenancy.central_url()?;

        Ok(())
    }
}

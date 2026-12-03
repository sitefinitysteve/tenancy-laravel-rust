use std::marker::PhantomData;

use laravel::config::app::Environment;
use laravel::config::queue::{ConnectionConfig as QueueConnection, FailedJobs};
use laravel::config::workflow::StoreConfig as WorkflowStore;
use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::db;
use laravel::db::Migrations;
use laravel::db::sqlx::AssertSqlSafe;
use laravel::event::Event;
use laravel::foundation::ServiceProvider;
use laravel::model::Deleted;
use laravel::session::StartSession;

use crate::config::TenancyConfig;
use crate::http::{IdentifyTenant, ScopeSessionsToDomain};
use crate::scope;
use crate::sync::{self, Resource, Synced};
use crate::tenancy::{Isolation, Tenancy, central_schema_statements, is_key};
use crate::tenant::{Catalog, Entry, Tenantable};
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
    synced: Vec<Resource>,
    tenants: PhantomData<fn() -> T>,
}

impl<T: Tenantable> TenancyServiceProvider<T> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            migrations: Migrations::default(),
            synced: Vec::new(),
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

    /// Copies `M`'s records into the tenants they're attached to, and keeps the copies up to date.
    ///
    /// ```ignore
    /// TenancyServiceProvider::<Tenant>::new()
    ///     .migrations(laravel::db::migrations!("database/migrations/tenant"))
    ///     .sync::<User>();
    /// ```
    ///
    /// See [`Synced`](crate::Synced) for declaring what's copied.
    #[must_use]
    pub fn sync<M: Synced>(mut self) -> Self {
        self.synced.push(Resource::of::<M>());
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
        // along with its failed jobs, its batches, and its workflow runs. Without this, each would
        // follow the tenant's connection, and be stored where no worker looks.
        let central = config.database.default.clone();
        // With `TENANCY_CENTRAL_SCHEMA`, the central connection is put in that schema, which is
        // made first, so that a database that's new, as each test's is, can be migrated.
        let statements = central_schema_statements(config.section::<TenancyConfig>());
        if let Some(mut connection) = config.database.connections.get(&central).cloned() {
            for statement in statements {
                connection = connection.initialize(AssertSqlSafe(statement));
            }
            config.database.add_connection(&central, connection);
        }
        for connection in config.queue.connections.values_mut() {
            if let QueueConnection::Database(queue) = connection {
                queue.connection.get_or_insert_with(|| central.clone());
            }
        }
        if let FailedJobs::Database(failed) = &mut config.queue.failed {
            failed.connection.get_or_insert_with(|| central.clone());
        }
        for store in config.workflow.stores.values_mut() {
            if let WorkflowStore::Database(store) = store {
                store.connection.get_or_insert_with(|| central.clone());
            }
        }
        config.queue.batches.connection.get_or_insert(central);
    }

    fn register(&self, app: &mut Registrar) {
        let config = app.config();
        let name = config.database.default.clone();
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
            // Straight after the session starts, so a session can't follow its cookie to another
            // tenant, and ahead of the request forgery check, so its forgery token can't either.
            if web.contains::<StartSession>() {
                web.replace((StartSession, ScopeSessionsToDomain));
            } else {
                web.append(ScopeSessionsToDomain);
            }
        });
        app.middleware().api(|api| {
            api.prepend(IdentifyTenant::BY_HEADER);
        });

        if !self.synced.is_empty() {
            for resource in &self.synced {
                (resource.listen)(app.events());
            }
            // A deleted tenant's attachments go with it, so no later tenant given its key could be
            // mistaken for it.
            app.events().listen(|event: Event<Deleted<T>>| {
                let id = Entry::of(&event.model).id;

                sync::forget_tenant(id)
            });
        }

        if let Some(central) = central {
            let mut tenancy = Tenancy::new(
                settings,
                Catalog::of::<T>(),
                self.migrations.clone(),
                (name, central),
                testing.then_some(configured),
            );
            tenancy.synced.clone_from(&self.synced);
            app.instance(tenancy);
        }
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let tenancy = app.resolve::<Tenancy>().await.map_err(|_| {
            laravel::abort_with(
                500,
                "tenancy needs a default database connection: set `DB_CONNECTION` and `DATABASE_URL`",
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
        tenancy.central_schema()?;
        // A reserved key that isn't a key would never match one, and reserve nothing.
        if let Some(entry) = tenancy
            .config
            .reserved_keys
            .iter()
            .find(|entry| !is_key(&entry.trim().to_ascii_lowercase()))
        {
            return Err(laravel::abort_with(
                500,
                format!(
                    "`{entry}` in `TENANCY_RESERVED_KEYS` can't be a tenant key, so it reserves nothing: list keys \
                     such as `www`, made of letters, digits, `-`, and `_`, not hosts"
                ),
            ));
        }
        if !tenancy.synced.is_empty() && tenancy.isolation()? == Isolation::Rows {
            return Err(laravel::abort_with(
                500,
                "synced models aren't supported with `TENANCY_ISOLATION=rows` yet: a copy's link column \
                 would need to be unique within each tenant. Use `database` or `schema` isolation",
            ));
        }
        let mut names = std::collections::HashSet::new();
        for resource in &tenancy.synced {
            if !names.insert(resource.name) {
                return Err(laravel::abort_with(
                    500,
                    format!(
                        "`{}` is registered with `.sync::<..>()` twice, or shares its table with another synced model",
                        resource.model
                    ),
                ));
            }
            (resource.check)(&tenancy)?;
        }
        if tenancy.config.schema_roles && tenancy.isolation()? == Isolation::Schema {
            // Each tenant's role is named after its schema, so the prefix is all that keeps the
            // package's roles apart from every other.
            tenancy.role_prefix()?;
        }
        if tenancy.config.database_users {
            if tenancy.isolation()? != Isolation::Database {
                return Err(laravel::abort_with(
                    500,
                    "`TENANCY_DATABASE_USERS` gives each tenant's database a user of its own, so it \
                     needs `TENANCY_ISOLATION=database`",
                ));
            }
            // Working out a user for the central server checks that it's MySQL or MariaDB, and
            // that there's an `APP_KEY` to work passwords out from.
            tenancy.database_user(tenancy.central_url()?, "")?;
        }

        // The statements that put the central connection in its schema were added before your
        // own configuration ran. A connection your configuration replaced has lost them.
        let statements = central_schema_statements(&tenancy.config);
        let kept = statements.iter().all(|statement| {
            tenancy
                .central
                .1
                .init_sql
                .iter()
                .any(|sql| sql.as_str() == statement)
        });
        if !kept {
            return Err(laravel::abort_with(
                500,
                format!(
                    "`TENANCY_CENTRAL_SCHEMA` puts the `{central}` connection in its schema, and your \
                     configuration replaced that connection afterwards: change the connection you're given \
                     instead of adding a new one under its name"
                ),
            ));
        }

        // Workers look for jobs, and for workflow runs to advance, in the central database. A
        // database queue or workflow store with no connection of its own follows the default one,
        // which inside a tenant is the tenant's.
        let config = laravel::config();
        let queue = config
            .queue
            .connections
            .iter()
            .find_map(|(name, queue)| match queue {
                QueueConnection::Database(queue) if queue.connection.is_none() => {
                    Some(name.as_str())
                }
                _ => None,
            });
        let unpinned = queue
            .map(|name| format!("the `{name}` queue connection"))
            .or_else(|| match &config.queue.failed {
                FailedJobs::Database(failed) if failed.connection.is_none() => {
                    Some("the failed jobs table".to_owned())
                }
                _ => None,
            })
            .or_else(|| {
                config
                    .queue
                    .batches
                    .connection
                    .is_none()
                    .then(|| "the job batches table".to_owned())
            })
            .or_else(|| {
                config
                    .workflow
                    .stores
                    .iter()
                    .find_map(|(name, store)| match store {
                        WorkflowStore::Database(store) if store.connection.is_none() => {
                            Some(format!("the `{name}` workflow store"))
                        }
                        _ => None,
                    })
            });
        if let Some(unpinned) = unpinned {
            return Err(laravel::abort_with(
                500,
                format!(
                    "{unpinned} has no database connection of its own, so what a tenant queues would be kept in \
                     the tenant's database, where no worker looks: give it `.connection(\"{central}\")`"
                ),
            ));
        }

        if tenancy.config.strict {
            // Last, once Laravel has set its own database up on the central connection: from
            // here on, the default connection is one that doesn't exist.
            db::manager().set_default_connection(scope::NOWHERE);
        }

        Ok(())
    }
}

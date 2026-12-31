use std::marker::PhantomData;

use laravel::cache::MemoryStore;
use laravel::config::app::Environment;
use laravel::config::cache::StoreConfig as CacheStore;
use laravel::config::queue::{ConnectionConfig as QueueConnection, FailedJobs};
use laravel::config::workflow::StoreConfig as WorkflowStore;
use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::db;
use laravel::db::AssertSqlSafe;
use laravel::db::Migrations;
use laravel::event::Event;
use laravel::foundation::ServiceProvider;
use laravel::model::{Created, Deleted, IntoEager, Updated};
use laravel::session::StartSession;

use crate::config::TenancyConfig;
use crate::http::{IdentifyTenant, ReadSessionsCentrally, ScopeSessionsToDomain};
use crate::run::TenantCommand;
use crate::scope;
use crate::sync::{self, Resource, Synced};
use crate::tenancy::{Isolation, Tenancy, central_schema_statements, is_key};
use crate::tenant::{self, Abilities, Catalog, Entry, HasPending, MaintenanceMode, Tenantable};
use crate::testing::databases;

/// Installs tenancy into an application, for the tenants kept in the model `T`.
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
/// # impl Tenantable for Tenant {}
/// use tenancy::TenancyServiceProvider;
///
/// // In an application, use your tenant migration directory, usually database/migrations/tenant.
/// laravel::db::migrations!(fn tenant_migrations = "tests/database/migrations/tenant");
///
/// # fn register() {
/// Application::configure()
///     .with_providers(|providers| {
///         providers.add(
///             TenancyServiceProvider::<Tenant>::new()
///                 .migrations(tenant_migrations()),
///         );
///     });
/// # }
/// # fn main() {}
/// ```
pub struct TenancyServiceProvider<T> {
    migrations: Migrations,
    migration_locks: Option<std::path::PathBuf>,
    synced: Vec<Resource>,
    tenant_commands: Vec<TenantCommand>,
    settings: bool,
    public_slugs: Option<String>,
    provisioning: Option<crate::provisioning::Recipe>,
    abilities: Abilities<T>,
    tenants: PhantomData<fn() -> T>,
}

impl<T: Tenantable> TenancyServiceProvider<T> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            migrations: Migrations::default(),
            migration_locks: None,
            synced: Vec::new(),
            tenant_commands: Vec::new(),
            settings: false,
            public_slugs: None,
            provisioning: None,
            abilities: Abilities::default(),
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

    /// Coordinates tenant migrations and drops across processes on one machine.
    /// Give every process the same private, persistent, absolute directory on local disk.
    /// A busy target returns [`crate::MigrationBusy`] immediately.
    #[must_use]
    pub fn coordinate_migrations(mut self, directory: impl Into<std::path::PathBuf>) -> Self {
        self.migration_locks = Some(directory.into());
        self
    }

    /// Copies `M`'s records into the tenants they're attached to, and keeps the copies up to date.
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # use tenancy::TenancyServiceProvider;
    /// # fn tenant_migrations() -> laravel::db::Migrations { Default::default() }
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/sync.rs"));
    /// # impl Synced for User {
    /// #     type TenantModel = Member;
    /// #     fn columns() -> Columns<Self, Member> {
    /// #         Columns::linked_by(Member::user_id).column(User::name, Member::name)
    /// #     }
    /// # }
    /// # async fn example() -> laravel::Result<()> {
    /// TenancyServiceProvider::<Tenant>::new()
    ///     .migrations(tenant_migrations())
    ///     .sync::<User>();
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// See [`Synced`](crate::Synced) for declaring what's copied.
    #[must_use]
    pub fn sync<M: Synced>(mut self) -> Self {
        self.synced.push(Resource::of::<M>());
        self
    }

    /// Lets `tenants:run` run your command `C` once for each tenant, as that tenant:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # use tenancy::TenancyServiceProvider;
    /// # fn tenant_migrations() -> laravel::db::Migrations { Default::default() }
    /// # use laravel::console::command;
    /// #[command("digest:send")]
    /// pub async fn send_digest(#[arg(long)] dry_run: bool) -> laravel::Result<()> {
    ///     Ok(())
    /// }
    ///
    /// # fn register() {
    /// TenancyServiceProvider::<Tenant>::new()
    ///     .migrations(tenant_migrations())
    ///     .tenant_command::<send_digest>();
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// Then `laravel tenants:run digest:send -- --dry-run` runs it for every tenant, one after
    /// another. A command that runs until it's stopped, such as a server or a worker, can't be
    /// registered.
    #[must_use]
    pub fn tenant_command<C: laravel::console::Command>(mut self) -> Self {
        self.tenant_commands.push(TenantCommand::of::<C>());
        self
    }

    /// Accept editable addresses under a separate subdomain, such as north.sites.example.com.
    /// Add a central migration containing `tenancy::slugs::table!();`.
    #[must_use]
    pub fn public_slugs(mut self, prefix: impl Into<String>) -> Self {
        self.public_slugs = Some(prefix.into());
        self
    }

    /// Gives each tenant settings of its own, kept in your central database: see
    /// [`tenancy::settings`](mod@crate::settings) for the table they need.
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # use tenancy::TenancyServiceProvider;
    /// # fn tenant_migrations() -> laravel::db::Migrations { Default::default() }
    /// # async fn example() -> laravel::Result<()> {
    /// TenancyServiceProvider::<Tenant>::new()
    ///     .migrations(tenant_migrations())
    ///     .settings();
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// A tenant's settings are deleted with its row.
    #[must_use]
    pub fn settings(mut self) -> Self {
        self.settings = true;
        self
    }

    /// Sets new tenants up in the background with the recipe `R`, and keeps every tenant closed
    /// until its setup is done: see [`tenancy::provisioning`](crate::provisioning) for the table it
    /// needs.
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # use tenancy::TenancyServiceProvider;
    /// # fn tenant_migrations() -> laravel::db::Migrations { Default::default() }
    /// # use tenancy::provisioning::{Provision, Provisioned, Setup};
    /// # async fn seed_defaults() -> laravel::Result<()> { Ok(()) }
    /// # async fn create_owner() -> laravel::Result<()> { Ok(()) }
    /// # async fn send_welcome_mail(_: &str, _: &str) -> laravel::Result<()> { Ok(()) }
    /// # struct Onboard;
    /// # impl Provision for Onboard { const NAME: &'static str = "onboard"; async fn setup(_: &Setup<'_>) -> laravel::Result<()> {Ok(())} }
    /// # async fn example() -> laravel::Result<()> {
    /// TenancyServiceProvider::<Tenant>::new()
    ///     .migrations(tenant_migrations())
    ///     .provision_with::<Onboard>();
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// Then [`tenant.provision()`](crate::TenantOperations::provision) sets a new tenant up. A
    /// tenant made before provisioning was turned on stays closed until `provisioning:adopt`
    /// records it. The provider schedules `provisioning:dispatch` every minute, to start what a
    /// crash left unstarted.
    #[must_use]
    pub fn provision_with<R: crate::provisioning::Provision>(mut self) -> Self {
        self.provisioning = Some(crate::provisioning::Recipe::of::<R>());
        self
    }

    /// Lets tenants be put down for maintenance, as [`MaintenanceMode`] records it, with
    /// `tenants:down` and `tenants:up`. A tenant that's down answers its requests with a `503`.
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # use tenancy::TenancyServiceProvider;
    /// # fn tenant_migrations() -> laravel::db::Migrations { Default::default() }
    /// # impl tenancy::MaintenanceMode for Tenant {
    /// #     fn is_down_for_maintenance(&self) -> bool { self.down_since.is_some() }
    /// #     async fn put_down_for_maintenance(&mut self) -> laravel::Result<()> { Ok(()) }
    /// #     async fn bring_up_from_maintenance(&mut self) -> laravel::Result<()> { Ok(()) }
    /// # }
    /// # async fn example() -> laravel::Result<()> {
    /// TenancyServiceProvider::<Tenant>::new()
    ///     .migrations(tenant_migrations())
    ///     .maintenance_mode();
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    #[must_use]
    pub fn maintenance_mode(mut self) -> Self
    where
        T: MaintenanceMode,
    {
        self.abilities.maintenance_mode();
        self
    }

    /// Keeps a pool of tenants built ahead of time, as [`HasPending`] records it, with
    /// `tenants:pending-create` and `tenants:pending-clear`. A pending tenant answers its
    /// requests with a `404`, and [`pull_pending`](crate::TenantOperations::pull_pending) hands
    /// one out.
    #[must_use]
    pub fn pending_tenants(mut self) -> Self
    where
        T: HasPending,
    {
        self.abilities.pending_tenants();
        self
    }

    /// Lets tenants close at a set time, kept in the column given: a nullable timestamp on your
    /// tenants table.
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # use tenancy::TenancyServiceProvider;
    /// # fn tenant_migrations() -> laravel::db::Migrations { Default::default() }
    /// # async fn example() -> laravel::Result<()> {
    /// TenancyServiceProvider::<Tenant>::new()
    ///     .migrations(tenant_migrations())
    ///     .closing_tenants(Tenant::closes_at);
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// [`close_in`](crate::TenantOperations::close_in) sets the time, and
    /// [`reopen`](crate::TenantOperations::reopen) clears it. `tenants:prune` deletes each
    /// tenant whose time has come, with its database, and the provider schedules it hourly.
    #[must_use]
    pub fn closing_tenants(
        mut self,
        column: laravel::model::Column<T, Option<laravel::time::Timestamp>>,
    ) -> Self {
        self.abilities.closes_at = Some(column);
        self
    }

    /// Lets tenants be torn down for good with
    /// [`deprovision`](crate::TenantOperations::deprovision), which keeps each one's row closed.
    /// `tenants:prune`, which the provider schedules hourly, takes up a teardown that stopped
    /// partway. [`closing_tenants`](Self::closing_tenants) turns this on too.
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # use tenancy::TenancyServiceProvider;
    /// # fn tenant_migrations() -> laravel::db::Migrations { Default::default() }
    /// # async fn example() -> laravel::Result<()> {
    /// TenancyServiceProvider::<Tenant>::new()
    ///     .migrations(tenant_migrations())
    ///     .deprovisioning();
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    #[must_use]
    pub fn deprovisioning(mut self) -> Self {
        self.abilities.deprovisioning = true;
        self
    }

    /// Loads these relations of the tenant whenever the current tenant is read, so
    /// `Tenant::current()` and [`Current<Tenant>`](crate::http::Current) hand them over already
    /// loaded.
    ///
    /// Pass a relation method, such as `Tenant::domains`, or a tuple of them:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # use laravel::model::{HasMany, model};
    /// # use laravel::time::Timestamp;
    /// # use tenancy::{HasPending, TenantOperations as _, Tenantable};
    /// # #[model(connection = "central", route_key = "slug")]
    /// # pub struct Tenant {
    /// #     pub id: i64,
    /// #     #[has_many] pub domains: HasMany<Domain>,
    /// #     #[has_many] pub plan: HasMany<Plan>,
    /// #     pub slug: String,
    /// #     pub name: String,
    /// #     pub database: Option<String>,
    /// #     pub database_server: Option<String>,
    /// #     pub isolation: String,
    /// #     pub domain: String,
    /// #     pub pending_since: Option<Timestamp>,
    /// #     pub down_since: Option<Timestamp>,
    /// #     pub closes_at: Option<Timestamp>,
    /// # }
    /// # #[model] pub struct Domain {pub id: i64, pub tenant_id: i64}
    /// # #[model] pub struct Plan {pub id: i64, pub tenant_id: i64}
    /// # impl Tenantable for Tenant {}
    /// # use tenancy::TenancyServiceProvider;
    /// # fn tenant_migrations() -> laravel::db::Migrations { Default::default() }
    /// # async fn example() -> laravel::Result<()> {
    /// TenancyServiceProvider::<Tenant>::new()
    ///     .migrations(tenant_migrations())
    ///     .find_with((Tenant::plan, Tenant::domains));
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// The relations are read from the central database, next to the tenant, once for each
    /// request or job.
    #[must_use]
    pub fn find_with<R>(mut self, relations: R) -> Self
    where
        R: IntoEager<T> + Clone + Send + Sync + 'static,
    {
        self.abilities.find_with = Some(tenant::load(relations));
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

        if let Some(roots) = env.get::<String>("TENANCY_SUBDOMAIN_ROOTS") {
            config.set(crate::config::TenantRoots(
                roots
                    .split(',')
                    .map(|root| root.trim().trim_end_matches('.').to_ascii_lowercase())
                    .collect(),
            ));
        }

        if let Some(namespace) = env.get::<String>("TENANCY_TEST_NAMESPACE") {
            config.set(databases::Shared(namespace));
        }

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

        // The package's tenant stores, unless the application defines a store of the same name,
        // which boot then refuses.
        for &name in crate::cache::STORES {
            if !config.cache.stores.contains_key(name) {
                config.cache.add_store(name, CacheStore::custom(name));
            }
        }
    }

    fn register(&self, app: &mut Registrar) {
        let config = app.config();
        let name = config.database.default.clone();
        let central = config.database.connections.get(&name).cloned();
        let configured = config.section::<TenancyConfig>().database_prefix.clone();
        let mut settings = config.section::<TenancyConfig>().clone();
        let postgres = config.section::<crate::PostgresConfig>().clone();
        let testing = config.app.env == Environment::Testing;
        if let Some(shared) = config.get::<databases::Shared>() {
            assert!(
                testing,
                "TENANCY_TEST_NAMESPACE is only available in testing"
            );
            settings.database_prefix = shared.prefix(&settings.database_prefix);
        } else if testing {
            // Each test's tenants get databases of their own, which later test runs clean up.
            settings.database_prefix = databases::prefix(&settings.database_prefix);
        }

        app.discover(env!("CARGO_CRATE_NAME"));
        app.cache()
            .extend(crate::cache::MEMORY, |app, definition| async move {
                Ok(crate::cache::TenantStore::packaged(
                    MemoryStore::default(),
                    &app.config().cache.prefix,
                    definition.name(),
                ))
            })
            .extend(crate::cache::DATABASE, |app, definition| async move {
                crate::cache::database_store(app.config(), definition.name())
            })
            // Registered without the `redis` feature too, so a store using the driver reaches
            // boot, which says how to turn the feature on.
            .extend(crate::cache::REDIS, |app, definition| async move {
                crate::cache::redis_store(app.config(), definition.name())
            });
        // A tenant is put down for maintenance on purpose, so its `503`s aren't failures to log.
        app.errors()
            .dont_report::<crate::http::TenantDownForMaintenance>();

        // On every request, whichever group its route is in, so that no route on a tenant's
        // domain runs as the central application. It goes after Laravel's own global middleware,
        // which reject a host you don't trust before anything is looked up for it, and ahead of
        // the `web` group, so a tenant's session is read from the tenant's database.
        app.middleware().append(IdentifyTenant::BY_HOST);
        app.middleware().web(|web| {
            // Ahead of the session, which a tenant's signed URL on a central domain reads there.
            web.prepend(ReadSessionsCentrally);
            // Straight after the session starts, so a session can't follow its cookie to another
            // tenant, and ahead of the request forgery check, so its forgery token can't either.
            if web.contains::<StartSession>() {
                web.replace((StartSession, ScopeSessionsToDomain));
            } else {
                web.append(ScopeSessionsToDomain);
            }
        });
        app.middleware().api(|api| {
            // `ScopeSessionsToDomain` runs after `IdentifyTenant::BY_HEADER` so a `stateful_api()`
            // session can't follow its cookie from one tenant (or central) to another.
            api.prepend(ScopeSessionsToDomain);
            api.prepend(IdentifyTenant::BY_HEADER);
        });

        if !self.synced.is_empty() {
            for resource in &self.synced {
                (resource.listen)(app.events());
            }
            // A deleted tenant's attachments go with it, so no later tenant given its key could be
            // mistaken for it. At dispatch, inside any transaction the tenant is deleted in, so a
            // tenant given its primary key in the same transaction never finds them.
            app.events().listen_at_dispatch(|event: Event<Deleted<T>>| {
                let id = Entry::of(&event.model).id;

                sync::forget_tenant(id)
            });
        }

        if self.settings {
            // A deleted tenant's settings go with it, though no later tenant given its key could
            // read them: they belong to its primary key. At dispatch, so a tenant given that primary
            // key in the same transaction doesn't inherit them.
            app.events().listen_at_dispatch(|event: Event<Deleted<T>>| {
                crate::settings::forget_tenant(Entry::of(&event.model).id)
            });
        }

        let (synced, with_settings, provisioned) = (
            !self.synced.is_empty(),
            self.settings,
            self.provisioning.is_some(),
        );
        if provisioned {
            // A provisioning's run cancelled with `workflow:cancel` cancels the provisioning as it
            // happens, before or after the run claimed it. A cancelled run gives up its unique key
            // and `workflow:prune` deletes it later, so nothing else would keep a provisioning it
            // hadn't claimed from being started again. At dispatch, in the transaction the run is
            // cancelled in, if any.
            app.events().listen_at_dispatch(
                |event: Event<laravel::workflow::events::RunCancelled>| {
                    crate::provisioning::record_cancelled(event.run_id, event.workflow.clone())
                },
            );
        }
        if synced || with_settings || provisioned {
            // A tenant is told apart from the tenants before it by its primary key, which is never
            // given to a later one. Rows a tenant removed without its model's events left under
            // its primary key can only be that tenant's, since a tenant just created owns
            // nothing: they're forgotten, so it never takes them for its own. At dispatch, so
            // they go in the transaction the tenant is created in.
            app.events()
                .listen_at_dispatch(move |event: Event<Created<T>>| {
                    let id = Entry::of(&event.model).id;
                    async move {
                        if synced {
                            sync::forget_tenant(id.clone()).await?;
                        }
                        if with_settings {
                            crate::settings::forget_tenant(id.clone()).await?;
                        }
                        if provisioned {
                            crate::provisioning::forget_tenant(id).await?;
                        }

                        Ok(())
                    }
                });
        }
        if synced || provisioned {
            // A tenant's attachments and provisioning are recorded under its key. An update can't
            // say which key the row had before it wrote: the old value it reports is the model's
            // own, which may be from before another rename, or of a tenant removed since whose
            // primary key another was given. So only `rename` carries them, having checked the
            // row with its lock held, and an update that changes the route key is refused: inside
            // a transaction it's rolled back, and otherwise nothing follows the tenant, which
            // with provisioning stays closed.
            app.events()
                .listen_at_dispatch(move |event: Event<Updated<T>>| {
                    let renamed = event
                        .changes
                        .iter()
                        .any(|change| change.column == T::META.route_key);
                    let tenant = Entry::of(&event.model);
                    let refused = renamed && !tenant::is_renaming(&tenant.id);
                    async move {
                        if !refused {
                            return Ok(());
                        }

                        Err(laravel::Error::msg(format!(
                            "the tenant `{}` was given its key by an update, which leaves what's \
                             recorded under its old key behind: rename tenants with \
                             `tenant.rename(..)`. Inside a transaction, the update is rolled back; \
                             otherwise, give it its old key back, then rename it",
                            tenant.key
                        )))
                    }
                });
        }

        if self.provisioning.is_some() {
            // A deleted tenant's provisioning goes with it, so a later tenant given its primary
            // key, as SQLite can give, isn't taken for ready. At dispatch, inside any transaction
            // the tenant is deleted in, so a tenant given its primary key in that same transaction
            // starts a provisioning of its own instead of finding this one.
            app.events().listen_at_dispatch(|event: Event<Deleted<T>>| {
                crate::provisioning::forget_tenant(Entry::of(&event.model).id)
            });
            app.schedule()
                .command("provisioning:dispatch")
                .every_minute()
                .without_overlapping();
            // A provisioning's run is saved, then its next step queued. A process that stops in
            // between leaves a run that only Laravel's `workflow:recover` wakes.
            app.schedule()
                .command("workflow:recover")
                .every_five_minutes()
                .without_overlapping();
        }

        let teardown = self.abilities.deprovisioning || self.abilities.closes_at.is_some();
        if self.provisioning.is_some() || self.abilities.pool.is_some() || teardown {
            // A lifecycle event is recorded with the change it announces and delivered by a
            // queued job. A process that stops before the job is queued, or a listener that
            // fails, leaves it to this sweep.
            app.schedule()
                .command("tenants:dispatch-events")
                .every_minute()
                .without_overlapping();
        }

        if teardown {
            app.schedule()
                .command("tenants:prune")
                .hourly()
                .without_overlapping();
        }

        if let Some(central) = central {
            let mut tenancy = Tenancy::new(
                settings,
                postgres,
                Catalog::of::<T>(&self.abilities),
                self.migrations.clone(),
                (name, central),
                testing.then_some(configured),
            );
            tenancy.synced.clone_from(&self.synced);
            tenancy.tenant_commands.clone_from(&self.tenant_commands);
            tenancy.settings = self.settings;
            tenancy.public_slugs.clone_from(&self.public_slugs);
            tenancy.migration_locks.clone_from(&self.migration_locks);
            tenancy.provisioning = self.provisioning;
            app.instance(tenancy);
        }
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let tenancy = app.resolve::<Tenancy>().await.map_err(|_| {
            laravel::Error::msg("tenancy needs a default database connection: set `DB_CONNECTION` and `DATABASE_URL`",
            )
        })?;
        crate::slugs::validate(&tenancy)?;
        let (central, _) = &tenancy.central;

        if T::META.connection != Some(central.as_str()) {
            return Err(laravel::Error::msg(format!(
                "`{model}` holds your tenants, so it belongs to the central database: \
                     declare it with `#[model(connection = \"{central}\")]`",
                model = T::META.name,
            )));
        }
        tenancy
            .migrations
            .validate()
            .map_err(|error| laravel::Error::msg(format!("tenant {error}")))?;
        if let Some(path) = &tenancy.migration_locks
            && (!path.is_absolute()
                || !path.is_dir()
                || tenancy.config.isolation == Isolation::Rows)
        {
            return Err(laravel::Error::msg(
                "coordinate_migrations needs an existing absolute directory and database or schema isolation",
            ));
        }
        if let Some(roots) = laravel::config().get::<crate::config::TenantRoots>() {
            let central = tenancy.central_domains();
            if roots.0.is_empty()
                || roots
                    .0
                    .iter()
                    .any(|root| root.is_empty() || !central.contains(root))
            {
                return Err(laravel::Error::msg(
                    "TENANCY_SUBDOMAIN_ROOTS must list central host names without ports, canonical first",
                ));
            }
        }
        tenancy.validate_isolation()?;
        tenancy.search_path()?;
        tenancy.validate_postgres_logins()?;
        check_tenant_stores(tenancy.cache_isolation(), tenancy.config.strict)?;
        tenancy.central_schema()?;
        // A reserved key that isn't a key would never match one, and reserve nothing.
        if let Some(entry) = tenancy
            .config
            .reserved_keys
            .iter()
            .find(|entry| !is_key(&entry.trim().to_ascii_lowercase()))
        {
            return Err(laravel::Error::msg(format!(
                "`{entry}` in `TENANCY_RESERVED_KEYS` can't be a tenant key, so it reserves nothing: list keys \
                     such as `www`, made of letters, digits, `-`, and `_`, not hosts"
            )));
        }
        if !tenancy.synced.is_empty() && tenancy.config.isolation == Isolation::Rows {
            return Err(laravel::Error::msg(
                "synced models aren't supported with `TENANCY_ISOLATION=rows` yet: a copy's link column \
                 would need to be unique within each tenant. Use `database` or `schema` isolation",
            ));
        }
        if tenancy.catalog.deprovisioning && tenancy.config.isolation == Isolation::Rows {
            return Err(laravel::Error::msg(
                "deprovisioning isn't supported with `TENANCY_ISOLATION=rows` yet: a torn-down tenant's \
                 rows in the shared tables can't be checked gone. Use `database` or `schema` isolation",
            ));
        }
        if tenancy.catalog.closing.is_some() && tenancy.config.isolation == Isolation::Rows {
            return Err(laravel::Error::msg(
                "closing tenants isn't supported with `TENANCY_ISOLATION=rows` yet: a closed tenant's key \
                 would be free for a new tenant before its rows in the shared tables were deleted. Use \
                 `database` or `schema` isolation",
            ));
        }
        if let Some(recipe) = tenancy.provisioning {
            recipe.check()?;
            if tenancy.config.isolation == Isolation::Rows {
                return Err(laravel::Error::msg(
                    "provisioning isn't supported with `TENANCY_ISOLATION=rows` yet: the package can't \
                     yet check that a tenant's shared tables are ready. Use `database` or `schema` isolation",
                ));
            }
            if tenancy.catalog.pending.is_some() {
                return Err(laravel::Error::msg(
                    "provisioning and pending tenants can't be turned on together yet: a pending tenant \
                     would need a provisioning of its own. Take `.pending_tenants()` or \
                     `.provision_with::<..>()` away",
                ));
            }
            // A provisioning survives a crash only when its run is kept in a database, and goes on
            // only when a worker picks its steps up.
            let config = laravel::config();
            if !matches!(
                config.workflow.stores.get(&config.workflow.default),
                Some(WorkflowStore::Database(_))
            ) {
                return Err(laravel::Error::msg(format!(
                    "provisioning keeps each tenant's setup in a workflow run, so the default workflow \
                     store, `{}`, must be a `database` store, which survives a restart",
                    config.workflow.default
                )));
            }
            let queue = config.queue.connections.get(&config.queue.default);
            if matches!(
                queue,
                Some(QueueConnection::Sync | QueueConnection::Discard) | None
            ) {
                return Err(laravel::Error::msg(format!(
                    "provisioning sets tenants up on your queue workers, so the default queue \
                     connection, `{}`, can't be `sync` or `discard`: use a queue a worker reads",
                    config.queue.default
                )));
            }
            // A step that fails is tried again after a delay, which an SQS FIFO queue refuses.
            let fifo = match queue {
                Some(QueueConnection::Sqs(sqs)) => Some(sqs),
                Some(QueueConnection::Cloud(cloud)) => Some(&cloud.connection),
                _ => None,
            }
            .is_some_and(|sqs| is_fifo(&sqs.queue, &sqs.suffix));
            if fifo {
                return Err(laravel::Error::msg(format!(
                    "provisioning retries a failed step after a delay, which the SQS FIFO queue of the \
                     default queue connection, `{}`, can't hold: use a standard queue",
                    config.queue.default
                )));
            }
        }
        let mut names = std::collections::HashSet::new();
        for resource in &tenancy.synced {
            if !names.insert(resource.name) {
                return Err(laravel::Error::msg(format!(
                    "`{}` is registered with `.sync::<..>()` twice, or shares its table with another synced model",
                    resource.model
                )));
            }
            (resource.check)(&tenancy)?;
        }
        // A parameter the signature check leaves out could be rewritten by anyone, and a tenant's
        // signed URL names its tenant in this one.
        if laravel::config()
            .app
            .signed_url_ignore
            .iter()
            .any(|ignored| ignored == crate::url::TENANT)
        {
            return Err(laravel::Error::msg(format!(
                "`{}` names the tenant a signed URL is for, so the signature must cover it: take it out \
                 of `APP_SIGNED_URL_IGNORE`",
                crate::url::TENANT
            )));
        }
        let mut commands = std::collections::HashSet::new();
        for command in &tenancy.tenant_commands {
            if command.long_running {
                return Err(laravel::Error::msg(format!(
                    "`{}` runs until it's stopped, so `tenants:run` can't run it once for each tenant: \
                     take `.tenant_command::<..>()` away for it",
                    command.name
                )));
            }
            if command.name.starts_with("tenants:") {
                return Err(laravel::Error::msg(format!(
                    "`{}` is named like the package's own `tenants:*` commands, which `tenants:run` doesn't run: \
                     take `.tenant_command::<..>()` away for it",
                    command.name
                )));
            }
            if !commands.insert(command.name.as_str()) {
                return Err(laravel::Error::msg(format!(
                    "`{}` is registered with `.tenant_command::<..>()` twice",
                    command.name
                )));
            }
        }
        if !std::time::Duration::from(tenancy.config.open_tenant_wait).is_zero()
            && tenancy.config.max_open_tenants == 0
        {
            return Err(laravel::Error::msg(
                "`TENANCY_OPEN_TENANT_WAIT` is how long work waits for room under `TENANCY_MAX_OPEN_TENANTS`, \
                 which is `0`, no limit: set a limit, or unset the wait",
            ));
        }
        if tenancy.config.schema_users {
            if !tenancy.config.schema_roles || !tenancy.uses_schemas() {
                return Err(laravel::Error::msg(
                    "`TENANCY_SCHEMA_USERS` has each tenant's connection sign in as the tenant's own \
                     PostgreSQL role, so it needs `TENANCY_SCHEMA_ROLES=true` and either `TENANCY_ISOLATION=schema` or an isolation column",
                ));
            }
            // Working out a password checks that there's an `APP_KEY` to work it out from.
            tenancy.schema_password("", "")?;
        }
        if tenancy.config.schema_roles && tenancy.uses_schemas() {
            // Each tenant's role is named after its schema, so the prefix is all that keeps the
            // package's roles apart from every other.
            tenancy.role_prefix()?;
        }
        if tenancy.config.database_users {
            if !tenancy.mixed() && tenancy.config.isolation != Isolation::Database {
                return Err(laravel::Error::msg(
                    "`TENANCY_DATABASE_USERS` gives each tenant's database a user of its own, so it \
                     needs `TENANCY_ISOLATION=database` or an isolation column",
                ));
            }
            // Working out a user for the central server checks that it's MySQL, MariaDB, or
            // PostgreSQL, and that there's an `APP_KEY` to work passwords out from.
            tenancy.database_user(tenancy.central_url()?, "", "")?;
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
            return Err(laravel::Error::msg(format!(
                "`TENANCY_CENTRAL_SCHEMA` puts the `{central}` connection in its schema, and your \
                     configuration replaced that connection afterwards: change the connection you're given \
                     instead of adding a new one under its name"
            )));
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
            return Err(laravel::Error::msg(format!(
                "{unpinned} has no database connection of its own, so what a tenant queues would be kept in \
                     the tenant's database, where no worker looks: give it `.connection(\"{central}\")`"
            )));
        }

        // Tenants' pools are told apart from your own connections by their names alone, on every
        // query, so no connection of yours may look like one.
        if let Some(name) = config
            .database
            .connections
            .keys()
            .find(|name| scope::is_tenant_pool(name))
        {
            return Err(laravel::Error::msg(format!(
                "the database connection `{name}` has a name like a tenant's own connection \
                     (`tenant_` with a `#` in it): rename it"
            )));
        }
        // Every query and transaction on a tenant's pool has to come from work bound to that pool.
        // And a tenant's SQLite connection never opens another database file.
        db::manager().before_executing(|query| {
            scope::check_query(&query.connection)?;
            if query.driver == db::Driver::Sqlite
                && scope::is_tenant_pool(&query.connection)
                && let Some(reason) = crate::sqlite_guard::refusal(&query.sql)
            {
                return Err(laravel::Error::msg(format!(
                    "a tenant's SQLite connection can't reach another database file, so the \
                     statement was refused: {reason}"
                )));
            }

            Ok(())
        });
        db::manager().before_starting_transaction(|connection, _| scope::check_query(connection));

        if tenancy.config.strict {
            // Last, once Laravel has set its own database up on the central connection: from
            // here on, the default connection is one that doesn't exist.
            db::manager().set_default_connection(scope::NOWHERE);
        }

        Ok(())
    }
}

/// Whether the SQS queue `queue`, with the connection's `suffix`, is a FIFO queue, named the way
/// Laravel Rust names it: a full URL as it is, the suffix put before a `.fifo` the name ends
/// with, and after the name otherwise.
fn is_fifo(queue: &str, suffix: &str) -> bool {
    if queue.starts_with("https://") || queue.starts_with("http://") {
        return queue.ends_with(".fifo");
    }

    queue.ends_with(".fifo") || format!("{queue}{suffix}").ends_with(".fifo")
}

/// Refuses a cache store your application defines under the name of one of the package's tenant
/// stores with another driver: code that picks the store by its name would expect tenants kept
/// apart, and get a store that shares every entry.
fn check_tenant_stores(isolation: Isolation, strict: bool) -> laravel::Result<()> {
    let config = laravel::config();
    let cache = &config.cache;
    for &name in crate::cache::RESERVED {
        let Some(store) = cache.stores.get(name) else {
            continue;
        };
        if !matches!(store, CacheStore::Custom(_)) || !store.driver().eq_ignore_ascii_case(name) {
            return Err(laravel::Error::msg(format!(
                "the cache store `{name}` needs the `{name}` driver, which keeps each tenant's \
                 entries apart, but your application defines it with the `{driver}` driver: \
                 rename your store",
                driver = store.driver(),
            )));
        }
    }

    // `tenant-redis` without the feature would otherwise be an unknown store, or one the
    // application defines with a driver every tenant shares, and never a tenant store.
    let wants_redis = cache.default.eq_ignore_ascii_case(crate::cache::REDIS)
        || cache.stores.contains_key(crate::cache::REDIS)
        || cache.stores.values().any(|store| {
            matches!(store, CacheStore::Custom(_))
                && store.driver().eq_ignore_ascii_case(crate::cache::REDIS)
        });
    if cfg!(not(feature = "redis")) && wants_redis {
        return Err(crate::cache::missing_redis_feature());
    }

    // A queue that keeps oversized payloads in the cache reads each one back in the worker
    // before it knows the job's tenant. In a tenant store the worker can't find it, and neither
    // in a database store on the work's own connection, which a tenant's dispatch writes to the
    // tenant's database, or, in strict mode, where the worker reads before it's central; Laravel
    // then drops the job as unreadable.
    for (name, connection) in &config.queue.connections {
        let (overflow, remedy) = match connection {
            QueueConnection::Sqs(sqs) => (
                sqs.overflow.as_ref(),
                "set `SQS_OVERFLOW_STORE` to it, or name it with \
                 `SqsOverflow::new().store(..)` if you set the connection up in code",
            ),
            QueueConnection::Cloud(cloud) => (
                cloud.connection.overflow.as_ref(),
                "pick it as the managed queue's overflow store in Laravel Cloud, or set \
                 `CLOUD_QUEUE_OVERFLOW_STORE` to it if the overflow isn't set up there",
            ),
            _ => (None, ""),
        };
        let Some(overflow) = overflow else {
            continue;
        };
        let store = overflow.store.as_deref().unwrap_or(&cache.default);
        let leaves = crate::check::cache_leaves(cache, store);
        let why = if leaves
            .iter()
            .any(|(_, store)| crate::check::is_tenant_store(store))
        {
            "a tenant store"
        } else if (isolation != Isolation::Rows || strict)
            && leaves.iter().any(|(_, store)| {
                matches!(store, CacheStore::Database(database) if database.connection.is_none())
            })
        {
            "a database store on the work's own connection"
        } else {
            continue;
        };
        return Err(laravel::Error::msg(format!(
            "the queue connection `{name}` keeps oversized payloads in the cache store `{store}`, \
             {why}, where a worker can't read them before it knows the job's tenant, so those \
             jobs would be lost: give it a store every worker shares, such as `redis` or a \
             database store on a central connection with no read replicas, and {remedy}"
        )));
    }

    // A failover store that mixes tenant stores with others would hand an operation a tenant
    // store refuses, or a key it can't name, to a store that shares every tenant's entries.
    for (name, store) in &cache.stores {
        if !matches!(store, CacheStore::Failover(_)) {
            continue;
        }
        let leaves = crate::check::cache_leaves(cache, name);
        let tenant = leaves
            .iter()
            .filter(|(_, store)| crate::check::is_tenant_store(store))
            .count();
        if tenant > 0 && tenant < leaves.len() {
            return Err(laravel::Error::msg(format!(
                "the failover cache store `{name}` mixes tenant stores with stores that every \
                 tenant shares: fail over only between tenant stores, or only between others"
            )));
        }

        // A worker reads signals outside a tenant. In strict mode that read fails even
        // on a healthy database. Laravel then skips it for every job during the cooldown.
        // Only the default gets those reads. Laravel defines an unused failover by default.
        if !strict || name != &cache.default {
            continue;
        }
        let mut follows_work = false;
        let mut shared = false;
        for (_, store) in leaves {
            match store {
                CacheStore::Discard => {}
                CacheStore::Database(database)
                    if database.connection.is_none()
                        && (isolation != Isolation::Schema || !database.table.contains('.')) =>
                {
                    follows_work = true;
                }
                _ => shared = true,
            }
        }
        if follows_work && shared {
            return Err(laravel::Error::msg(format!(
                "with `TENANCY_STRICT`, the default cache store `{name}` can send tenant values \
                 to a shared fallback after a queue worker checks its signals. Use `tenant-database` \
                 or `tenant-redis`, or fail over only between tenant stores"
            )));
        }
    }

    // The persistent stores the application uses: the default and what it fails over to, and
    // any it defines under a name of its own. The package's own unused stores need nothing.
    let mut used = crate::check::cache_leaves(cache, &cache.default);
    for name in cache.stores.keys() {
        if crate::cache::RESERVED.contains(&name.as_str()) {
            continue;
        }
        for (leaf, store) in crate::check::cache_leaves(cache, name) {
            if !used.iter().any(|(used, _)| *used == leaf) {
                used.push((leaf, store));
            }
        }
    }
    for (name, store) in used {
        if !matches!(store, CacheStore::Custom(_))
            || !crate::cache::is_persistent_driver(store.driver())
        {
            continue;
        }
        crate::cache::persistent_prefix(&cache.prefix, &name)?;
        #[cfg(feature = "redis")]
        if store.driver().eq_ignore_ascii_case(crate::cache::REDIS) {
            crate::cache::redis_connections(&config, &name)?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_fifo;

    #[test]
    fn a_fifo_queue_is_found_however_its_name_is_made() {
        assert!(is_fifo("signups.fifo", ""));
        assert!(is_fifo("signups.fifo", "-production"));
        assert!(is_fifo("signups", ".fifo"));
        assert!(is_fifo(
            "https://sqs.us-east-1.amazonaws.com/123/signups.fifo",
            "-production"
        ));
        assert!(!is_fifo("signups", "-production"));
        assert!(!is_fifo(
            "https://sqs.us-east-1.amazonaws.com/123/signups",
            ".fifo"
        ));
    }
}

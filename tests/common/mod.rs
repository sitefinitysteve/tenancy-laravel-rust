//! A small application that installs the package, for the tests to run against.

#![allow(dead_code)]

pub mod sweep;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use laravel::Application;
use laravel::auth::{Auth, Authenticatable, Passwords, RememberToken};
use laravel::foundation::ApplicationBuilder;
use laravel::hash::PasswordHash;
use laravel::http::{JsonStream, Next, Request, Response, Streamed, middleware};
use laravel::model::{self, Changes, Draft, HasMany, Hooks, create, model, update};
use laravel::queue::{Queueable, job};
use laravel::routing::Params;
use laravel::routing::Router;
use laravel::session::Session;
use laravel::time::Timestamp;
use laravel::time::ToSpan;
use tenancy::broadcast::TenantChannel;
use tenancy::http::Current;
use tenancy::http::{IdentifyTenantByPath, RequireCentral, RequireTenant, ScopeSessions};
use tenancy::prelude::*;
use tenancy::queue::TenantAware;
use tenancy::sync::Columns;
use tenancy::{Database, HasPending, MaintenanceMode, Synced, TenancyServiceProvider, Tenantable};

laravel::db::migrations!(fn tenant_migrations = "tests/database/migrations/tenant");
laravel::db::migrations!(fn central_migrations = "tests/database/migrations");

#[model(connection = "central", route_key = "slug", hooks)]
pub struct Tenant {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub database: Option<String>,
    pub closes_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[has_many]
    pub domains: HasMany<Domain>,
}

/// How many changes to a tenant whose key starts `racing-` have reached its `updating` hook.
static RACING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Waits, for up to two seconds, until a second change to a `racing-` tenant reaches the hook,
/// so two changes made at once have both read the tenant before either writes, unless something
/// keeps the second from reading it until the first is done.
async fn race() {
    use std::sync::atomic::Ordering;

    RACING.fetch_add(1, Ordering::SeqCst);
    let started = std::time::Instant::now();
    while RACING.load(Ordering::SeqCst) < 2 && started.elapsed() < std::time::Duration::from_secs(2)
    {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// A new key starting `refused-` is refused, one starting `undone-` is put back (and one starting
/// `undone-reviewed-` also names the tenant `Reviewed`), and one starting `hooked-` gets `-final`
/// added, so tests can see how a rename treats the model's own hook. A change to a tenant whose
/// key starts `racing-` waits for another, so tests can make two at once.
impl Hooks for Tenant {
    async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
        if self.slug.starts_with("racing-") {
            race().await;
        }
        if !changes.has(Tenant::slug) {
            return Ok(());
        }
        if self.slug.starts_with("refused-") {
            return Err(laravel::Error::msg("the model refused the key"));
        }
        if self.slug.starts_with("undone-") {
            // One that's reviewed is saved with another change all the same.
            if self.slug.starts_with("undone-reviewed-") {
                self.name = "Reviewed".to_owned();
            }
            self.slug = changes.old(Tenant::slug).clone();
        }
        if self.slug.starts_with("hooked-") && !self.slug.ends_with("-final") {
            self.slug.push_str("-final");
        }

        Ok(())
    }
}

/// A domain of a tenant's own, kept in the central database beside it.
#[model(connection = "central")]
pub struct Domain {
    pub id: i64,
    pub tenant_id: i64,
    pub domain: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// The next domain lookup says it has read the tenant on the first channel, then waits on the
/// second before it answers, so a test can change things while a lookup is under way.
pub static LOOKUP_GATE: std::sync::Mutex<
    Option<(
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    )>,
> = std::sync::Mutex::new(None);

/// Holds the next domain lookup once it has read its tenant. Wait on the first receiver for it to
/// get there, and send on the sender to let it go on.
pub fn hold_next_lookup() -> (
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (reached, waiting) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel();
    *LOOKUP_GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((reached, released));

    (waiting, release)
}

type ClaimWork = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

/// Work to start once the pending tenant with the slug is claimed, by slug.
static AFTER_CLAIM: Mutex<std::collections::BTreeMap<String, ClaimWork>> =
    Mutex::new(std::collections::BTreeMap::new());

/// Starts `work` the next time the pending tenant with the slug is claimed, then gives it 300
/// milliseconds before the claim goes on, as a busy server might. `work` runs centrally, in the
/// context this is called from but outside any transaction the claim is in, on a connection of its
/// own. Its result comes back on the receiver.
pub fn after_claiming<F>(slug: &str, work: F) -> tokio::sync::oneshot::Receiver<laravel::Result<()>>
where
    F: std::future::Future<Output = laravel::Result<()>> + Send + 'static,
{
    let (done, result) = tokio::sync::oneshot::channel();
    let context = laravel::context::Context::current().expect("a context");
    let work: ClaimWork = Box::pin(context.scope(async move {
        let _ = done.send(tenancy::central(work).await);
    }));
    AFTER_CLAIM
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(slug.to_owned(), work);

    result
}

type ListingWork = std::pin::Pin<Box<dyn std::future::Future<Output = laravel::Result<()>> + Send>>;

/// Work to run once the pending tenant with the slug is listed, by slug.
static AFTER_LISTING: Mutex<std::collections::BTreeMap<String, ListingWork>> =
    Mutex::new(std::collections::BTreeMap::new());

/// Runs `work` the next time the pending tenant with the slug is listed as pending, right after
/// the list is read and before anything claims it, where the list is read.
pub fn after_listing<F>(slug: &str, work: F)
where
    F: std::future::Future<Output = laravel::Result<()>> + Send + 'static,
{
    AFTER_LISTING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(slug.to_owned(), Box::pin(work));
}

/// Where the tenant named `remote` keeps its database: another directory, or the test server.
pub fn remote_server() -> String {
    static DIRECTORY: std::sync::OnceLock<String> = std::sync::OnceLock::new();

    std::env::var("TENANCY_TEST_SERVER").unwrap_or_else(|_| {
        let directory = DIRECTORY.get_or_init(|| {
            let directory = tempfile::tempdir().expect("a temporary directory").keep();

            directory.display().to_string()
        });

        format!("sqlite://{directory}/server.sqlite?mode=rwc")
    })
}

impl Tenantable for Tenant {
    /// A tenant with a `database` keeps its data there, and one without is named after its key.
    fn database() -> Database<Self> {
        Database::column(Tenant::database)
    }

    /// The tenant named `remote` has a database server of its own.
    fn database_server(&self) -> Option<String> {
        (self.slug == "remote").then(remote_server)
    }

    /// The tenant named `acme` also answers at `acme.test`.
    async fn find_by_domain(domain: &str) -> laravel::Result<Option<Self>> {
        let tenant = match domain.strip_suffix(".test") {
            Some(slug) => {
                Tenant::query()
                    .filter(Tenant::slug.eq(slug))
                    .first()
                    .await?
            }
            None => None,
        };
        // A test can hold a lookup here, after the tenant is read and before it's used.
        let gate = LOOKUP_GATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((reached, release)) = gate {
            let _ = reached.send(());
            let _ = release.await;
        }

        Ok(tenant)
    }
}

impl MaintenanceMode for Tenant {
    fn is_down_for_maintenance(&self) -> bool {
        self.name == "Down" || self.name.starts_with("Down until ")
    }

    /// A tenant named `Down until 2030-01-01T00:00:00Z` is expected back then.
    fn maintenance_ends_at(&self) -> Option<Timestamp> {
        self.name.strip_prefix("Down until ")?.parse().ok()
    }

    async fn put_down_for_maintenance(&mut self) -> laravel::Result<()> {
        update!(self { name: "Down" }).await
    }

    // With a query, as an application may write it: the value it's called on is left as it was.
    async fn bring_up_from_maintenance(&mut self) -> laravel::Result<()> {
        Tenant::query()
            .filter(Tenant::id.eq(self.id))
            .update()
            .name("Up")
            .await
            .map(drop)
    }
}

impl HasPending for Tenant {
    fn is_pending(&self) -> bool {
        self.name == "Pending"
    }

    async fn claim_pending(&mut self) -> laravel::Result<bool> {
        // As a busy server would, let another sign-up run between reading the tenant and
        // claiming it, so the tests can show the claim settles who gets it.
        tokio::task::yield_now().await;
        let claimed = Tenant::query()
            .filter(Tenant::id.eq(self.id))
            .filter(Tenant::name.eq("Pending"))
            .update()
            .name("Claimed")
            .await?;
        self.name = "Claimed".to_owned();
        // A test can run work of its own here, after the claim and before it can commit.
        let after = AFTER_CLAIM
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.slug);
        if let Some(work) = after {
            tokio::spawn(work);
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }

        Ok(claimed == 1)
    }

    async fn only_pending() -> laravel::Result<Vec<Self>> {
        let pending = Tenant::query()
            .filter(Tenant::name.eq("Pending"))
            .use_write_connection()
            .get()
            .await?;
        // A test can change a listed tenant here, after it's read and before it's claimed.
        for tenant in &pending {
            let after = AFTER_LISTING
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&tenant.slug);
            if let Some(work) = after {
                work.await?;
            }
        }

        Ok(pending)
    }

    async fn create_pending() -> laravel::Result<Self> {
        static PENDING: AtomicU32 = AtomicU32::new(0);
        let slug = format!("pending-{}", PENDING.fetch_add(1, Ordering::Relaxed));

        create!(Tenant {
            slug: slug,
            name: "Pending"
        })
        .await
    }
}

#[model]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A project, searched with Laravel's default `database` search engine.
#[model(table = "projects", searchable)]
pub struct SearchedProject {
    pub id: i64,
    #[search]
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl laravel::search::Searchable for SearchedProject {}

/// A tenant's user. Each tenant has users of its own.
#[model]
#[derive(Authenticatable)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// The user `1`, as an API key would name them. The application gives them no session guard, so
/// Laravel can't sign them out.
#[derive(Clone)]
pub struct KeyUser;

impl Authenticatable for KeyUser {
    type Id = i64;

    fn auth_id(&self) -> i64 {
        1
    }

    fn auth_password(&self) -> Option<&PasswordHash> {
        None
    }

    fn remember_token(&self) -> Option<&str> {
        None
    }
}

/// Authenticates every request as [`KeyUser`]. A test that uses it registers it.
pub struct ByKey;

impl laravel::auth::RequestGuard for ByKey {
    type User = KeyUser;

    async fn user(&self, _: &mut Request) -> laravel::Result<Option<KeyUser>> {
        Ok(Some(KeyUser))
    }
}

/// A user kept in the central database: not a tenant's, so it can't be impersonated at one.
#[model(connection = "central", table = "users")]
#[derive(Authenticatable)]
pub struct CentralUser {
    pub id: i64,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
}

/// A customer's account, kept in the central database and copied into each tenant it's attached
/// to.
#[model(connection = "central")]
pub struct Account {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub plan: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Synced for Account {
    type TenantModel = Member;

    fn columns() -> Columns<Self, Member> {
        Columns::linked_by(Member::account_id)
            .column(Account::name, Member::name)
            .column(Account::email, Member::email)
    }
}

/// A tenant's copy of an account, with a role of the tenant's own.
#[model(hooks)]
pub struct Member {
    pub id: i64,
    pub account_id: i64,
    pub name: String,
    pub email: String,
    pub role: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Hooks for Member {
    async fn creating(_: &mut Draft<Self>) -> laravel::Result<()> {
        tenancy::sync::creating::<Account>()
    }

    async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
        tenancy::sync::updating::<Account>(changes)
    }

    async fn deleting(&self) -> laravel::Result<()> {
        tenancy::sync::deleting::<Account>()
    }
}

/// The names of the projects in the database the caller's queries go to.
pub async fn names() -> laravel::Result<Vec<String>> {
    Ok(Project::query()
        .get()
        .await?
        .into_iter()
        .map(|project| project.name)
        .collect())
}

/// The tenant the caller runs as, and the connection its queries go to.
///
/// Each pool a tenant opens has a name of its own, `tenant_<key>#<n>`. The number is left off, so
/// tests can say which tenant's connection it is.
pub fn here() -> (Option<String>, String) {
    let connection = laravel::db::manager().default_connection_name();
    let connection = match connection.split_once('#') {
        Some((tenant, _)) => tenant.to_owned(),
        None => connection,
    };

    (tenancy::key(), connection)
}

/// The name of the connection the tenant `slug` has open now.
///
/// # Panics
///
/// Panics when the tenant has no connection open.
pub fn connection(slug: &str) -> String {
    let prefix = format!("tenant_{slug}#");
    laravel::db::manager()
        .connection_names()
        .into_iter()
        .find(|name| name.starts_with(&prefix))
        .unwrap_or_else(|| panic!("`{slug}` has no connection open"))
}

/// A global middleware the application put ahead of every other, so it runs around the middleware
/// that identifies the tenant. Before and after the rest of the request, it's central.
#[middleware]
pub async fn outermost(request: Request, next: Next) -> Response {
    let audited = request.header("x-audit").is_some();
    let response = next.run(request).await;
    if !audited {
        return response;
    }

    let (key, connection) = here();
    let projects = names().await.unwrap_or_default().join(",");

    response.with_header(
        "x-outermost",
        format!("key={key:?} connection={connection} projects=[{projects}]"),
    )
}

/// A global middleware that works after the rest of the request has returned, as an audit log
/// would. The application appends it, so it runs inside the request's tenant.
#[middleware]
pub async fn audit(request: Request, next: Next) -> Response {
    let audited = request.header("x-audit").is_some();
    let response = next.run(request).await;
    if !audited {
        return response;
    }

    let (key, connection) = here();
    let projects = names().await.unwrap_or_default().join(",");
    // Work for the central application, done after a tenant's request.
    let _ = tenancy::central(async { RecordTenant.dispatch().await.map(drop) }).await;

    response.with_header(
        "x-audit",
        format!("key={key:?} connection={connection} projects=[{projects}]"),
    )
}

/// An application with a central database of its own.
///
/// The database is a SQLite file in a new directory, with each tenant's file beside it. With
/// `TENANCY_TEST_SERVER` set to a PostgreSQL or MySQL server's URL, such as
/// `postgres://user:password@127.0.0.1:5433`, it's the database `tenancy_central_<run>_<test>` on
/// that server instead. The package names and cleans up the tenants' databases itself.
pub fn create() -> Application {
    configure_with([])
}

/// As [`create`], with some environment variables set.
pub fn configure_with<const N: usize>(envs: [(&'static str, &'static str); N]) -> Application {
    create_from(configure().with_envs(envs))
}

/// As [`create`], from an application the test has configured further.
pub fn create_from(builder: ApplicationBuilder) -> Application {
    static TESTS: AtomicU32 = AtomicU32::new(0);

    let Ok(server) = std::env::var("TENANCY_TEST_SERVER") else {
        let directory = tempfile::tempdir().expect("a temporary directory").keep();
        let url = format!("sqlite://{}/central.sqlite?mode=rwc", directory.display());

        return builder.with_env("DATABASE_URL", url).create();
    };
    sweep::central_databases(&server, "tenancy_central");
    let name = format!(
        "tenancy_central_{}_{}",
        std::process::id(),
        TESTS.fetch_add(1, Ordering::Relaxed)
    );

    // `TENANCY_TEST_ISOLATION=schema` runs the tests with a schema for each tenant.
    let isolation =
        std::env::var("TENANCY_TEST_ISOLATION").unwrap_or_else(|_| "database".to_owned());

    builder
        .with_env("TENANCY_ISOLATION", isolation)
        .with_env(
            "DATABASE_URL",
            format!("{}/{name}", server.trim_end_matches('/')),
        )
        .create()
}

/// As [`create`], with the central connection at `url`, for tests that open one database twice.
pub fn create_from_url(url: String) -> Application {
    configure().with_env("DATABASE_URL", url).create()
}

/// As [`create_from_url`], with writes going to `write`.
pub fn create_from_urls(url: String, write: String) -> Application {
    configure()
        .with_env("DATABASE_URL", url)
        .with_env("DB_WRITE_URL", write)
        .create()
}

/// As [`create`], on a server, with Laravel's `refresh_database`.
pub fn configure_refreshed() -> Application {
    create_refreshed_from(configure())
}

/// As [`configure_refreshed`], from an application the test has configured further.
pub fn create_refreshed_from(builder: ApplicationBuilder) -> Application {
    static TESTS: AtomicU32 = AtomicU32::new(0);

    let server = std::env::var("TENANCY_TEST_SERVER").expect("a test server");
    sweep::central_databases(&server, "tenancy_central");
    let name = format!(
        "tenancy_central_{}_r{}",
        std::process::id(),
        TESTS.fetch_add(1, Ordering::Relaxed)
    );
    let isolation =
        std::env::var("TENANCY_TEST_ISOLATION").unwrap_or_else(|_| "database".to_owned());

    builder
        .with_env("TENANCY_ISOLATION", isolation)
        .with_env(
            "DATABASE_URL",
            format!("{}/{name}", server.trim_end_matches('/')),
        )
        .refresh_database()
        .create()
}

pub fn configure() -> ApplicationBuilder {
    configure_providing(provider())
}

/// The package's provider as the test application registers it.
pub fn provider() -> TenancyServiceProvider<Tenant> {
    bare_provider()
        .sync::<Account>()
        .tenant_command::<projects_report>()
        .tenant_command::<projects_tally>()
        .settings()
        .closing_tenants(Tenant::closes_at)
}

/// Prints the tenant it runs as and its projects, for `tenants:run`. Exits with `3` for the tenant
/// `--fail-for` names.
#[laravel::console::command("projects:report")]
pub async fn projects_report(
    #[arg(long, value_name = "KEY")] fail_for: Option<String>,
    #[arg(long)] add: Option<String>,
    console: &mut laravel::console::Console,
) -> laravel::Result<u8> {
    if let Some(name) = add {
        create!(Project { name: name }).await?;
    }
    let (key, _) = here();
    console.line(format!("report {key:?} [{}]", names().await?.join(",")));

    Ok(if key.is_some() && key == fail_for {
        3
    } else {
        0
    })
}

/// Prints the tenant it runs as. Only one of it runs at a time.
#[laravel::console::command("projects:tally", isolated)]
pub async fn projects_tally(console: &mut laravel::console::Console) -> laravel::Result<()> {
    let (key, _) = here();
    console.line(format!("tally {key:?}"));

    Ok(())
}

/// A command that runs until it's stopped, which `tenants:run` can't run for each tenant.
#[laravel::console::command("projects:watch", long_running)]
pub async fn projects_watch() -> laravel::Result<()> {
    Ok(())
}

/// The test tenant migrations, for a test that adds to them.
pub fn test_tenant_migrations() -> laravel::db::Migrations {
    tenant_migrations()
}

/// The package's provider with the test tenant migrations, and nothing synced.
pub fn bare_provider() -> TenancyServiceProvider<Tenant> {
    TenancyServiceProvider::<Tenant>::new()
        .maintenance_mode()
        .pending_tenants()
        .migrations(tenant_migrations())
}

/// The package's provider with the test tenant migrations, synced accounts, settings and closing
/// tenants, and no pending tenants, which provisioning can't be turned on with. Add `.provision_with::<..>()`.
pub fn provisioning_provider() -> TenancyServiceProvider<Tenant> {
    TenancyServiceProvider::<Tenant>::new()
        .maintenance_mode()
        .migrations(tenant_migrations())
        .sync::<Account>()
        .settings()
        .closing_tenants(Tenant::closes_at)
}

/// As [`configure`], with the package's provider set up another way.
pub fn configure_providing<T: Tenantable>(
    provider: TenancyServiceProvider<T>,
) -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "central"),
            ("QUEUE_CONNECTION", "sync"),
            ("CACHE_STORE", "memory"),
        ])
        .with_migrations(central_migrations())
        .with_routing(|routing, _| {
            routing
                .web(routes)
                .api(|route: &mut Router| {
                    route.get("/whoami", whoami);
                    route.get(
                        "/validate/{password}",
                        async |Params(password): Params<String>,
                               auth: Auth<User>|
                               -> laravel::Result<String> {
                            let password = laravel::hash::Password::from(password);
                            let user = auth.validate("sam@example.com", &password).await?;
                            Ok(user.map_or_else(|| "guest".to_owned(), |user| user.name))
                        },
                    );
                    route
                        .get("/signed", signed_by_header)
                        .middleware(laravel::http::middleware::ValidateSignature);
                    route
                        .get("/anywhere/signed", signed_anywhere_by_header)
                        .middleware(laravel::http::middleware::ValidateSignature);
                    route
                        .prefix("/{tenant}")
                        .middleware(IdentifyTenantByPath)
                        .group(|route| {
                            route
                                .get("/signed", signed_api_by_path)
                                .middleware(laravel::http::middleware::ValidateSignature);
                        });
                })
                // In neither group, as a package's routes or a metrics endpoint might be.
                .routes(|route: &mut Router| {
                    route
                        .get("/ungrouped/signed", signed_anywhere_ungrouped)
                        .middleware(laravel::http::middleware::ValidateSignature);
                    route.get("/ungrouped", async || -> laravel::Result<String> {
                        let (key, connection) = here();
                        let projects = names().await?.join(",");

                        Ok(format!(
                            "key={key:?} connection={connection} projects=[{projects}]"
                        ))
                    });
                })
                .channels(|channel| {
                    channel.private("{tenant}.orders", |_: TenantChannel<Tenant>| async { true });
                    // A mistake in the application's channels: there's no `{tenant}` to check.
                    channel.private("orders", |_: TenantChannel<Tenant>| async { true });
                });
        })
        .with_seeders(|seeders, _| {
            seeders.discover(env!("CARGO_CRATE_NAME"));
        })
        .with_auth(|auth, _| {
            auth.session::<model::Users<User>>();
        })
        .with_middleware(|middleware, _| {
            middleware.append(audit);
            middleware.prepend(outermost);
        })
        .with_providers(move |providers| {
            providers.add(provider);
        })
}

async fn logout_for_test(auth: Auth<User>, session: Session) -> laravel::Result<String> {
    if session.get::<String>("secret").is_some() {
        auth.logout().await?;
    } else {
        auth.logout_current_device().await?;
    }
    tenancy::http::reset_session()?;
    session.flash("status", "gone");
    Ok("done".into())
}

async fn flashed(session: Session) -> String {
    session.get::<String>("status").unwrap_or_default()
}

pub async fn signed_on_host() -> String {
    tenancy::key().unwrap_or_default()
}

fn routes(route: &mut Router) {
    route.get("/handoff/start", async |session: Session| {
        tenancy::handoff::begin(&session, "test").await
    });
    route.get(
        "/handoff/return/{reference}",
        async |Params(reference): Params<String>, session: Session| -> laravel::Result<String> {
            Ok(
                tenancy::handoff::take::<String>(&session, &reference, "test")
                    .await?
                    .unwrap_or_default(),
            )
        },
    );
    route.domain("{shop}.example.com").group(|route| {
        route
            .get("/worker-link", signed_on_host)
            .middleware(laravel::http::middleware::ValidateSignature);
    });
    route.get("/logout-test", logout_for_test);
    route.get("/flashed", flashed);
    route.get("/whoami", whoami);
    // A route for central and tenants alike, behind a signature.
    route
        .get("/anywhere/signed", signed_anywhere)
        .middleware(laravel::http::middleware::ValidateSignature);
    // A route with a `{tenant}` parameter that doesn't identify the tenant by it.
    route
        .get("/lookalike/{tenant}/signed", signed_anywhere_lookalike)
        .middleware(laravel::http::middleware::ValidateSignature);
    // A route whose own parameter would take a signed URL's tenant into its path.
    route
        .get("/claims/{_tenant}/signed", signed_claiming)
        .middleware(laravel::http::middleware::ValidateSignature);
    route.get("/tenancy/assets/{*path}", tenancy::storage::asset);
    route.middleware(RequireTenant).group(|route| {
        route.get("/projects", projects);
        route.get("/projects.json", async || {
            JsonStream::try_new(Project::query().cursor())
        });
        route.get("/projects.txt", async || {
            // The closure runs after the handler has returned, and only then builds its query.
            Streamed::channel(async |sender| {
                for project in Project::query().get().await? {
                    sender.send(format!("{}\n", project.name)).await?;
                }
                sender
                    .send(format!("as {}", tenancy::key().unwrap_or_default()))
                    .await?;

                Ok(())
            })
        });
        // A body that builds its query when it's read, after every middleware has returned.
        route.get("/lazy.txt", async || {
            Streamed::new(laravel::stream::once(Box::pin(async {
                let projects = names().await.unwrap_or_default().join(",");
                let (key, connection) = here();

                format!("key={key:?} connection={connection} projects=[{projects}]")
            })))
        });
        route
            .get("/throttled", async || "Counted")
            .middleware(tenancy::http::Throttle::per_minute(2));
        route
            .get("/throttled-together", async || "Counted")
            .middleware(laravel::http::middleware::Throttle::per_minute(2));
        route.get("/settings", async |tenant: Current<Tenant>| {
            tenant.name.clone()
        });
        route.get("/remember", async |session: Session| {
            session.put("secret", tenancy::key().unwrap_or_default());

            "Remembered"
        });
        route.get("/recall", async |session: Session| {
            session.get::<String>("secret").unwrap_or_default()
        });
        route.get(
            "/login",
            async |auth: Auth<User>| -> laravel::Result<String> {
                let user = User::query().first_or_fail().await?;
                auth.login(&user).await?;

                Ok(user.email)
            },
        );
        route.get(
            "/login/{id}",
            async |Params(id): Params<i64>, auth: Auth<User>| -> laravel::Result<String> {
                let user = User::find_or_fail(id).await?;
                auth.login(&user).await?;

                Ok(user.email)
            },
        );
        // Laravel's throttled login, as a login page uses it: three attempts a minute for each
        // email and client.
        route.get(
            "/login/attempt/{email}/{password}",
            async |Params((email, password)): Params<(String, String)>,
                   auth: Auth<User>|
                   -> laravel::Result<String> {
                let password = laravel::hash::Password::from(password);
                let user = auth
                    .attempt(&email, &password)
                    .throttle(laravel::rate_limit::Limit::per_minute(3))
                    .await?;

                Ok(user.name)
            },
        );
        // Laravel's password resets, as an application's pages use them, with the token handed
        // back in the response instead of emailed.
        route.get(
            "/password/forgot/{email}",
            async |Params(email): Params<String>,
                   passwords: Passwords<User>|
                   -> laravel::Result<String> {
                let sent = Arc::new(Mutex::new(String::new()));
                let slot = Arc::clone(&sent);
                passwords
                    .send_reset_link_with(&email, async move |_, token| {
                        *slot.lock().unwrap_or_else(PoisonError::into_inner) = token;
                        Ok(())
                    })
                    .await?;

                Ok(sent.lock().unwrap_or_else(PoisonError::into_inner).clone())
            },
        );
        route.get(
            "/password/valid/{email}/{token}",
            async |Params((email, token)): Params<(String, String)>,
                   passwords: Passwords<User>|
                   -> laravel::Result<String> {
                Ok(passwords
                    .validate(&email, &token)
                    .await?
                    .map_or_else(|| "invalid".to_owned(), |user| user.name))
            },
        );
        route.get(
            "/password/reset/{email}/{token}",
            async |Params((email, token)): Params<(String, String)>,
                   passwords: Passwords<User>|
                   -> laravel::Result<String> {
                let password = laravel::hash::Password::from("a new secret");

                Ok(passwords.reset(&email, &token, &password).await?.name)
            },
        );
        route.get("/me", async |auth: Auth<User>| -> laravel::Result<String> {
            Ok(auth
                .user()
                .await?
                .map_or_else(|| "guest".to_owned(), |user| user.email))
        });
        route.get(
            "/impersonate/{token}",
            async |Params(token): Params<String>, auth: Auth<User>| -> laravel::Result<String> {
                let impersonation = tenancy::impersonation::redeem(&token).await?;
                let user = User::find_or_fail(impersonation.user_id::<i64>()?).await?;
                auth.login(&user).await?;
                let by = impersonation.impersonator_id::<i64>()?;

                Ok(format!("{} by {by:?}", impersonation.redirect_url()))
            },
        );
        route.get(
            "/custom-visit/{token}",
            async |Params(token): Params<String>, auth: Auth<User>, session: Session| {
                tenancy::impersonation::redeem(&token)
                    .await?
                    .fresh_session()
                    .complete(auth, session, |user| user.name != "Archived")
                    .await
            },
        );
        route.get(
            "/finish-visit",
            async |auth: Auth<User>, session: Session| -> laravel::Result<String> {
                Ok(format!(
                    "{:?}",
                    tenancy::impersonation::finish::<i64, _>(&session, &auth).await?
                ))
            },
        );
        // Ends the visit from work for another tenant than the request's.
        route.get(
            "/finish-visit/{slug}",
            async |Params(slug): Params<String>, auth: Auth<User>, session: Session| {
                let other = Tenant::query()
                    .filter(Tenant::slug.eq(&slug))
                    .first_or_fail()
                    .await?;
                other
                    .run(async {
                        tenancy::impersonation::finish::<i64, _>(&session, &auth)
                            .await
                            .map(|ended| format!("{ended:?}"))
                    })
                    .await
            },
        );
        // Finds the visit, and fails to sign its user out.
        route
            .get(
                "/finish-visit-by-key",
                async |auth: Auth<KeyUser>, session: Session| -> laravel::Result<String> {
                    Ok(format!(
                        "{:?}",
                        tenancy::impersonation::finish::<i64, _>(&session, &auth).await?
                    ))
                },
            )
            .middleware(laravel::auth::Authenticate::via::<ByKey>());
        route.get("/sign-in/{token}", tenancy::impersonation::sign_in::<User>);
        route.get(
            "/impersonator",
            async |session: Session, auth: Auth<User>| -> laravel::Result<String> {
                let impersonator =
                    tenancy::impersonation::impersonator::<i64, _>(&session, &auth).await?;

                Ok(format!("{impersonator:?}"))
            },
        );
        route.get("/visits", async || -> laravel::Result<String> {
            Ok(laravel::cache::increment_or_add("visits", 1, 1.hours())
                .await?
                .to_string())
        });
        route
            .get("/signed/{project}", signed_project)
            .middleware(laravel::http::middleware::ValidateSignature);
        // Signs a link during a request to the tenant's own domain.
        route.get("/sign/{project}", sign_project);
        route.post("/finish", async || -> laravel::Result<&'static str> {
            // Once the request is done, records which tenant the callback ran as, in whichever
            // database it reaches.
            laravel::context::on_finish(async || {
                let name = tenancy::key().unwrap_or_else(|| "central".to_owned());
                create!(Project {
                    name: format!("finished as {name}")
                })
                .await?;

                Ok(())
            });

            Ok("Finishing")
        });
        route.post("/record", async || -> laravel::Result<&'static str> {
            RecordTenant.dispatch().await?;

            Ok("Queued")
        });
    });
    route
        .prefix("/{tenant}")
        .middleware(IdentifyTenantByPath)
        .group(|route| {
            route.get("/dashboard", async || tenancy::key().unwrap_or_default());
            route
                .get("/signed", signed_by_path)
                .middleware(laravel::http::middleware::ValidateSignature);
            route
                .get("/signed/recall", signed_recall_by_path)
                .middleware(laravel::http::middleware::ValidateSignature);
            route.get("/assets/{*path}", tenancy::storage::asset);
        });
    route
        .prefix("/scoped/{tenant}")
        .middleware((IdentifyTenantByPath, ScopeSessions))
        .group(|route| {
            route.get("/logout-test", logout_for_test);
            route.get("/flashed", flashed);
            route.get("/remember", async |session: Session| {
                session.put("secret", tenancy::key().unwrap_or_default());

                "Remembered"
            });
            route.get("/recall", async |session: Session| {
                session.get::<String>("secret").unwrap_or_default()
            });
        });
    route.get("/central/settings", async |tenant: Current<Tenant>| {
        tenant.name.clone()
    });
    route.middleware(RequireCentral).group(|route| {
        route.get("/pricing", async || "Pricing");
        route.get(
            "/central/links/{slug}",
            async |Params(slug): Params<String>| -> laravel::Result<String> {
                Tenant::query()
                    .filter(Tenant::slug.eq(&slug))
                    .first_or_fail()
                    .await?
                    .public_url("/whoami")
                    .await
            },
        );
        route.get(
            "/central/finish-visit",
            async |auth: Auth<User>, session: Session| -> laravel::Result<String> {
                Ok(format!(
                    "{:?}",
                    tenancy::impersonation::finish::<i64, _>(&session, &auth).await?
                ))
            },
        );
        // A central route whose parameter happens to be called `{tenant}`.
        route.get("/central/tenants/{tenant}", async |session: Session| {
            session.get::<String>("secret").unwrap_or_default()
        });
        route.get("/central/remember", async |session: Session| {
            session.put("secret", "central");

            "Remembered"
        });
        route.get("/central/projects", async || -> laravel::Result<String> {
            Ok(names().await?.join(","))
        });
        route.post("/central/finish", async || {
            laravel::context::on_finish(async || {
                create!(Project {
                    name: "finished centrally"
                })
                .await?;

                Ok(())
            });

            "Finishing"
        });
        // Signs a tenant up from a central request: its database is made and migrated, and its
        // first project written, all inside the request, as an application's sign-up page does.
        route.post(
            "/central/sign-up/{slug}",
            async |Params(slug): Params<String>| -> laravel::Result<&'static str> {
                let tenant = tenant(&slug).await?;
                tenant
                    .run(async { create!(Project { name: "signed up" }).await })
                    .await?;

                Ok("Signed up")
            },
        );
        route.get("/central/recall", async |session: Session| {
            session.get::<String>("secret").unwrap_or_default()
        });
    });
}

/// A tenant's route behind a signature.
pub async fn signed_project(Params(project): Params<String>) -> String {
    format!("{project} for {:?}", tenancy::key())
}

/// A link to [`signed_project`], signed for the tenant the request is to.
pub async fn sign_project(Params(project): Params<String>) -> laravel::Result<String> {
    tenancy::url::signed_route(signed_project, [("project", project)])
}

/// How many times [`signed_loose`] was entered.
pub static SIGNED_LOOSE: AtomicU32 = AtomicU32::new(0);

/// A catch-all route in neither group that doesn't identify a tenant, for a test to add.
pub async fn signed_loose() -> &'static str {
    SIGNED_LOOSE.fetch_add(1, Ordering::SeqCst);
    "loose"
}

/// A path-identified tenant route behind a signature, that reads the session's secret.
pub async fn signed_recall_by_path(session: Session) -> String {
    format!(
        "{} for {:?}",
        session.get::<String>("secret").unwrap_or_default(),
        tenancy::key()
    )
}

/// A path-identified `api` route behind a signature.
pub async fn signed_api_by_path() -> String {
    format!("for {:?}", tenancy::key())
}

/// A path-identified tenant route behind a signature.
pub async fn signed_by_path() -> String {
    format!("for {:?}", tenancy::key())
}

/// How many times [`signed_anywhere`] was entered, counted before anything that could fail, so a
/// handler that runs at all is seen even when it can reach no database.
pub static SIGNED_ENTERED: AtomicU32 = AtomicU32::new(0);
/// How many times [`signed_anywhere`] found a tenant's or central's secret.
pub static SIGNED_READS: AtomicU32 = AtomicU32::new(0);

/// A route behind a signature that runs as whichever tenant it's asked of, or centrally, and
/// lists the projects it finds there. Only `a_tenants_signed_link_never_runs_centrally` requests
/// it and the other counted routes, so their counts are its own.
pub async fn signed_anywhere() -> laravel::Result<String> {
    SIGNED_ENTERED.fetch_add(1, Ordering::SeqCst);
    let data = names().await?;
    if data.iter().any(|name| name.ends_with(" secret")) {
        SIGNED_READS.fetch_add(1, Ordering::SeqCst);
        create!(Project { name: "handler" }).await?;
        laravel::context::on_finish(async || {
            create!(Project { name: "finished" }).await?;
            Ok(())
        });
        RecordTenant.dispatch().await?;
    }
    Ok(format!("for {:?}: {}", tenancy::key(), data.join(",")))
}

/// [`signed_anywhere`], on a route in neither group.
pub async fn signed_anywhere_ungrouped() -> laravel::Result<String> {
    signed_anywhere().await
}

/// [`signed_anywhere`], on a `web` route with a `{tenant}` parameter and no
/// `IdentifyTenantByPath`.
pub async fn signed_anywhere_lookalike() -> laravel::Result<String> {
    signed_anywhere().await
}

/// [`signed_anywhere`], on an `api` route whose tenant a header names.
pub async fn signed_anywhere_by_header() -> laravel::Result<String> {
    signed_anywhere().await
}

/// A route whose own `{_tenant}` parameter would take a signed URL's tenant into its path.
pub async fn signed_claiming() -> String {
    format!("for {:?}", tenancy::key())
}

/// An `api` route behind a signature, whose tenant a header names.
pub async fn signed_by_header() -> laravel::Result<String> {
    Ok(format!(
        "for {:?}: {}",
        tenancy::key(),
        names().await?.join(",")
    ))
}

async fn whoami() -> laravel::Result<String> {
    Ok(Tenant::current()
        .await?
        .map_or_else(|| "central".to_owned(), |tenant| tenant.name))
}

async fn projects() -> laravel::Result<String> {
    let projects = Project::query().get().await?;

    Ok(projects
        .into_iter()
        .map(|project| project.name)
        .collect::<Vec<_>>()
        .join(","))
}

/// Records which tenant it ran as, by creating a project named after it.
#[derive(Queueable)]
pub struct RecordTenant;

#[job]
impl RecordTenant {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let name = tenancy::key().unwrap_or_else(|| "central".to_owned());
        create!(Project {
            name: format!("ran as {name}")
        })
        .await?;

        Ok(())
    }
}

/// Registers a finish callback that records which tenant it ran as.
#[derive(Queueable)]
pub struct FinishLater;

#[job]
impl FinishLater {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        laravel::context::on_finish(async || {
            let name = tenancy::key().unwrap_or_else(|| "central".to_owned());
            create!(Project {
                name: format!("job finished as {name}")
            })
            .await?;

            Ok(())
        });

        Ok(())
    }
}

/// Fails, and records in its `failed` hook which tenant the hook ran as.
#[derive(Queueable)]
pub struct Explode;

#[job]
impl Explode {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        Err(laravel::abort_with(500, "boom"))
    }

    async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        tenancy::queue::as_tenant(async {
            let name = tenancy::key().unwrap_or_else(|| "central".to_owned());
            create!(Project {
                name: format!("failed as {name}")
            })
            .await?;

            Ok(())
        })
        .await
    }
}

/// A job that touches tenant data and forgets `TenantAware`.
#[derive(Queueable)]
pub struct Forgetful;

#[job]
impl Forgetful {
    async fn handle(self) -> laravel::Result<()> {
        let name = tenancy::key().unwrap_or_else(|| "central".to_owned());
        create!(Project {
            name: format!("forgetful ran as {name}")
        })
        .await?;

        Ok(())
    }
}

/// What every tenant starts with.
#[laravel::db::seeder(default)]
pub async fn database() -> laravel::Result<()> {
    create!(Project { name: "Welcome" }).await?;

    Ok(())
}

/// Creates a tenant, with its database.
pub async fn tenant(slug: &str) -> laravel::Result<Tenant> {
    let tenant = create!(Tenant {
        slug: slug,
        name: slug
    })
    .await?;
    tenant.create_database().await?;

    Ok(tenant)
}

/// A replica of the central database that has fallen behind, for SQLite runs: `builder` with the
/// central connection's reads sent to a file of its own. Call [`Replica::fall_behind`] once the
/// central tables are migrated, and the replica keeps every table and none of the rows saved
/// after it.
pub struct Replica {
    path: std::path::PathBuf,
}

impl Replica {
    /// `builder` reading from a new replica, with the replica.
    pub fn of(builder: ApplicationBuilder) -> (ApplicationBuilder, Self) {
        let directory = tempfile::tempdir().expect("a temporary directory").keep();
        let path = directory.join("replica.sqlite");
        let reads = format!("sqlite://{}?mode=rwc", path.display());
        let builder = builder.with_config(move |config, _| {
            let central = config
                .database
                .connections
                .get_mut("central")
                .expect("the central connection");
            central.read = Some(laravel::config::database::Endpoint::new(reads.clone()));
            central.sticky = false;
        });

        (builder, Self { path })
    }

    /// Copies the central database to the replica as it is now. Nothing saved after this
    /// reaches the replica.
    pub async fn fall_behind(&self) -> laravel::Result<()> {
        let path = self.path.display().to_string();
        tenancy::central(async move {
            laravel::db::manager()
                .default_connection()?
                .query(laravel::db::AssertSqlSafe(format!("VACUUM INTO '{path}'")))
                .statement()
                .await
                .map(drop)
        })
        .await
    }
}

/// Capture structured logs for the current test thread until the guard drops.
pub fn capture_logs()
-> laravel::Result<(tempfile::NamedTempFile, tracing::subscriber::DefaultGuard)> {
    // With just one subscriber, tracing can cache the interest of whichever thread reaches
    // a callsite first. Keep a second dispatch alive so a parallel test without a subscriber
    // cannot turn off a line we're capturing. Neither dispatch changes the global default.
    static SECOND: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();
    SECOND.get_or_init(|| tracing::Dispatch::new(tracing_subscriber::registry()));
    let logs = tempfile::NamedTempFile::new()?;
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(std::sync::Arc::new(logs.reopen()?))
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    Ok((logs, guard))
}

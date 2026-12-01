//! A small application that installs the package, for the tests to run against.

#![allow(dead_code)]

use std::sync::atomic::{AtomicU32, Ordering};

use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::model::{create, model};
use laravel::queue::{Queueable, job};
use laravel::routing::Router;
use laravel::time::Timestamp;
use tenancy::http::{RequireCentral, RequireTenant};
use tenancy::queue::TenantAware;
use tenancy::{TenancyServiceProvider, Tenantable};

#[model(connection = "central", route_key = "slug")]
pub struct Tenant {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Tenantable for Tenant {}

#[model]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// An application with a central database of its own, so the tenants it creates belong to this
/// test alone.
///
/// The database is a SQLite file in a new directory, with each tenant's file beside it. With
/// `TENANCY_TEST_SERVER` set to a PostgreSQL or MySQL server's URL, such as
/// `postgres://user:password@127.0.0.1:5433`, it's a new database on that server instead, named
/// `tenancy_test_<run>_<test>`, and its tenants' databases start with that name too.
pub fn create() -> Application {
    static TESTS: AtomicU32 = AtomicU32::new(0);

    let Ok(server) = std::env::var("TENANCY_TEST_SERVER") else {
        let directory = tempfile::tempdir().expect("a temporary directory").keep();
        let url = format!("sqlite://{}/central.sqlite?mode=rwc", directory.display());

        return configure().with_env("DATABASE_URL", url).create();
    };
    let name = format!(
        "tenancy_test_{}_{}",
        std::process::id(),
        TESTS.fetch_add(1, Ordering::Relaxed)
    );

    configure()
        .with_env(
            "DATABASE_URL",
            format!("{}/{name}", server.trim_end_matches('/')),
        )
        .with_env("TENANCY_DATABASE_PREFIX", format!("{name}_"))
        .create()
}

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "central"),
            ("QUEUE_CONNECTION", "sync"),
            ("CACHE_STORE", "memory"),
        ])
        .with_migrations(laravel::db::migrations!("tests/database/migrations"))
        .with_routing(|routing, _| {
            routing.web(routes);
        })
        .with_providers(|providers| {
            providers.add(
                TenancyServiceProvider::<Tenant>::new()
                    .migrations(laravel::db::migrations!("tests/database/migrations/tenant")),
            );
        })
}

fn routes(route: &mut Router) {
    route.get("/whoami", whoami);
    route.middleware(RequireTenant).group(|route| {
        route.get("/projects", projects);
        route.post("/record", async || -> laravel::Result<&'static str> {
            RecordTenant.dispatch().await?;

            Ok("Queued")
        });
    });
    route.middleware(RequireCentral).group(|route| {
        route.get("/pricing", async || "Pricing");
    });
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

//! A small application that installs the package, for the tests to run against.

#![allow(dead_code)]

use laravel::foundation::ApplicationBuilder;
use laravel::Application;
use laravel::model::{create, model};
use laravel::time::Timestamp;
use laravel::routing::Router;
use tenancy::http::{RequireCentral, RequireTenant};
use tenancy::{TenancyServiceProvider, Tenantable};

#[model(connection = "sqlite", route_key = "slug")]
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

/// An application whose central database is a file in a directory of its own, so its tenants'
/// databases, which sit beside it, belong to this test alone.
pub fn create() -> Application {
    let directory = tempfile::tempdir().expect("a temporary directory").keep();
    let url = format!("sqlite://{}/central.sqlite?mode=rwc", directory.display());

    configure().with_env("DATABASE_URL", url).create()
}

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([("DB_CONNECTION", "sqlite"), ("QUEUE_CONNECTION", "sync"), ("CACHE_STORE", "memory")])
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
    });
    route.middleware(RequireCentral).group(|route| {
        route.get("/pricing", async || "Pricing");
    });
}

async fn whoami() -> laravel::Result<String> {
    Ok(Tenant::current().await?.map_or_else(|| "central".to_owned(), |tenant| tenant.name))
}

async fn projects() -> laravel::Result<String> {
    let projects = Project::query().get().await?;

    Ok(projects.into_iter().map(|project| project.name).collect::<Vec<_>>().join(","))
}

/// Creates a tenant, with its database.
pub async fn tenant(slug: &str) -> laravel::Result<Tenant> {
    let tenant = create!(Tenant { slug: slug, name: slug }).await?;
    tenant.create_database().await?;

    Ok(tenant)
}

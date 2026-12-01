//! A small application that installs the package, for the tests to run against.

#![allow(dead_code)]

use std::sync::atomic::{AtomicU32, Ordering};

use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::http::{JsonStream, Streamed};
use laravel::model::{create, model};
use laravel::queue::{Queueable, job};
use laravel::routing::Router;
use laravel::time::Timestamp;
use laravel::time::ToSpan;
use tenancy::http::{IdentifyTenantByPath, RequireCentral, RequireTenant};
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

impl Tenantable for Tenant {
    /// The tenant named `acme` also answers at `acme.test`.
    async fn find_by_domain(domain: &str) -> laravel::Result<Option<Self>> {
        match domain.strip_suffix(".test") {
            Some(slug) => Tenant::query().filter(Tenant::slug.eq(slug)).first().await,
            None => Ok(None),
        }
    }
}

#[model]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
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
    static TESTS: AtomicU32 = AtomicU32::new(0);

    let Ok(server) = std::env::var("TENANCY_TEST_SERVER") else {
        let directory = tempfile::tempdir().expect("a temporary directory").keep();
        let url = format!("sqlite://{}/central.sqlite?mode=rwc", directory.display());

        return configure()
            .with_envs(envs)
            .with_env("DATABASE_URL", url)
            .create();
    };
    let name = format!(
        "tenancy_central_{}_{}",
        std::process::id(),
        TESTS.fetch_add(1, Ordering::Relaxed)
    );

    configure()
        .with_envs(envs)
        .with_env(
            "DATABASE_URL",
            format!("{}/{name}", server.trim_end_matches('/')),
        )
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
        route.get("/visits", async || -> laravel::Result<String> {
            Ok(laravel::cache::increment_or_add("visits", 1, 1.hours())
                .await?
                .to_string())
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

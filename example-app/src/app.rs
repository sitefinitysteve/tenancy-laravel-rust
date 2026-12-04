use laravel::cookie::EncryptCookies;
use laravel::foundation::ApplicationBuilder;
use laravel::{Application, inertia, model};
use tenancy::TenancyServiceProvider;

use crate::http::middleware::{HandleInertiaRequests, example_middleware};
use crate::models::{Tenant, User};
use crate::routes;

laravel::db::migrations!(fn migrations = "database/migrations");
laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant");

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(migrations())
        .with_schema(laravel::db::schema!("database/schema"))
        .with_providers(|providers| {
            providers.add(TenancyServiceProvider::<Tenant>::new().migrations(tenant_migrations()));
        })
        .with_auth(|auth, _| {
            auth.session::<model::Users<User>>();
        })
        .with_routing(|routing, _| {
            routing
                .web(routes::web::routes)
                .api(routes::api::routes)
                .channels(routes::channels::routes)
                .health("/up");
        })
        .with_middleware(|middleware, _| {
            // The page's script reads these two before it renders, so they're left unencrypted.
            middleware.replace(EncryptCookies::except(["appearance", "sidebar_state"]));
            middleware.web(|web| {
                web.append(inertia::middleware(HandleInertiaRequests))
                    .append(example_middleware);
            });
        })
}

pub fn create() -> Application {
    configure().create()
}

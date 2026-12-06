use laravel::cookie::EncryptCookies;
use laravel::foundation::ApplicationBuilder;
use laravel::{Application, inertia, model};
use tenancy::{TenancyConfig, TenancyServiceProvider};

use crate::http::middleware::{HandleInertiaRequests, example_middleware};
use crate::models::{Tenant, User};
use crate::routes;

laravel::db::migrations!(fn migrations = "database/migrations");
laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant");

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(migrations())
        .with_schema(laravel::db::schema!("database/schema"))
        .with_config(|config, _| {
            // A tenant's pages live at `/{tenant}/...`, beside the app's own, so no tenant may be
            // named after one of those. `www`, `admin`, `dashboard` and the like are reserved already.
            config
                .section_mut::<TenancyConfig>()
                .reserved_keys
                .extend(["login", "logout", "register", "settings", "workspaces"].map(String::from));
        })
        .with_providers(|providers| {
            providers.add(
                TenancyServiceProvider::<Tenant>::new()
                    .migrations(tenant_migrations())
                    .sync::<User>()
                    .maintenance_mode()
                    .pending_tenants()
                    .find_with(Tenant::creator),
            );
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

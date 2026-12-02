use laravel::auth::{Authenticate, RedirectIfAuthenticated};
use laravel::prelude::*;
use tenancy::http::{IdentifyTenantByPath, RequireTenant};

use crate::http::handlers::{dashboard, projects, registration, session, settings, tenant_dashboard, welcome};
use crate::http::middleware::EnsureTenantMember;

pub fn routes(route: &mut Router) {
    route.get("/", welcome::show);

    route.middleware(RedirectIfAuthenticated).group(|route| {
        route.get("/login", session::create);
        route.post("/login", session::store);
        route.get("/register", registration::create);
        route.post("/register", registration::store);
    });

    route.middleware(Authenticate).group(|route| {
        route.post("/logout", session::destroy);
        route.get("/dashboard", dashboard::show);

        route.get("/settings/profile", settings::profile::edit);
        route.patch("/settings/profile", settings::profile::update);
        route.delete("/settings/profile", settings::profile::destroy);
        route.get("/settings/security", settings::password::edit);
        route.put("/settings/password", settings::password::update);
        route.get("/settings/appearance", settings::appearance::edit);
    });

    // A tenant's pages, as in `/acme/dashboard`. The path names the tenant, and only its members
    // get in. Signing in first means a guest can't tell which tenants exist.
    route
        .prefix("/{tenant}")
        .middleware((Authenticate, IdentifyTenantByPath, EnsureTenantMember))
        .group(|route| {
            route.get("/dashboard", tenant_dashboard::show);
            route.post("/projects", projects::store);
            route.delete("/projects/{project}", projects::destroy);
        });

    // The same projects as JSON on a tenant's subdomain, as in `acme.example.com/projects`.
    route.middleware(RequireTenant).group(|route| {
        route.get("/projects", projects::index);
    });

    route.fallback(async || laravel::abort(404));
}

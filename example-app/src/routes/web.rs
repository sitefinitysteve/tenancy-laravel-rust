use laravel::auth::{Authenticate, RedirectIfAuthenticated};
use laravel::prelude::*;
use tenancy::http::{IdentifyTenantByPath, RequireTenant};

use crate::http::handlers::{
    admin, dashboard, exports, projects, registration, session, settings, tenant_dashboard, welcome, workspaces,
};
use crate::http::middleware::{EnsureAdmin, EnsureTenantMember};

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
        route.get("/workspaces/create", workspaces::create);
        route.post("/workspaces", workspaces::store);

        route.get("/settings/profile", settings::profile::edit);
        route.patch("/settings/profile", settings::profile::update);
        route.delete("/settings/profile", settings::profile::destroy);
        route.get("/settings/security", settings::password::edit);
        route.put("/settings/password", settings::password::update);
        route.get("/settings/appearance", settings::appearance::edit);
    });

    // Support staff, who belong to no tenant, sign in as a tenant's member to see what they see.
    route
        .prefix("/admin")
        .middleware((Authenticate, EnsureAdmin))
        .group(|route| {
            route.get("/tenants", admin::tenants::index);
            route.post("/impersonations", admin::impersonations::store);
        });

    // Where an admin's browser redeems an impersonation token. The path names the tenant, and the
    // token is refused anywhere but the tenant it was made for, so no sign-in or membership is needed.
    route
        .prefix("/{tenant}")
        .middleware(IdentifyTenantByPath)
        .group(|route| {
            route.get("/impersonate/{token}", admin::impersonations::show);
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
            route.post("/exports", exports::store);
            route.get("/exports/projects.csv", exports::show);
        });

    // The same projects as JSON on a tenant's subdomain, as in `acme.example.com/projects`.
    route.middleware(RequireTenant).group(|route| {
        route.get("/projects", projects::index);
    });

    route.fallback(async || laravel::abort(404));
}

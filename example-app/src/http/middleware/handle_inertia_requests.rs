use laravel::inertia::{self, Props, props};
use laravel::prelude::*;
use serde_json::json;

use crate::models::{Tenant, User};

pub struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {
    async fn share(&self, request: &Request) -> laravel::Result<Props> {
        let user: Option<User> = request.user().await?;
        // Only the user's own tenants, for the picker in the sidebar.
        let tenants = match &user {
            Some(user) => user.tenants().query().order_by(Tenant::name).get().await?,
            None => Vec::new(),
        };
        let session = request.session().ok();

        Ok(props! {
            name => laravel::config().app.name.clone(),
            auth => json!({ "user": user }),
            tenants => tenants,
            lastTenant => session.and_then(|session| session.get::<String>("tenant")),
            sidebarOpen => request.cookie("sidebar_state").is_none_or(|state| state == "true"),
            status => session.and_then(|session| session.get::<String>("status")),
        })
    }

    fn configure(&self, config: inertia::Config) -> inertia::Config {
        config.encrypt_history(true)
    }

    fn error_page(&self) -> Option<&str> {
        Some("Error")
    }
}

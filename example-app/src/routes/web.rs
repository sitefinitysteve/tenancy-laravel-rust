use laravel::prelude::*;
use tenancy::http::RequireTenant;

use crate::http::handlers::{projects, welcome};

pub fn routes(route: &mut Router) {
    route.get("/", welcome::show);

    route.middleware(RequireTenant).group(|route| {
        route.get("/projects", projects::index);
    });

    route.fallback(async || laravel::abort(404));
}

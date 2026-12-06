use laravel::inertia::{self, Page, props};
use serde_json::json;
use tenancy::prelude::*;

use crate::models::{Member, Tenant};

/// Every tenant and its team, for support staff. Each team is read from its tenant's database.
pub async fn index() -> laravel::Result<Page> {
    // Not `tenants`: that shared prop is the signed-in user's own tenants, which the picker reads.
    let mut directory = Vec::new();
    for tenant in Tenant::query().order_by(Tenant::name).get().await? {
        let members = tenant
            .run(async { Member::query().order_by(Member::name).get().await })
            .await?;
        directory.push(json!({ "tenant": tenant, "members": members }));
    }

    Ok(inertia::render("admin/tenants", props! { directory => directory }))
}

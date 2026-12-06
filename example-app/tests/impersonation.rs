mod common;

use app::models::{Tenant, User};
use common::world;
use tenancy::testing::prelude::*;

/// Asks for a token to sign in as `user` at `tenant`, and returns the URL the admin is sent to.
async fn impersonate(app: &Application, admin: &User, tenant: &Tenant, user: &User) -> String {
    let response = app
        .post("/admin/impersonations")
        .acting_as(admin)
        .form([("tenant_id", tenant.id.to_string()), ("user_id", user.id.to_string())])
        .await;
    response.assert_redirect_contains(&format!("/{}/impersonate/", tenant.slug));

    response.header("location").expect("a redirect").to_owned()
}

#[laravel::test]
async fn an_admin_signs_in_as_a_tenants_member(app: Application) -> laravel::Result<()> {
    let world = world().await?;
    let admin = User::factory().admin().create().await?;

    let link = impersonate(&app, &admin, &world.acme, &world.user).await;

    app.get(&link)
        .await
        .assert_redirect_to("/acme/dashboard")
        .assert_authenticated_as(&world.user);

    Ok(())
}

#[laravel::test]
async fn a_token_works_once_and_only_at_the_tenant_it_was_made_for(app: Application) -> laravel::Result<()> {
    let world = world().await?;
    let admin = User::factory().admin().create().await?;

    // Made for Acme, tried at Globex, where the same user is a member too. Trying it there uses
    // it up, so it can't be taken back to Acme either.
    let link = impersonate(&app, &admin, &world.acme, &world.user).await;
    let elsewhere = link.replacen("/acme/", "/globex/", 1);
    app.get(&elsewhere).await.assert_forbidden().assert_guest();
    app.get(&link).await.assert_forbidden().assert_guest();

    let link = impersonate(&app, &admin, &world.acme, &world.user).await;
    app.get(&link).await.assert_redirect_to("/acme/dashboard");
    app.get(&link).await.assert_forbidden().assert_guest();

    Ok(())
}

#[laravel::test]
async fn only_admins_sign_in_as_others_and_only_as_a_tenants_own_members(app: Application) -> laravel::Result<()> {
    let world = world().await?;
    let admin = User::factory().admin().create().await?;

    app.get("/admin/tenants")
        .acting_as(&world.user)
        .await
        .assert_forbidden();
    app.post("/admin/impersonations")
        .acting_as(&world.user)
        .form([
            ("tenant_id", world.acme.id.to_string()),
            ("user_id", world.peter.id.to_string()),
        ])
        .await
        .assert_forbidden();

    // Peter isn't one of Acme's, so there's nobody at Acme to sign in as.
    app.post("/admin/impersonations")
        .acting_as(&admin)
        .form([
            ("tenant_id", world.acme.id.to_string()),
            ("user_id", world.peter.id.to_string()),
        ])
        .await
        .assert_not_found();

    Ok(())
}

#[laravel::test]
async fn the_support_page_lists_each_tenants_own_team(app: Application) -> laravel::Result<()> {
    world().await?;
    let admin = User::factory().admin().create().await?;

    app.get("/admin/tenants")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .component("admin/tenants")
        .has_count("directory", 3)
        // The picker's own list, which the page mustn't replace: the admin belongs to no tenant.
        .has_count("tenants", 0)
        .equals("directory.0.tenant.slug", "acme")
        .has_count("directory.0.members", 1)
        .equals("directory.0.members.0.name", "Wile E. Coyote")
        .equals("directory.2.tenant.slug", "initech")
        .equals("directory.2.members.0.name", "Peter Gibbons");

    Ok(())
}

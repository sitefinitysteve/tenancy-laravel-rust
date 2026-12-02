use app::models::User;
use laravel::model::create;
use laravel::testing::prelude::*;

#[laravel::test]
async fn the_settings_pages_render(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    for (url, component) in [
        ("/settings/profile", "settings/profile"),
        ("/settings/security", "settings/security"),
        ("/settings/appearance", "settings/appearance"),
    ] {
        app.get(url)
            .acting_as(&user)
            .await
            .assert_inertia()
            .component(component);
    }

    Ok(())
}

#[laravel::test]
async fn users_update_their_profile(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    app.patch("/settings/profile")
        .acting_as(&user)
        .from("/settings/profile")
        .form([("name", "Taylor Otwell"), ("email", "taylor@example.com")])
        .await
        .assert_redirect_to("/settings/profile");

    let user = User::find_or_fail(user.id).await?;
    assert_eq!(user.name, "Taylor Otwell");
    assert_eq!(user.email, "taylor@example.com");

    Ok(())
}

#[laravel::test]
async fn users_change_their_password(app: Application) -> laravel::Result<()> {
    let user = create!(User::factory() { email: "taylor@example.com" }).await?;

    app.put("/settings/password")
        .acting_as(&user)
        .from("/settings/security")
        .form([
            ("current_password", "password"),
            ("password", "a-new-long-password"),
            ("password_confirmation", "a-new-long-password"),
        ])
        .await
        .assert_redirect_back_without_errors();

    app.post("/login")
        .form([("email", "taylor@example.com"), ("password", "a-new-long-password")])
        .await
        .assert_authenticated();

    Ok(())
}

#[laravel::test]
async fn users_delete_their_account_with_their_password(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    app.delete("/settings/profile")
        .acting_as(&user)
        .from("/settings/profile")
        .form([("password", "wrong")])
        .await
        .assert_redirect_back_with_errors(&["password"]);
    assert!(User::find(user.id).await?.is_some());

    app.delete("/settings/profile")
        .acting_as(&user)
        .form([("password", "password")])
        .await
        .assert_redirect_to("/")
        .assert_guest();
    assert!(User::find(user.id).await?.is_none());

    Ok(())
}

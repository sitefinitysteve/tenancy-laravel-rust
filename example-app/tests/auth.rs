use app::models::User;
use laravel::model::create;
use laravel::testing::prelude::*;

#[laravel::test]
async fn users_log_in_and_go_to_their_dashboard(app: Application) -> laravel::Result<()> {
    let user = create!(User::factory() { email: "taylor@example.com" }).await?;

    app.get("/login").await.assert_inertia().component("auth/login");
    app.post("/login")
        .form([("email", "Taylor@example.com"), ("password", "password")])
        .await
        .assert_redirect_to("/dashboard")
        .assert_authenticated_as(&user);

    Ok(())
}

#[laravel::test]
async fn a_wrong_password_doesnt_log_in(app: Application) -> laravel::Result<()> {
    create!(User::factory() { email: "taylor@example.com" }).await?;

    app.post("/login")
        .from("/login")
        .form([("email", "taylor@example.com"), ("password", "wrong")])
        .await
        .assert_redirect_back_with_errors(&["email"])
        .assert_guest();

    Ok(())
}

#[laravel::test]
async fn visitors_register(app: Application) {
    app.get("/register").await.assert_inertia().component("auth/register");
    app.post("/register")
        .form([
            ("name", "Taylor"),
            ("email", "taylor@example.com"),
            ("password", "a-long-password"),
            ("password_confirmation", "a-long-password"),
        ])
        .await
        .assert_redirect_to("/dashboard")
        .assert_authenticated();
}

#[laravel::test]
async fn users_log_out(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    app.post("/logout")
        .acting_as(&user)
        .await
        .assert_redirect_to("/")
        .assert_guest();

    Ok(())
}

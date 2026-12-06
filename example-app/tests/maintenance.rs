mod common;

use common::world;
use tenancy::testing::prelude::*;

#[laravel::test]
async fn a_tenant_down_for_maintenance_is_closed_and_the_others_stay_open(app: Application) -> laravel::Result<()> {
    let world = world().await?;

    app.command("tenants:down --tenant globex").await.assert_successful();

    app.get("/globex/dashboard")
        .acting_as(&world.user)
        .await
        .assert_status(503)
        .assert_dont_see("Doomsday device");
    app.get("/acme/dashboard").acting_as(&world.user).await.assert_ok();

    app.command("tenants:up --tenant globex").await.assert_successful();

    app.get("/globex/dashboard").acting_as(&world.user).await.assert_ok();

    Ok(())
}

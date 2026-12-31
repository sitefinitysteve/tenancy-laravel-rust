//! The end of an impersonation, and the event that records it. `tests/http.rs` covers signing in.

mod common;

use std::sync::{Mutex, PoisonError};

use common::{Tenant, tenant};
use laravel::event::Event;
use laravel::model::create;
use laravel::testing::TestResponse;
use tenancy::events::ImpersonationEnded;
use tenancy::testing::prelude::*;

/// The ended visits listeners were told about, as
/// `tenant-key:tenant-id:user:impersonator:tenant-the-listener-ran-as`.
static ENDED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Those of the tenant `key`. Each test has tenants of its own, since they share the list.
fn ended_at(key: &str) -> Vec<String> {
    ENDED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|line| line.split(':').next() == Some(key))
        .cloned()
        .collect()
}

/// Records each end, and fails for the tenant `end-failing` once it has.
async fn record_end(event: Event<ImpersonationEnded>) -> laravel::Result<()> {
    ENDED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(format!(
            "{}:{}:{}:{}:{:?}",
            event.tenant_key(),
            event.tenant_id(),
            event.user_id(),
            event.impersonator_id(),
            tenancy::key()
        ));
    if event.tenant_key() == "end-failing" {
        return Err(laravel::Error::msg("the audit log is down"));
    }

    Ok(())
}

fn recording() -> Application {
    common::create_from(
        common::configure()
            .with_events(|events, _| {
                events.listen(record_end);
            })
            .with_services(|app| {
                app.singleton(async |_| Ok(common::ByKey));
            }),
    )
}

async fn tenant_with_a_user(slug: &str) -> laravel::Result<Tenant> {
    let tenant = tenant(slug).await?;
    tenant
        .run(async {
            create!(common::User {
                name: "User",
                email: format!("user@{slug}.test"),
                password: "secret"
            })
            .await
        })
        .await?;

    Ok(tenant)
}

/// Signs the admin `7` in as the tenant's user `1`.
async fn visit(app: &Application, tenant: &Tenant) -> laravel::Result<TestResponse> {
    let token = tenancy::impersonation::token(tenant, 1, "/dashboard")
        .impersonator(7)
        .await?;
    let visit = app
        .get(format!("/sign-in/{token}"))
        .for_tenant(tenant)
        .await;
    visit.assert_redirect_to("/dashboard");

    Ok(visit)
}

#[laravel::test(app = recording)]
async fn finishing_an_impersonation_is_announced_once_for_its_own_tenant(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant_with_a_user("end-acme").await?;
    let globex = tenant_with_a_user("end-globex").await?;
    let at_acme = visit(&app, &acme).await?;
    let at_globex = visit(&app, &globex).await?;
    // Signing in ends nothing.
    assert!(ended_at("end-acme").is_empty());

    let finished = app
        .get("/finish-visit")
        .with_cookies_from(&at_acme)
        .for_tenant(&acme)
        .await;
    finished.assert_ok().assert_see("Some(7)");
    // Told centrally, naming the tenant, the user, and who was impersonating them.
    let announced = [format!("end-acme:{}:1:7:None", acme.id)];
    assert_eq!(ended_at("end-acme"), announced);

    // Finishing again, with the new session or the old one's cookie, ends nothing more.
    for cookies in [&finished, &at_acme] {
        app.get("/finish-visit")
            .with_cookies_from(cookies)
            .for_tenant(&acme)
            .await
            .assert_ok()
            .assert_see("None");
    }
    assert_eq!(ended_at("end-acme"), announced);

    // The same user ID at the other tenant is someone else, who is still being impersonated.
    assert!(ended_at("end-globex").is_empty());
    app.get("/impersonator")
        .with_cookies_from(&at_globex)
        .for_tenant(&globex)
        .await
        .assert_see("Some(7)");

    Ok(())
}

#[laravel::test(app = recording)]
async fn a_session_nobody_is_impersonating_in_announces_no_end(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant_with_a_user("end-ordinary").await?;
    let user = acme
        .run(async { common::User::query().first_or_fail().await })
        .await?;

    // A guest, a user who signed in themselves, and a visit whose token named nobody.
    app.get("/finish-visit")
        .for_tenant(&acme)
        .await
        .assert_ok()
        .assert_see("None");
    app.get("/finish-visit")
        .acting_as(&user)
        .for_tenant(&acme)
        .await
        .assert_ok()
        .assert_see("None");
    let token = tenancy::impersonation::token(&acme, 1, "/dashboard").await?;
    let unnamed = app.get(format!("/sign-in/{token}")).for_tenant(&acme).await;
    app.get("/finish-visit")
        .with_cookies_from(&unnamed)
        .for_tenant(&acme)
        .await
        .assert_ok()
        .assert_see("None");
    // They're left signed in.
    app.get("/me")
        .with_cookies_from(&unnamed)
        .for_tenant(&acme)
        .await
        .assert_see("user@end-ordinary.test");

    // Nor does a visit's cookie taken to the central application, or to another tenant.
    let other = tenant_with_a_user("end-elsewhere").await?;
    let visit = visit(&app, &acme).await?;
    app.get("/central/finish-visit")
        .with_cookies_from(&visit)
        .await
        .assert_ok()
        .assert_see("None");
    app.get("/finish-visit")
        .with_cookies_from(&visit)
        .for_tenant(&other)
        .await
        .assert_ok()
        .assert_see("None");
    assert!(ended_at("end-ordinary").is_empty());
    assert!(ended_at("end-elsewhere").is_empty());

    // A central session that somehow holds a visit's marker is signed out, and since it's no
    // tenant's, no tenant is named as its own.
    app.get("/central/finish-visit")
        .with_session(serde_json::json!({ "tenancy.impersonator": [1, "4242"] }))
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_see("Some(4242)");
    let ended = ENDED.lock().unwrap_or_else(PoisonError::into_inner);
    assert!(
        !ended.iter().any(|line| line.contains(":4242:")),
        "{ended:?}"
    );

    Ok(())
}

#[laravel::test(app = recording)]
async fn a_visit_that_couldnt_be_finished_announces_no_end(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant_with_a_user("end-refused").await?;
    tenant_with_a_user("end-nested").await?;
    let visit = visit(&app, &acme).await?;

    // Work for another tenant doesn't own the request's session.
    app.get("/finish-visit/end-nested")
        .with_cookies_from(&visit)
        .for_tenant(&acme)
        .await
        .assert_forbidden();
    // The visit is known, and Laravel fails to sign the user out.
    app.get("/finish-visit-by-key")
        .with_cookies_from(&visit)
        .for_tenant(&acme)
        .await
        .assert_status(500);
    assert!(ended_at("end-refused").is_empty());
    assert!(ended_at("end-nested").is_empty());

    // It's still going, and can still be finished.
    app.get("/finish-visit")
        .with_cookies_from(&visit)
        .for_tenant(&acme)
        .await
        .assert_see("Some(7)");
    assert_eq!(ended_at("end-refused").len(), 1);

    Ok(())
}

#[laravel::test(app = recording)]
async fn a_failed_observer_leaves_the_visit_ended(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let failing = tenant_with_a_user("end-failing").await?;
    let visit = visit(&app, &failing).await?;

    let finished = app
        .get("/finish-visit")
        .with_cookies_from(&visit)
        .for_tenant(&failing)
        .await;
    finished.assert_ok().assert_see("Some(7)");
    assert_eq!(ended_at("end-failing").len(), 1);
    app.get("/me")
        .with_cookies_from(&finished)
        .for_tenant(&failing)
        .await
        .assert_see("guest");

    Ok(())
}

#[laravel::event::listener(queued)]
async fn audit_end(_: Event<ImpersonationEnded>) {}

#[laravel::test]
async fn a_queued_record_of_an_end_holds_only_who_left_whom() -> laravel::Result<()> {
    let app = common::create_from(
        common::configure()
            .with_envs([("QUEUE_CONNECTION", "database")])
            .with_events(|events, _| {
                events.listen(audit_end);
            }),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant_with_a_user("end-queued").await?;
        let visit = visit(&app, &acme).await?;
        app.get("/finish-visit")
            .with_cookies_from(&visit)
            .for_tenant(&acme)
            .await
            .assert_see("Some(7)");

        let payloads = tenancy::central(async {
            laravel::db::table("jobs").pluck::<String>("payload").await
        })
        .await?;
        let [payload] = payloads.try_into().expect("one queued listener");
        assert!(
            payload.contains(&format!(
                r#""ended":{{"version":"1","tenant_key":"end-queued","tenant_id":"{}","user_id":"1","impersonator_id":"7"}}"#,
                acme.id
            )),
            "{payload}"
        );
        assert!(!payload.contains("user@"), "{payload}");
        assert!(!payload.contains("/dashboard"), "{payload}");

        Ok(())
    })
    .await
}

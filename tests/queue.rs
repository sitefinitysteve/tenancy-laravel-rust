mod common;

use common::{Project, RecordTenant, tenant};
use futures_util::FutureExt;
use tenancy::testing::prelude::*;

async fn names() -> laravel::Result<Vec<String>> {
    Ok(Project::query()
        .get()
        .await?
        .into_iter()
        .map(|project| project.name)
        .collect())
}

#[laravel::test(app = common::create)]
async fn a_job_runs_as_the_tenant_that_dispatched_it(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;

    acme.run(async { RecordTenant.dispatch().await }).await?;
    app.post("/record").for_tenant(&globex).await.assert_ok();

    assert_eq!(acme.run(names()).await?, ["ran as acme"]);
    assert_eq!(globex.run(names()).await?, ["ran as globex"]);

    Ok(())
}

#[laravel::test]
async fn a_worker_runs_a_job_as_its_tenant() -> laravel::Result<()> {
    let app = common::configure_with([("QUEUE_CONNECTION", "database")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = common::tenant("acme").await?;
        let globex = common::tenant("globex").await?;

        acme.run(async { common::RecordTenant.dispatch().await.map(drop) })
            .await?;
        globex
            .run(async { common::RecordTenant.dispatch().await.map(drop) })
            .await?;
        common::RecordTenant.dispatch().await?;
        acme.run(async { common::Explode.dispatch().await.map(drop) })
            .await?;
        acme.run(async { common::Forgetful.dispatch().await.map(drop) })
            .await?;

        app.command("queue:work --stop-when-empty").await;

        assert_eq!(
            acme.run(common::names()).await?,
            ["ran as acme", "failed as acme"]
        );
        assert_eq!(globex.run(common::names()).await?, ["ran as globex"]);
        assert_eq!(
            common::names().await?,
            ["ran as central", "forgetful ran as central"]
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_job_doesnt_run_as_a_later_tenant_with_the_same_key() -> laravel::Result<()> {
    let app = common::configure_with([("QUEUE_CONNECTION", "database")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let first = common::tenant("acme").await?;
        first
            .run(async { common::RecordTenant.dispatch().await.map(drop) })
            .await?;

        // The tenant is deleted before a worker gets to its job, and its key is given away.
        first.drop_database().await?;
        common::Tenant::query().delete().await?;
        let second = common::tenant("acme").await?;
        assert_ne!(first.id, second.id);

        app.command("queue:work --stop-when-empty").await;

        assert!(second.run(common::names()).await?.is_empty());
        assert!(common::names().await?.is_empty());

        Ok(())
    })
    .await
}

/// Records which tenant its step ran as, in the database the step's queries go to.
#[derive(laravel::queue::Queueable)]
pub struct RecordStep;

#[laravel::workflow::workflow(name = "tests.record-step")]
impl RecordStep {
    async fn handle(self, run: &laravel::workflow::Run) -> laravel::Result<()> {
        run.step(
            "record",
            tenancy::queue::as_tenant(async {
                let tenant = tenancy::key().unwrap_or_else(|| "central".to_owned());
                laravel::model::create!(Project {
                    name: format!("step ran as {tenant}")
                })
                .await
                .map(drop)
            }),
        )
        .await
    }
}

#[laravel::test]
async fn a_workflow_waits_in_the_central_database_and_its_steps_run_as_its_tenant()
-> laravel::Result<()> {
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("WORKFLOW_STORE", "database"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        // Started inside each tenant, where the default connection is the tenant's. The runs are
        // kept where the worker looks for them.
        acme.run(async { RecordStep.start().await.map(drop) })
            .await?;
        globex
            .run(async { RecordStep.start().await.map(drop) })
            .await?;
        assert_eq!(laravel::db::table("workflow_runs").count().await?, 2);

        app.command("queue:work --stop-when-empty").await;

        assert_eq!(acme.run(names()).await?, ["step ran as acme"]);
        assert_eq!(globex.run(names()).await?, ["step ran as globex"]);
        assert!(names().await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_workflow_store_that_would_follow_a_tenants_connection_stops_the_application()
-> laravel::Result<()> {
    // A database store added in the application's own configuration, after the provider pointed
    // the ones it could see at the central connection.
    let builder = common::configure().with_config(|config, _| {
        config
            .workflow
            .add_store("reports", laravel::config::workflow::DatabaseStore::new());
    });
    let app = common::create_from(builder);

    let booted = std::panic::AssertUnwindSafe(app.scope(async || {}))
        .catch_unwind()
        .await;
    assert!(booted.is_err());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_job_that_names_a_tenant_without_its_primary_key_doesnt_run(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = common::tenant("acme").await?;

    // A job that carries a tenant's key and not its primary key can't be told apart from one
    // dispatched by an earlier tenant with that key, so it doesn't run as anyone.
    laravel::context::add_hidden("tenancy.tenant", "acme");
    let dispatched = common::RecordTenant.dispatch().await;

    assert!(dispatched.is_err(), "{dispatched:?}");
    assert!(acme.run(common::names()).await?.is_empty());
    assert!(common::names().await?.is_empty());

    Ok(())
}

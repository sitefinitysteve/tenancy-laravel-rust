mod common;

use common::{Project, RecordTenant, tenant};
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

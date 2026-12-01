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

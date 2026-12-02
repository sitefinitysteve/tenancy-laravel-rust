//! An application whose central data is on a connection with a name of its own, with
//! `TENANCY_CENTRAL_CONNECTION`, and whose default connection points nowhere.
//!
//! Work that's neither a tenant's nor, on purpose, central then reaches no data at all, where it
//! would otherwise read the central application's.

mod common;

use common::{Forgetful, Project, RecordTenant, here, names, tenant};
use laravel::config::database::{ConnectionConfig, Source};
use laravel::db;
use laravel::model::create;
use tenancy::testing::prelude::*;

/// The test application, with a default connection named `nowhere` that holds no tables.
fn application<const N: usize>(envs: [(&'static str, &'static str); N]) -> Application {
    let builder = common::configure()
        .with_envs(envs)
        .with_env("TENANCY_CENTRAL_CONNECTION", "central")
        .with_config(|config, _| {
            let central = config.database.connections["central"].clone();
            let Source::Url(url) = &central.source else {
                panic!("the test application's central connection has a URL");
            };
            let nowhere = if url.starts_with("sqlite") {
                ConnectionConfig::new(url.replace("central.sqlite", "nowhere.sqlite"))
            } else if url.starts_with("postgres") {
                // The same database, looking at a schema that isn't there.
                central.clone().initialize("SET search_path TO nowhere")
            } else {
                let server = url
                    .rsplit_once('/')
                    .map_or(url.as_str(), |(server, _)| server);

                ConnectionConfig::new(format!("{server}/information_schema"))
            };
            config.database.add_connection("nowhere", nowhere);
            config.database.default = "nowhere".to_owned();
        });

    common::create_from(builder)
}

const MIGRATE: &str = "migrate --database central --force";

fn nowhere() -> (Option<String>, String) {
    (None, "nowhere".to_owned())
}

#[laravel::test]
async fn nothing_reaches_central_data_without_saying_so() -> laravel::Result<()> {
    let app = application([]);

    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        tenancy::central(async { create!(Project { name: "Central" }).await }).await?;
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        // With no tenant, and without `tenancy::central`, a query finds no table to read.
        assert_eq!(here(), nowhere());
        assert!(names().await.is_err());
        assert!(create!(Project { name: "Stray" }).await.is_err());

        // Central is somewhere you go on purpose.
        let (place, central) = tenancy::central(async { (here(), names().await) }).await;
        assert_eq!(place, (None, "central".to_owned()));
        assert_eq!(central?, ["Central"]);

        // A tenant is a tenant, and reaches central the same way.
        let inside = acme
            .run(async { (names().await, tenancy::central(names()).await) })
            .await;
        assert_eq!(inside.0?, ["Rocket"]);
        assert_eq!(inside.1?, ["Central"]);
        assert_eq!(here(), nowhere());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn only_a_central_domain_runs_the_central_application() -> laravel::Result<()> {
    let app = application([]);

    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        tenancy::central(async { create!(Project { name: "Central" }).await }).await?;
        let acme = tenant("acme").await?;
        acme.run(async { create!(Project { name: "Rocket" }).await })
            .await?;

        // A central domain is put on the central connection, in every group and in none.
        app.get("/central/projects")
            .await
            .assert_ok()
            .assert_see("Central");
        let ungrouped = app.get("/ungrouped").await;
        assert_eq!(
            ungrouped.text(),
            "key=None connection=central projects=[Central]"
        );
        // A tenant's domain is the tenant.
        app.get("/projects")
            .for_tenant(&acme)
            .await
            .assert_ok()
            .assert_see("Rocket")
            .assert_dont_see("Central");

        // A host that's neither a central domain nor a tenant's runs nothing central.
        let stray = app
            .get("/central/projects")
            .header("host", "stranger.test")
            .await;
        stray.assert_status(500).assert_dont_see("Central");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_job_that_says_nothing_reaches_nothing() -> laravel::Result<()> {
    let app = application([]);

    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;

        // A tenant's job that forgets `TenantAware` fails. It doesn't run on central data.
        let forgotten = acme
            .run(async { Forgetful.dispatch().await.map(drop) })
            .await;
        assert!(forgotten.is_err());
        assert!(tenancy::central(names()).await?.is_empty());

        // With `TenantAware`, a tenant's job is the tenant's, and one dispatched with no tenant
        // is central work.
        acme.run(async { RecordTenant.dispatch().await.map(drop) })
            .await?;
        RecordTenant.dispatch().await?;

        assert_eq!(acme.run(names()).await?, ["ran as acme"]);
        assert_eq!(tenancy::central(names()).await?, ["ran as central"]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn jobs_wait_on_the_named_central_connection() -> laravel::Result<()> {
    let app = application([("QUEUE_CONNECTION", "database")]);

    app.scope(async || {
        app.command(MIGRATE).await.assert_successful();
        let acme = tenant("acme").await?;

        acme.run(async { RecordTenant.dispatch().await.map(drop) })
            .await?;

        let waiting = tenancy::central(async { db::table("jobs").count().await }).await?;
        assert_eq!(waiting, 1);
        app.command("queue:work --stop-when-empty").await;
        assert_eq!(acme.run(names()).await?, ["ran as acme"]);

        Ok(())
    })
    .await
}

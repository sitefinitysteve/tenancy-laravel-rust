mod common;

use common::{Domain, Project, Tenant, tenant};
use laravel::Application;
use laravel::model::create;
use laravel::testing::prelude::*;
use tenancy::prelude::*;

async fn names() -> laravel::Result<Vec<String>> {
    Ok(Project::query()
        .get()
        .await?
        .into_iter()
        .map(|project| project.name)
        .collect())
}

#[laravel::test(app = common::create)]
async fn each_tenant_has_a_database_of_its_own(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;

    acme.run(async { create!(Project { name: "Rocket" }).await })
        .await?;
    globex
        .run(async { create!(Project { name: "Reactor" }).await })
        .await?;

    assert_eq!(acme.run(names()).await?, ["Rocket"]);
    assert_eq!(globex.run(names()).await?, ["Reactor"]);

    Ok(())
}

fn finding_tenants_with_their_domains() -> Application {
    common::create_from(common::configure_providing(
        common::provider().find_with(Tenant::domains),
    ))
}

#[laravel::test(app = finding_tenants_with_their_domains)]
async fn the_current_tenant_comes_with_the_relations_the_provider_names(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    create!(Domain {
        tenant_id: acme.id,
        domain: "acme.com"
    })
    .await?;
    create!(Domain {
        tenant_id: globex.id,
        domain: "globex.com"
    })
    .await?;

    async fn domains() -> laravel::Result<Vec<String>> {
        let tenant = Tenant::current().await?.expect("a current tenant");

        Ok(tenant
            .domains
            .iter()
            .map(|domain| domain.domain.clone())
            .collect())
    }

    assert_eq!(acme.run(domains()).await?, ["acme.com"]);
    assert_eq!(globex.run(domains()).await?, ["globex.com"]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_current_tenant_follows_the_scope(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;

    assert_eq!(tenancy::key(), None);
    assert!(Tenant::current().await?.is_none());

    acme.run(async {
        assert_eq!(tenancy::key().as_deref(), Some("acme"));
        assert_eq!(
            Tenant::current()
                .await?
                .map(|tenant| tenant.name)
                .as_deref(),
            Some("acme")
        );

        globex
            .run(async { assert_eq!(tenancy::key().as_deref(), Some("globex")) })
            .await;
        tenancy::central(async { assert_eq!(tenancy::key(), None) }).await;

        assert_eq!(tenancy::key().as_deref(), Some("acme"));

        Ok::<_, laravel::Error>(())
    })
    .await?;

    assert_eq!(tenancy::key(), None);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn tenants_running_at_once_never_see_each_other(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let slugs: Vec<String> = (0..8).map(|number| format!("tenant{number}")).collect();
    let mut tenants = Vec::new();
    for slug in &slugs {
        tenants.push(tenant(slug).await?);
    }

    let finished = laravel::task::map(tenants, 8, async |tenant| {
        let slug = tenant.slug.clone();
        tenant
            .run(async move {
                for round in 0..20 {
                    create!(Project {
                        name: format!("{slug}-{round}")
                    })
                    .await?;
                    tokio::task::yield_now().await;
                    assert_eq!(tenancy::key().as_deref(), Some(slug.as_str()));

                    // A spawned task keeps the tenant it was spawned in.
                    let spawned =
                        laravel::task::spawn(async { (tenancy::key(), names().await) }).await?;
                    assert_eq!(spawned.0.as_deref(), Some(slug.as_str()));
                    assert!(
                        spawned
                            .1?
                            .iter()
                            .all(|name| name.starts_with(&format!("{slug}-")))
                    );
                }

                names().await
            })
            .await
    })
    .await?;

    for (slug, names) in slugs.iter().zip(finished) {
        assert_eq!(names.len(), 20);
        assert!(
            names
                .iter()
                .all(|name| name.starts_with(&format!("{slug}-")))
        );
    }

    Ok(())
}

#[laravel::test]
async fn the_central_password_provider_is_never_asked_for_a_tenants_own_server()
-> laravel::Result<()> {
    // A password provider is for a server: SQLite has none.
    let Ok(server) = std::env::var("TENANCY_TEST_SERVER") else {
        return Ok(());
    };
    if std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|isolation| isolation != "database") {
        return Ok(());
    }
    // The provider hands out the password the test server's URL has, and notes which tenant's
    // work asked for it.
    let password = server
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('@'))
        .and_then(|(login, _)| login.split_once(':'))
        .map(|(_, password)| password.to_owned())
        .unwrap_or_default();
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let noted = std::sync::Arc::clone(&asked);
    let app = common::create_from(common::configure().with_config(move |config, _| {
        let central = config
            .database
            .connections
            .get_mut("central")
            .expect("the central connection");
        let (password, noted) = (password.clone(), std::sync::Arc::clone(&noted));
        central.password_provider = Some(laravel::config::database::PasswordProvider::new(
            move |_| {
                noted
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(tenancy::key());
                let password = password.clone();
                async move { Ok(password) }
            },
        ));
    }));

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let remote = tenant("remote").await?;

        assert!(acme.run(names()).await?.is_empty());
        assert!(remote.run(names()).await?.is_empty());

        // A tenant on the central server signs in as the central login, so it asks. A tenant on
        // a server of its own signs in with that server's credentials, and never does.
        let asked = asked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(asked.contains(&Some("acme".to_owned())));
        assert!(!asked.contains(&Some("remote".to_owned())));

        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_tenant_can_be_on_a_database_server_of_its_own(app: Application) -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_ISOLATION").is_ok_and(|isolation| isolation != "database") {
        return Ok(());
    }
    app.command("migrate --force").await.assert_successful();
    let remote = tenant("remote").await?;
    let acme = tenant("acme").await?;

    remote
        .run(async { create!(Project { name: "Far away" }).await })
        .await?;

    assert_eq!(remote.run(names()).await?, ["Far away"]);
    assert!(acme.run(names()).await?.is_empty());

    // With SQLite, the tenant's file is in its own server's directory, not the central one.
    if let Some(path) = common::remote_server().strip_prefix("sqlite://") {
        let directory = path.rsplit_once('/').map_or("", |(directory, _)| directory);
        let files: Vec<_> = std::fs::read_dir(directory)?
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(files.iter().any(|file| file.ends_with("_remote.sqlite")));
    }

    remote.drop_database().await?;
    remote.create_database().await?;
    assert!(remote.run(names()).await?.is_empty());

    Ok(())
}

mod common;

use common::{Project, RecordTenant, tenant};
use futures_util::FutureExt;
use laravel::model::create;
use laravel::queue::{Queueable, job};
use tenancy::queue::TenantAware;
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

/// The warnings logged on this thread while it's set: each one's message and its `job`.
#[derive(Clone, Default)]
struct Warnings(std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>);

impl Warnings {
    fn taken(&self) -> Vec<(String, String)> {
        std::mem::take(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

#[derive(Default)]
struct Fields {
    message: String,
    job: String,
}

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "message" => self.message = format!("{value:?}"),
            "job" => self.job = format!("{value:?}"),
            _ => {}
        }
    }
}

impl tracing::Subscriber for Warnings {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.is_event() && *metadata.level() == tracing::Level::WARN
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((fields.message, fields.job));
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// The jobs a worker warned ran in the central context though a tenant dispatched them.
fn run_centrally(warnings: &Warnings) -> Vec<String> {
    warnings
        .taken()
        .into_iter()
        .filter(|(message, _)| message.contains("ran in the central context"))
        .map(|(_, job)| job)
        .collect()
}

#[laravel::test]
async fn a_worker_warns_about_a_tenants_job_that_ran_centrally() -> laravel::Result<()> {
    let warnings = Warnings::default();
    let _listening = tracing::subscriber::set_default(warnings.clone());
    let app = common::configure_with([("QUEUE_CONNECTION", "database")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;

        // A tenant's job without `TenantAware` is warned about. One with it isn't, and neither
        // is Laravel's mail delivery, which sends what was rendered when the tenant queued it.
        acme.run(async {
            common::Forgetful.dispatch().await?;
            RecordTenant.dispatch().await?;
            laravel::mail::to("someone@example.com")
                .queue(
                    laravel::mail::Message::new()
                        .subject("Hello")
                        .text("From acme"),
                )
                .await?;

            Ok::<_, laravel::Error>(())
        })
        .await?;
        app.command("queue:work --stop-when-empty").await;

        let warned = run_centrally(&warnings);
        assert_eq!(warned.len(), 1, "{warned:?}");
        assert!(
            warned[0].contains("Forgetful") || warned[0].contains("forgetful"),
            "{warned:?}"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_job_listed_as_central_isnt_warned_about() -> laravel::Result<()> {
    let warnings = Warnings::default();
    let _listening = tracing::subscriber::set_default(warnings.clone());

    // The name a worker gives the job, from a first run.
    let name = {
        let app = common::configure_with([("QUEUE_CONNECTION", "database")]);
        app.scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = tenant("acme").await?;
            acme.run(async { common::Forgetful.dispatch().await.map(drop) })
                .await?;
            app.command("queue:work --stop-when-empty").await;

            Ok::<_, laravel::Error>(run_centrally(&warnings))
        })
        .await?
    };
    assert_eq!(name.len(), 1, "{name:?}");
    let name: &'static str = Box::leak(name[0].trim_matches('"').to_owned().into_boxed_str());

    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("TENANCY_CENTRAL_JOBS", name),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async { common::Forgetful.dispatch().await.map(drop) })
            .await?;
        app.command("queue:work --stop-when-empty").await;

        let warned = run_centrally(&warnings);
        assert!(warned.is_empty(), "{warned:?}");

        Ok(())
    })
    .await
}

/// Records the link it builds to `/home`, as the tenant that dispatched it.
#[derive(Queueable)]
struct LinkHome;

#[job]
impl LinkHome {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let link = tenancy::url::to("/home").await?;
        create!(Project { name: link }).await?;

        Ok(())
    }
}

#[laravel::test]
async fn jobs_for_two_tenants_on_one_worker_each_link_to_their_own_tenant() -> laravel::Result<()> {
    let app = common::configure_with([("QUEUE_CONNECTION", "database")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;

        // One worker takes them in turn: acme, globex, acme, globex.
        for _ in 0..2 {
            acme.run(async { LinkHome.dispatch().await.map(drop) })
                .await?;
            globex
                .run(async { LinkHome.dispatch().await.map(drop) })
                .await?;
        }
        app.command("queue:work --stop-when-empty").await;

        let (acme_home, globex_home) = (acme.url("/home"), globex.url("/home"));
        assert_ne!(acme_home, globex_home);
        assert_eq!(acme.run(names()).await?, [acme_home.clone(), acme_home]);
        assert_eq!(
            globex.run(names()).await?,
            [globex_home.clone(), globex_home]
        );

        // In the central context, it's a link on the central domain.
        assert_eq!(tenancy::url::to("/home").await?, laravel::url::to("/home"));

        Ok(())
    })
    .await
}

/// Records which tenant it ran as and for which product. Unique per product: `keyed` puts the
/// tenant in its unique ID with `tenancy::cache::key`, as the queues guide says to.
#[derive(Queueable)]
pub struct Reindex {
    product: i64,
    keyed: bool,
}

#[job(unique_for = 1.hours())]
impl Reindex {
    fn unique_id(&self) -> String {
        if self.keyed {
            tenancy::cache::key(&self.product.to_string())
        } else {
            self.product.to_string()
        }
    }

    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let name = tenancy::key().unwrap_or_else(|| "central".to_owned());
        create!(Project {
            name: format!("reindexed {} as {name}", self.product)
        })
        .await?;

        Ok(())
    }
}

/// Has each tenant dispatch `Reindex` for product 5, works the queue, and returns what each
/// tenant has recorded.
async fn reindex(
    app: &Application,
    tenants: [&common::Tenant; 2],
    keyed: bool,
) -> laravel::Result<(Vec<String>, Vec<String>)> {
    for tenant in tenants {
        tenant
            .run(async { Reindex { product: 5, keyed }.dispatch().await.map(drop) })
            .await?;
    }
    app.command("queue:work --stop-when-empty").await;

    Ok((
        tenants[0].run(names()).await?,
        tenants[1].run(names()).await?,
    ))
}

#[laravel::test]
async fn a_unique_job_keyed_with_the_tenants_cache_key_runs_for_each_tenant() -> laravel::Result<()>
{
    // A store every tenant shares, as Redis is.
    let app = common::configure_with([("QUEUE_CONNECTION", "database"), ("CACHE_STORE", "memory")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let tenants = [&tenant("acme").await?, &tenant("globex").await?];

        let (acme, globex) = reindex(&app, tenants, true).await?;
        assert_eq!(acme, ["reindexed 5 as acme"]);
        assert_eq!(globex, ["reindexed 5 as globex"]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_unique_job_not_keyed_with_the_tenant_is_dropped_for_another_tenant()
-> laravel::Result<()> {
    let app = common::configure_with([("QUEUE_CONNECTION", "database"), ("CACHE_STORE", "memory")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let tenants = [&tenant("acme").await?, &tenant("globex").await?];

        // Laravel's lock is named after the job and its unique ID alone, so `acme`'s job holds
        // it, and `globex`'s dispatch is ignored. This is why the guide says to key it.
        let (acme, globex) = reindex(&app, tenants, false).await?;
        assert_eq!(acme, ["reindexed 5 as acme"]);
        assert!(globex.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenants_unique_job_lets_go_of_its_lock_when_locks_are_kept_centrally()
-> laravel::Result<()> {
    // The database store keeps a tenant's values in the tenant's database. A unique job's lock is
    // taken there when the tenant dispatches it, but the worker lets go of it from the central
    // context. With the store's locks on the central connection, both happen in one place.
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("CACHE_STORE", "database"),
        ("DB_CACHE_LOCK_CONNECTION", "central"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let tenants = [&tenant("acme").await?, &tenant("globex").await?];

        let (acme, globex) = reindex(&app, tenants, true).await?;
        assert_eq!(acme, ["reindexed 5 as acme"]);
        assert_eq!(globex, ["reindexed 5 as globex"]);

        // The first jobs let go of their locks, so the next ones run too.
        let (acme, globex) = reindex(&app, tenants, true).await?;
        assert_eq!(acme, ["reindexed 5 as acme", "reindexed 5 as acme"]);
        assert_eq!(globex, ["reindexed 5 as globex", "reindexed 5 as globex"]);

        Ok(())
    })
    .await
}

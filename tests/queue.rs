mod common;

use common::{Project, RecordTenant, tenant};
use futures_util::FutureExt;
use laravel::lang;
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

/// Renames its own `tenant` label to another tenant's key, then records which tenant its step ran
/// as.
#[derive(laravel::queue::Queueable)]
pub struct RelabelStep;

#[laravel::workflow::workflow(name = "tests.relabel-step")]
impl RelabelStep {
    async fn handle(self, run: &laravel::workflow::Run) -> laravel::Result<()> {
        run.set_attribute("tenant", "globex");
        RecordStep.handle(run).await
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
            laravel::broadcast::private(tenancy::broadcast::channel("orders"))
                .send("Updated", serde_json::json!({"tenant": tenancy::key()}))
                .await?;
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

#[laravel::test]
async fn a_workflow_cannot_start_under_another_owner() -> laravel::Result<()> {
    use tenancy::workflow::start;
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("WORKFLOW_STORE", "database"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let pending = || async { start(RecordStep) };
        let unique = || async { start(RecordStep).unique("report").claim("decision") };
        let ordinary = acme.run(pending()).await;
        let claimed = acme.run(unique()).await;
        let to_central = acme.run(pending()).await;
        let from_central = start(RecordStep);
        let results = [
            globex.run(async { ordinary.await.map(drop) }).await,
            globex.run(async { claimed.await.map(drop) }).await,
            to_central.await.map(drop),
            acme.run(async { from_central.await.map(drop) }).await,
        ];
        for result in results {
            let error = result.expect_err("a different owner");
            assert!(error.to_string().contains("other work than"), "{error}");
            // The error names no tenant, since it may reach a page another tenant sees.
            assert!(!error.to_string().contains("acme"), "{error}");
            assert!(!error.to_string().contains("globex"), "{error}");
        }
        for table in ["workflow_runs", "jobs"] {
            assert_eq!(laravel::db::table(table).count().await?, 0);
        }
        assert!(acme.run(names()).await?.is_empty());
        assert!(globex.run(names()).await?.is_empty());
        assert!(names().await?.is_empty());

        let same = acme.run(pending()).await;
        let id = acme.run(async { same.await }).await?;
        let claimed = acme.run(unique()).await;
        acme.run(async { claimed.await }).await?;
        start(RecordStep).await?;
        app.command("queue:work --stop-when-empty").await;
        assert!(
            acme.run(async { tenancy::workflow::find(id).await })
                .await?
                .is_some()
        );
        assert!(
            globex
                .run(async { tenancy::workflow::find(id).await })
                .await?
                .is_none()
        );
        assert_eq!(
            acme.run(names()).await?,
            ["step ran as acme", "step ran as acme"]
        );
        assert!(globex.run(names()).await?.is_empty());
        assert_eq!(names().await?, ["step ran as central"]);

        // The tenant's tag is the package's to set, so a start can't name another tenant.
        let forged = acme
            .run(async { start(RecordStep).attribute("tenant", "globex").await })
            .await;
        assert!(
            forged
                .expect_err("a forged tag")
                .to_string()
                .contains("another name")
        );
        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_job_with_only_a_tenant_id_never_runs_centrally(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    laravel::context::add_hidden("tenancy.tenant_id", acme.id.to_string());
    let error = RecordTenant
        .dispatch()
        .await
        .expect_err("missing tenant key");
    assert!(
        format!("{error:#}").contains("without both its key"),
        "{error}"
    );
    assert!(names().await?.is_empty());
    assert!(acme.run(names()).await?.is_empty());
    Ok(())
}

/// Waits for a decision, on a token that belongs to the tenant that started it.
#[derive(laravel::queue::Queueable)]
pub struct WaitForDecision;

#[laravel::workflow::workflow(name = "tests.wait-for-decision")]
impl WaitForDecision {
    async fn handle(self, run: &laravel::workflow::Run) -> laravel::Result<()> {
        let _approved: bool = run.wait_for(tenancy::workflow::token("decision")).await?;

        Ok(())
    }
}

#[laravel::test]
async fn a_workflow_lookup_cannot_be_awaited_by_another_tenant() -> laravel::Result<()> {
    use tenancy::workflow::{find, start, token, waiting_for};
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("WORKFLOW_STORE", "database"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let id = acme.run(async { start(WaitForDecision).await }).await?;
        // The run reaches its wait.
        app.command("queue:work --stop-when-empty").await;
        let waiting = acme.run(async { token("decision") }).await;

        // Built and awaited as acme, even in separate blocks, both lookups find the run.
        let found = |run: laravel::Result<Option<laravel::workflow::RunInfo>>| {
            run.map(|run| run.map(|run| run.id()))
        };
        assert_eq!(found(acme.run(async { find(id).await }).await)?, Some(id));
        #[allow(
            clippy::async_yields_async,
            reason = "the lookup is built in one of acme's blocks and awaited in another"
        )]
        let later = acme.run(async { find(id) }).await;
        assert_eq!(found(acme.run(later).await)?, Some(id));
        assert_eq!(
            found(acme.run(async { waiting_for(waiting.clone()).await }).await)?,
            Some(id)
        );

        // Built as acme, and awaited as another tenant or centrally, they return an error.
        #[allow(
            clippy::async_yields_async,
            reason = "the lookup is carried out of acme's work unawaited, which is the point"
        )]
        let lookups = [
            globex.run(acme.run(async { find(id) }).await).await,
            acme.run(async { find(id) }).await.await,
            globex
                .run(acme.run(async { waiting_for(waiting.clone()) }).await)
                .await,
            acme.run(async { waiting_for(waiting.clone()) }).await.await,
        ];
        for lookup in lookups {
            let error = lookup.expect_err("a lookup built for acme");
            assert!(error.to_string().contains("other work than"), "{error}");
        }

        // Built and awaited as another tenant or centrally, they find nothing.
        assert!(globex.run(async { find(id).await }).await?.is_none());
        assert!(find(id).await?.is_none());
        assert!(
            globex
                .run(async { waiting_for(waiting.clone()).await })
                .await?
                .is_none()
        );
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_workflow_run_with_no_owner_belongs_to_no_one() -> laravel::Result<()> {
    use tenancy::workflow::{find, token, waiting_for};
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("WORKFLOW_STORE", "database"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let id = acme.id.to_string();

        // As 0.18 tagged a tenant's run, and a run started with Laravel's own start, centrally.
        let tagged = acme
            .run(async {
                WaitForDecision
                    .start()
                    .attribute("tenant", "acme")
                    .attribute("tenant_id", id.clone())
                    .await
            })
            .await?;
        let untagged = WaitForDecision.start().await?;
        app.command("queue:work --stop-when-empty").await;

        let found = |run: laravel::Result<Option<laravel::workflow::RunInfo>>| {
            run.map(|run| run.map(|run| run.id()))
        };
        // Both are there, and waiting, as Laravel's own lookups show.
        let acmes = acme.run(async { token("decision") }).await;
        let centrals = tenancy::central(async { token("decision") }).await;
        assert_eq!(
            found(laravel::workflow::waiting_for(acmes.clone()).await)?,
            Some(tagged)
        );
        assert_eq!(
            found(laravel::workflow::waiting_for(centrals.clone()).await)?,
            Some(untagged)
        );

        for run in [tagged, untagged] {
            assert_eq!(found(acme.run(async { find(run).await }).await)?, None);
            assert_eq!(found(find(run).await)?, None);
        }
        assert_eq!(
            found(acme.run(async { waiting_for(acmes.clone()).await }).await)?,
            None
        );
        assert_eq!(found(waiting_for(centrals.clone()).await)?, None);
        assert_eq!(found(waiting_for(acmes.clone()).await)?, None);
        assert_eq!(
            found(
                acme.run(async { waiting_for(centrals.clone()).await })
                    .await
            )?,
            None
        );
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_workflow_that_relabels_itself_still_belongs_to_its_tenant() -> laravel::Result<()> {
    use tenancy::workflow::{find, start};
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("WORKFLOW_STORE", "database"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let id = acme.run(async { start(RelabelStep).await }).await?;
        app.command("queue:work --stop-when-empty").await;

        // The label now says globex, and the run is still acme's alone.
        let run = acme.run(async { find(id).await }).await?;
        let run = run.expect("acme's run");
        assert_eq!(
            run.attributes().get("tenant").map(String::as_str),
            Some("globex")
        );
        assert!(globex.run(async { find(id).await }).await?.is_none());
        assert_eq!(acme.run(names()).await?, ["step ran as acme"]);
        assert!(globex.run(names()).await?.is_empty());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_tenants_unique_workflow_key_never_holds_another_tenants_run() -> laravel::Result<()> {
    use laravel::workflow::Started;
    use tenancy::workflow::start;
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("WORKFLOW_STORE", "database"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let unique = || async { start(RecordStep).unique("report").await };

        let first = acme.run(unique()).await?;
        let other = globex.run(unique()).await?;
        let again = acme.run(unique()).await?;
        assert!(matches!(first, Started::New(_)), "{first:?}");
        assert!(matches!(other, Started::New(_)), "{other:?}");
        assert_ne!(first.id(), other.id());
        assert!(
            matches!(again, Started::Existing(id) if id == first.id()),
            "{again:?}"
        );
        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_job_whose_tenant_id_isnt_text_never_runs(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    // Both halves are there, but the primary key is a number, as no job the package dispatched
    // carries it.
    laravel::context::add_hidden("tenancy.tenant", "acme");
    laravel::context::add_hidden("tenancy.tenant_id", acme.id);
    let error = RecordTenant
        .dispatch()
        .await
        .expect_err("a damaged tenant id");
    assert!(
        format!("{error:#}").contains("without both its key"),
        "{error}"
    );
    assert!(names().await?.is_empty());
    assert!(acme.run(names()).await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn a_workflow_lookup_moved_to_another_tenant_while_it_reads_returns_an_error()
-> laravel::Result<()> {
    use tenancy::workflow::{find, start, token, waiting_for};

    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("DB_MAX_CONNECTIONS", "1"),
        ("WORKFLOW_STORE", "database"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let id = acme.run(async { start(WaitForDecision).await }).await?;
        app.command("queue:work --stop-when-empty").await;
        let waiting = acme.run(async { token("decision") }).await;

        globex
            .run(async {
                let (lookup, by_token) = acme
                    .run(async {
                        // Hold the store's only connection so even a fast lookup must wait.
                        let held = tenancy::central(async { laravel::db::begin().await }).await?;
                        let mut lookup = find(id).boxed();
                        let mut by_token = waiting_for(waiting).boxed();
                        assert!(futures_util::poll!(&mut lookup).is_pending());
                        assert!(futures_util::poll!(&mut by_token).is_pending());
                        held.rollback().await?;
                        Ok::<_, laravel::Error>((lookup, by_token))
                    })
                    .await?;

                // The next poll runs as globex, which must never receive acme's run.
                for error in [
                    lookup.await.expect_err("a lookup moved to globex"),
                    by_token.await.expect_err("a token lookup moved to globex"),
                ] {
                    assert!(error.to_string().contains("other work than"), "{error}");
                }
                Ok::<_, laravel::Error>(())
            })
            .await?;
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_central_workflow_start_or_lookup_cant_be_awaited_nowhere() -> laravel::Result<()> {
    use tenancy::workflow::{find, start, waiting_for};
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("WORKFLOW_STORE", "database"),
        ("TENANCY_STRICT", "true"),
    ]);
    app.scope(async || {
        app.command("migrate --database central --force")
            .await
            .assert_successful();
        let id = tenancy::central(async { start(WaitForDecision).await }).await?;

        // Built centrally, and awaited in strict mode's unscoped work, outside `central(..)`.
        let (pending, lookup, waiting) =
            tenancy::central(async { (start(WaitForDecision), find(id), waiting_for("decision")) })
                .await;
        let errors = [
            pending
                .await
                .map(drop)
                .expect_err("a start awaited nowhere"),
            lookup
                .await
                .map(drop)
                .expect_err("a lookup awaited nowhere"),
            waiting
                .await
                .map(drop)
                .expect_err("a lookup awaited nowhere"),
        ];
        for error in errors {
            assert!(
                error.to_string().contains("neither a tenant's nor central"),
                "{error}"
            );
        }
        let runs = tenancy::central(async { laravel::db::table("workflow_runs").count().await });
        assert_eq!(runs.await?, 1);

        // Awaited centrally, they work.
        assert!(tenancy::central(async { find(id).await }).await?.is_some());
        Ok(())
    })
    .await
}

/// Answers with text only its tenant may read, or fails with it.
#[derive(laravel::queue::Queueable)]
pub struct Answer {
    pub fail: bool,
}

#[laravel::workflow::workflow(name = "tests.answer")]
impl Answer {
    async fn handle(self, run: &laravel::workflow::Run) -> laravel::Result<String> {
        let fail = self.fail;
        run.step("answer", async move {
            if fail {
                return Err(laravel::workflow::fatal(laravel::Error::msg(
                    "acme's failure",
                )));
            }

            Ok("acme's answer".to_owned())
        })
        .await
    }
}

#[laravel::test]
async fn a_workflows_output_and_error_are_only_its_tenants() -> laravel::Result<()> {
    use tenancy::workflow::{find, start};
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("WORKFLOW_STORE", "database"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let answered = acme
            .run(async { start(Answer { fail: false }).await })
            .await?;
        let failed = acme
            .run(async { start(Answer { fail: true }).await })
            .await?;
        app.command("queue:work --stop-when-empty").await;

        // Acme reads its runs' output and error.
        let run = acme.run(async { find(answered).await }).await?;
        let output: Option<String> = run.expect("acme's answered run").output()?;
        assert_eq!(output.as_deref(), Some("acme's answer"));
        let run = acme.run(async { find(failed).await }).await?;
        let run = run.expect("acme's failed run");
        assert!(
            run.error()
                .is_some_and(|error| error.contains("acme's failure")),
            "{:?}",
            run.error()
        );

        // Neither globex nor central finds them, so neither reads them.
        for id in [answered, failed] {
            assert!(globex.run(async { find(id).await }).await?.is_none());
            assert!(tenancy::central(async { find(id).await }).await?.is_none());
        }
        Ok(())
    })
    .await
}

/// Overwrites its run's owner with `owner`, then answers.
#[derive(laravel::queue::Queueable)]
pub struct OverwriteOwner {
    pub owner: String,
}

#[laravel::workflow::workflow(name = "tests.overwrite-owner")]
impl OverwriteOwner {
    async fn handle(self, run: &laravel::workflow::Run) -> laravel::Result<String> {
        run.set_attribute("tenancy.owner", self.owner);

        Ok("acme's answer".to_owned())
    }
}

#[laravel::test]
async fn a_workflow_that_overwrites_its_owner_belongs_to_no_one() -> laravel::Result<()> {
    use tenancy::workflow::{find, start};
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("WORKFLOW_STORE", "database"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        // Acme's runs write the owner globex's runs would have, and central's.
        let as_globex = format!("tenant:globex:{}", globex.id);
        let to_globex = acme
            .run(async {
                start(OverwriteOwner {
                    owner: as_globex.clone(),
                })
                .await
            })
            .await?;
        let to_central = acme
            .run(async {
                start(OverwriteOwner {
                    owner: "central".to_owned(),
                })
                .await
            })
            .await?;
        app.command("queue:work --stop-when-empty").await;

        // The runs finished, and their owner was overwritten.
        for (id, owner) in [(to_globex, as_globex.as_str()), (to_central, "central")] {
            let run = laravel::workflow::find(id).await?.expect("the run exists");
            assert_eq!(
                run.attributes().get("tenancy.owner").map(String::as_str),
                Some(owner)
            );
        }

        // No one finds them now: not globex or central, which they name, and not acme.
        for id in [to_globex, to_central] {
            assert!(globex.run(async { find(id).await }).await?.is_none());
            assert!(tenancy::central(async { find(id).await }).await?.is_none());
            assert!(acme.run(async { find(id).await }).await?.is_none());
        }
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_workflow_start_moved_to_another_tenant_while_it_saves_returns_an_error()
-> laravel::Result<()> {
    use laravel::workflow::Started;
    use std::future::IntoFuture;
    use tenancy::workflow::start;

    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("DB_MAX_CONNECTIONS", "1"),
        ("WORKFLOW_STORE", "database"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        // Acme holds the unique key, so a second unique start would return acme's run.
        let held = acme
            .run(async { start(WaitForDecision).unique("decision").await })
            .await?;
        assert!(matches!(held, Started::New(_)), "{held:?}");

        globex
            .run(async {
                let (unique, plain) = acme
                    .run(async {
                        // Don't race the store. Hold its only connection during the first poll.
                        let connection =
                            tenancy::central(async { laravel::db::begin().await }).await?;
                        let mut unique = start(WaitForDecision).unique("decision").into_future();
                        let mut plain = start(RecordStep).into_future();
                        assert!(futures_util::poll!(&mut unique).is_pending());
                        assert!(futures_util::poll!(&mut plain).is_pending());
                        connection.rollback().await?;
                        Ok::<_, laravel::Error>((unique, plain))
                    })
                    .await?;

                // They finish as globex, which isn't given acme's run IDs.
                let error = unique.await.expect_err("a unique start moved to globex");
                assert!(error.to_string().contains("other work than"), "{error}");
                let error = plain.await.expect_err("a start moved to globex");
                assert!(error.to_string().contains("other work than"), "{error}");
                Ok::<_, laravel::Error>(())
            })
            .await?;
        Ok(())
    })
    .await
}

/// Waits for the token `name`, as [`tenancy::workflow::token`] makes it where the run started.
#[derive(laravel::queue::Queueable)]
pub struct WaitFor {
    pub name: String,
}

#[laravel::workflow::workflow(name = "tests.wait-for")]
impl WaitFor {
    async fn handle(self, run: &laravel::workflow::Run) -> laravel::Result<()> {
        let _approved: bool = run.wait_for(tenancy::workflow::token(&self.name)).await?;

        Ok(())
    }
}

#[laravel::test]
async fn central_workflow_keys_and_tokens_never_meet_a_tenants() -> laravel::Result<()> {
    use laravel::workflow::{Resumed, Started};
    use tenancy::workflow::{start, token, waiting_for};
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("WORKFLOW_STORE", "database"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        // Central names written as the text of acme's.
        let as_acme = |name: &str| format!("tenant:acme:{}:{name}", acme.id);

        // Central holds acme's `report` key, and waits for acme's `central-decision` token.
        let central = tenancy::central(async {
            start(WaitFor {
                name: as_acme("central-decision"),
            })
            .unique(as_acme("report"))
            .await
        })
        .await?;
        assert!(matches!(central, Started::New(_)), "{central:?}");
        // Acme holds its `own` key, and waits for its `decision` token.
        let own = acme
            .run(async {
                start(WaitFor {
                    name: "decision".to_owned(),
                })
                .unique("own")
                .await
            })
            .await?;
        assert!(matches!(own, Started::New(_)), "{own:?}");
        app.command("queue:work --stop-when-empty").await;

        // Neither one's key returns the other's run.
        let started = acme
            .run(async { start(RecordStep).unique("report").await })
            .await?;
        assert!(matches!(started, Started::New(_)), "{started:?}");
        let started =
            tenancy::central(async { start(RecordStep).unique(as_acme("own")).await }).await?;
        assert!(matches!(started, Started::New(_)), "{started:?}");

        // Each run waits where its owner looks for it.
        let id = |run: laravel::Result<Option<laravel::workflow::RunInfo>>| {
            run.map(|run| run.map(|run| run.id()))
        };
        let centrals = tenancy::central(async { token(as_acme("central-decision")) }).await;
        let acmes = acme.run(async { token("decision") }).await;
        assert_eq!(
            id(tenancy::central(async { waiting_for(centrals.clone()).await }).await)?,
            Some(central.id())
        );
        assert_eq!(
            id(acme.run(async { waiting_for(acmes.clone()).await }).await)?,
            Some(own.id())
        );

        // Neither one's resume reaches the other's run.
        let resumed = acme
            .run(async { laravel::workflow::resume(token("central-decision"), true).await })
            .await?;
        assert_eq!(resumed, Resumed::NotFound);
        let resumed = tenancy::central(async {
            laravel::workflow::resume(token(as_acme("decision")), true).await
        })
        .await?;
        assert_eq!(resumed, Resumed::NotFound);

        // Each one's own resume does.
        let resumed = acme
            .run(async { laravel::workflow::resume(token("decision"), true).await })
            .await?;
        assert_eq!(resumed, Resumed::Delivered);
        let resumed = tenancy::central(async {
            laravel::workflow::resume(token(as_acme("central-decision")), true).await
        })
        .await?;
        assert_eq!(resumed, Resumed::Delivered);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn central_and_tenant_claims_on_the_same_text_each_keep_their_own_values()
-> laravel::Result<()> {
    use laravel::workflow::{Resumed, Started, Status};
    use tenancy::workflow::{find, start, token, waiting_for};
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("WORKFLOW_STORE", "database"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let as_acme = format!("tenant:acme:{}:claimed", acme.id);

        // Central claims the text of acme's token, and acme claims its own, both from the start.
        let central = tenancy::central(async {
            start(WaitFor {
                name: as_acme.clone(),
            })
            .claim(&as_acme)
            .unique("central-claim")
            .await
        })
        .await?;
        assert!(matches!(central, Started::New(_)), "{central:?}");
        let own = acme
            .run(async {
                start(WaitFor {
                    name: "claimed".to_owned(),
                })
                .claim("claimed")
                .unique("acme-claim")
                .await
            })
            .await?;
        assert!(matches!(own, Started::New(_)), "{own:?}");

        // Acme resumes its token before either run reaches its wait: the value is kept for acme's.
        let resumed = acme
            .run(async { laravel::workflow::resume(token("claimed"), true).await })
            .await?;
        assert_eq!(resumed, Resumed::Delivered);
        app.command("queue:work --stop-when-empty").await;

        // Acme's run took it and finished. Central's still waits for its own.
        let run = acme.run(async { find(own.id()).await }).await?;
        assert_eq!(run.map(|run| run.status()), Some(Status::Completed));
        let centrals = tenancy::central(async { token(&as_acme) }).await;
        let waiting = tenancy::central(async { waiting_for(centrals).await }).await?;
        assert_eq!(waiting.map(|run| run.id()), Some(central.id()));
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_unique_key_held_by_a_run_from_before_0_19_returns_no_run() -> laravel::Result<()> {
    use laravel::workflow::Started;
    use tenancy::workflow::start;
    let app = common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("WORKFLOW_STORE", "database"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        // As 0.18 started a central run with a key that's the text of acme's: no owner, and not
        // finished.
        let legacy = WaitForDecision
            .start()
            .unique(format!("tenant:acme:{}:report", acme.id))
            .await?;
        assert!(matches!(legacy, Started::New(_)), "{legacy:?}");

        // Acme's own key is refused, rather than handed the run.
        let error = acme
            .run(async { start(RecordStep).unique("report").await })
            .await
            .expect_err("acme was handed a run that isn't its own");
        assert!(error.to_string().contains("isn't this tenant's"), "{error}");

        // Its own unfinished run is still returned to it.
        let first = acme
            .run(async { start(WaitForDecision).unique("mine").await })
            .await?;
        let again = acme
            .run(async { start(WaitForDecision).unique("mine").await })
            .await?;
        assert_eq!(again, Started::Existing(first.id()));
        Ok(())
    })
    .await
}

/// Records which tenant it ran as, and on which attempt, waiting while its tenant is down.
#[derive(Queueable)]
pub struct WaitOut;

#[job(tries = 3)]
impl WaitOut {
    fn middleware(&self) -> impl laravel::queue::IntoMiddleware {
        TenantAware.wait_for_maintenance()
    }

    async fn handle(self, attempt: &laravel::queue::Attempt) -> laravel::Result<()> {
        let name = tenancy::key().unwrap_or_else(|| "central".to_owned());
        create!(Project {
            name: format!("waited as {name} on {}", attempt.number())
        })
        .await
        .map(drop)
    }
}

/// As [`WaitOut`], with one try.
#[derive(Queueable)]
pub struct WaitOnce;

#[job(tries = 1)]
impl WaitOnce {
    fn middleware(&self) -> impl laravel::queue::IntoMiddleware {
        TenantAware.wait_for_maintenance()
    }

    async fn handle(self) -> laravel::Result<()> {
        create!(Project {
            name: "waited once"
        })
        .await
        .map(drop)
    }
}

fn on_the_database_queue() -> Application {
    common::configure_with([("QUEUE_CONNECTION", "database")])
}

async fn work(app: &Application) {
    app.command("queue:work --stop-when-empty").await;
}

/// The queued jobs, as their payload and when they may run.
async fn waiting() -> laravel::Result<Vec<(String, laravel::time::Timestamp)>> {
    tenancy::central(async {
        laravel::db::table("jobs")
            .select(["payload", "available_at"])
            .get::<(String, laravel::time::Timestamp)>()
            .await
    })
    .await
}

/// Makes every queued job due now, as the minute a job waits would.
async fn a_minute_passes() -> laravel::Result<()> {
    tenancy::central(async {
        laravel::db::table("jobs")
            .update(laravel::db::values! { available_at: laravel::now() })
            .await
    })
    .await
    .map(drop)
}

async fn failed_errors() -> laravel::Result<Vec<String>> {
    tenancy::central(async {
        laravel::db::table("failed_jobs")
            .pluck::<String>("error")
            .await
    })
    .await
}

#[laravel::test(app = on_the_database_queue)]
async fn maintenance_releases_a_waiting_job_without_advancing_its_chain(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    app.command("tenants:down --tenant acme")
        .await
        .assert_successful();
    acme.run(async {
        laravel::queue::chain((WaitOut, RecordTenant))
            .await
            .map(drop)
    })
    .await?;

    work(&app).await;

    // Put back for a minute, and the job after it in the chain wasn't dispatched.
    assert!(acme.run(names()).await?.is_empty());
    let [(payload, available_at)] = waiting().await?.try_into().expect("one job waiting");
    assert!(payload.contains("WaitOut"), "{payload}");
    let wait = available_at.as_second() - laravel::now().timestamp().as_second();
    assert!((50..=60).contains(&wait), "{wait}");

    app.command("tenants:up --tenant acme")
        .await
        .assert_successful();
    a_minute_passes().await?;
    work(&app).await;

    assert_eq!(
        acme.run(names()).await?,
        ["waited as acme on 2", "ran as acme"]
    );
    assert!(waiting().await?.is_empty());

    Ok(())
}

#[laravel::test]
async fn a_refused_waiting_job_is_not_warned_about_as_central() -> laravel::Result<()> {
    let warnings = Warnings::default();
    let _listening = tracing::subscriber::set_default(warnings.clone());
    let app = on_the_database_queue();

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        acme.run(async { WaitOnce.dispatch().await.map(drop) })
            .await?;
        // Deleted before its job runs, so the middleware refuses the job.
        acme.drop_database().await?;
        tenancy::central(async {
            common::Tenant::query()
                .filter(common::Tenant::id.eq(acme.id))
                .delete()
                .await
        })
        .await?;
        work(&app).await;

        assert_eq!(failed_errors().await?.len(), 1);
        assert!(run_centrally(&warnings).is_empty());

        Ok(())
    })
    .await
}

#[laravel::test(app = on_the_database_queue)]
async fn a_released_job_cannot_resume_as_a_successor(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let first = tenant("acme").await?;
    app.command("tenants:down --tenant acme")
        .await
        .assert_successful();
    first
        .run(async { WaitOut.dispatch().await.map(drop) })
        .await?;
    work(&app).await;
    assert_eq!(waiting().await?.len(), 1);

    // Deleted while its job waits, and its key given to another tenant.
    first.drop_database().await?;
    tenancy::central(async {
        common::Tenant::query()
            .filter(common::Tenant::id.eq(first.id))
            .delete()
            .await
    })
    .await?;
    let second = tenant("acme").await?;
    a_minute_passes().await?;
    work(&app).await;

    assert!(second.run(names()).await?.is_empty());
    let errors = failed_errors().await?;
    assert!(
        errors
            .iter()
            .any(|error| error.contains("another tenant has its key now")),
        "{errors:?}"
    );

    Ok(())
}

#[laravel::test(app = on_the_database_queue)]
async fn a_repair_job_still_runs_during_maintenance(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    app.command("tenants:down --tenant acme")
        .await
        .assert_successful();

    // Plain `TenantAware` runs while the tenant is down, and a central job that waits for
    // maintenance has no tenant to wait for.
    acme.run(async { RecordTenant.dispatch().await.map(drop) })
        .await?;
    tenancy::central(async { WaitOut.dispatch().await.map(drop) }).await?;
    work(&app).await;

    assert_eq!(acme.run(names()).await?, ["ran as acme"]);
    assert_eq!(tenancy::central(names()).await?, ["waited as central on 1"]);

    Ok(())
}

#[laravel::test]
async fn wait_for_maintenance_behaves_like_tenant_aware_without_maintenance_mode()
-> laravel::Result<()> {
    let app = common::create_from(
        common::configure_providing(
            tenancy::TenancyServiceProvider::<common::Tenant>::new()
                .migrations(common::test_tenant_migrations()),
        )
        .with_envs([("QUEUE_CONNECTION", "database")]),
    );
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        // Down by the model's own reckoning, which counts for nothing without maintenance mode.
        let acme = create!(common::Tenant {
            slug: "acme",
            name: "Down"
        })
        .await?;
        acme.create_database().await?;

        acme.run(async {
            WaitOut.dispatch().await?;
            RecordTenant.dispatch().await.map(drop)
        })
        .await?;
        work(&app).await;

        let mut ran = acme.run(names()).await?;
        ran.sort();
        assert_eq!(ran, ["ran as acme", "waited as acme on 1"]);
        assert!(waiting().await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test(app = on_the_database_queue)]
async fn an_exhausted_wait_fails_without_running_the_handler(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    app.command("tenants:down --tenant acme")
        .await
        .assert_successful();
    acme.run(async { WaitOnce.dispatch().await.map(drop) })
        .await?;

    work(&app).await;
    a_minute_passes().await?;
    work(&app).await;

    assert!(acme.run(names()).await?.is_empty());
    assert!(waiting().await?.is_empty());
    assert_eq!(failed_errors().await?.len(), 1);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_sync_job_cannot_silently_disappear_during_maintenance(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    app.command("tenants:down --tenant acme")
        .await
        .assert_successful();

    let error = acme
        .run(async { WaitOut.dispatch().await.map(drop) })
        .await
        .expect_err("the sync connection can't put it back");
    assert!(
        format!("{error:#}").contains("is down for maintenance"),
        "{error:#}"
    );
    assert!(acme.run(names()).await?.is_empty());

    Ok(())
}

fn short_of_room() -> Application {
    common::configure_with([
        ("QUEUE_CONNECTION", "database"),
        ("TENANCY_MAX_OPEN_TENANTS", "1"),
        ("TENANCY_OPEN_TENANT_WAIT", "30"),
    ])
}

#[laravel::test(app = short_of_room)]
async fn a_job_whose_tenant_goes_down_while_it_waits_for_room_waits_too(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    acme.run(async { WaitOut.dispatch().await.map(drop) })
        .await?;

    // Globex holds the only pool while the job waits for room, and acme goes down before the
    // pool comes free.
    let (held, holding) = tokio::sync::oneshot::channel();
    let busy = {
        let acme_id = acme.id;
        laravel::task::spawn(async move {
            globex
                .run(async move {
                    let _ = held.send(());
                    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                    tenancy::central(async {
                        common::Tenant::query()
                            .filter(common::Tenant::id.eq(acme_id))
                            .update()
                            .name("Down")
                            .await
                    })
                    .await?;
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    Ok::<_, laravel::Error>(())
                })
                .await
        })
    };
    holding.await.expect("globex is at work");
    work(&app).await;
    busy.await.expect("no panic")?;

    // Put back to wait, not run.
    let [(payload, _)] = waiting().await?.try_into().expect("one job waiting");
    assert!(payload.contains("WaitOut"), "{payload}");
    assert!(failed_errors().await?.is_empty());
    assert!(acme.run(names()).await?.is_empty());

    Ok(())
}

#[derive(Queueable)]
struct RecordLocale;

#[job(unique)]
impl RecordLocale {
    fn unique_id(&self) -> String {
        tenancy::cache::key("report")
    }
    fn middleware(&self) -> TenantAware {
        TenantAware
    }
    async fn handle(self) -> laravel::Result<()> {
        create!(Project {
            name: format!("{}:{}", tenancy::key().expect("tenant"), lang::locale())
        })
        .await?;
        Ok(())
    }
}

#[laravel::test]
async fn a_worker_keeps_the_dispatching_language_and_unique_lock_per_tenant() -> laravel::Result<()>
{
    let app = common::configure_with([("QUEUE_CONNECTION", "database"), ("CACHE_STORE", "memory")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        lang::set_locale("en");
        let dispatch = |locale: &'static str| async move {
            assert_eq!(lang::locale(), "en");
            lang::set_locale(locale);
            tokio::task::yield_now().await;
            tenancy::central(async {
                assert_eq!(lang::locale(), locale);
                assert_eq!(tenancy::key(), None);
                lang::set_locale("de");
            })
            .await;
            assert_eq!(lang::locale(), locale);
            assert!(RecordLocale.dispatch().await?.is_some());
            assert!(RecordLocale.dispatch().await?.is_none());
            Ok::<_, laravel::Error>(())
        };
        let (a, b) = tokio::join!(acme.run(dispatch("fr")), globex.run(dispatch("es")));
        a?;
        b?;
        assert_eq!(lang::locale(), "en");
        app.command("queue:work --stop-when-empty")
            .await
            .assert_successful();
        assert_eq!(acme.run(common::names()).await?, ["acme:fr"]);
        assert_eq!(globex.run(common::names()).await?, ["globex:es"]);
        assert!(common::names().await?.is_empty());
        assert_eq!(lang::locale(), "en");
        Ok(())
    })
    .await
}

#[derive(Queueable)]
struct OnlyTenant;

#[job(tries = 3)]
impl OnlyTenant {
    fn middleware(&self) -> impl laravel::queue::IntoMiddleware {
        TenantAware.required().wait_for_maintenance()
    }

    async fn handle(self) -> laravel::Result<()> {
        create!(Project {
            name: tenancy::id().unwrap_or_default()
        })
        .await?;
        Ok(())
    }
}

#[laravel::test]
async fn a_required_job_never_handles_central_work_and_the_next_job_keeps_its_tenant()
-> laravel::Result<()> {
    for connection in ["database", "sync"] {
        let app = common::configure_with([("QUEUE_CONNECTION", connection)]);
        app.scope(async || {
            app.command("migrate --force").await.assert_successful();
            let acme = tenant("acme").await?;
            let _ = OnlyTenant.dispatch().await;
            assert!(
                tenancy::queue::require_tenant(async { Ok(()) })
                    .await
                    .is_err()
            );
            acme.run(async { OnlyTenant.dispatch().await }).await?;
            if connection == "database" {
                app.command("queue:work --stop-when-empty").await;
                assert_eq!(laravel::db::table("failed_jobs").count().await?, 1);
            }
            assert!(names().await?.is_empty());
            assert_eq!(acme.run(names()).await?, [acme.id.to_string()]);
            Ok::<_, laravel::Error>(())
        })
        .await?;
    }
    Ok(())
}

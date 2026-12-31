//! Applications that enable Laravel's optional AI feature.

mod common;

use laravel::ai::{self, Agent};
use laravel::db;
use laravel::http::client;
use laravel::time::ToSpan;
use tenancy::testing::prelude::*;

laravel::db::migrations!(fn conversations = "tests/database/ai");

#[ai::agent(instructions = "Answer a question about the user's projects.")]
struct Assistant;

#[laravel::test]
async fn a_user_cannot_resume_or_prune_another_tenants_conversation() -> laravel::Result<()> {
    let provider = common::bare_provider().migrations(conversations());
    let app = common::create_from(common::configure_providing(provider));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = common::tenant("acme").await?;
        let globex = common::tenant("globex").await?;
        let _fake = Assistant::fake()
            .reply("Rocket")
            .reply("Reactor")
            .reply("Reactor")
            .prevent_stray_prompts();

        let start = async || {
            let turn = Assistant
                .for_user(("users", 1))
                .prompt("My project?")
                .await?;
            Ok::<_, laravel::Error>(turn.conversation_id.expect("a saved conversation"))
        };
        let first = acme.run(start()).await?;
        let second = globex.run(start()).await?;
        let resume = async |id: &str| {
            Assistant
                .for_user(("users", 1))
                .resume(id)
                .prompt("Which one?")
                .await
        };
        let refused = globex
            .run(resume(&first))
            .await
            .expect_err("same user ID at a different tenant");
        assert_eq!(refused.status().as_u16(), 404);

        let counts = async || {
            Ok::<_, laravel::Error>((
                db::table("agent_conversations").count().await?,
                db::table("agent_conversation_messages").count().await?,
            ))
        };
        assert_eq!(acme.run(counts()).await?, (1, 2));
        assert_eq!(globex.run(counts()).await?, (1, 2));
        app.travel(31.days());
        assert_eq!(acme.run(ai::prune_conversations(30.days())).await?, 1);
        assert_eq!(acme.run(counts()).await?, (0, 0));
        assert_eq!(globex.run(counts()).await?, (1, 2));
        assert_eq!(globex.run(resume(&second)).await?.output, "Reactor");
        assert_eq!(globex.run(counts()).await?, (1, 4));
        Ok(())
    })
    .await
}

#[laravel::test]
async fn identical_embedding_requests_hit_only_the_callers_tenant_cache() -> laravel::Result<()> {
    let app = common::configure_with([
        ("CACHE_STORE", "memory"),
        ("AI_EMBEDDINGS_CACHE_STORE", "tenant-database"),
        ("AI_EMBEDDINGS_PROVIDER", "openai"),
        ("OPENAI_API_KEY", "test"),
        ("OPENAI_BASE_URL", "https://embeddings.test/v1"),
    ]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = common::tenant("acme").await?;
        let globex = common::tenant("globex").await?;
        // Fake only HTTP. The framework's embeddings fake supplies a cache of its own.
        let calls = client::fake()
            .with(
                "embeddings.test/v1/embeddings",
                serde_json::json!({
                    "data": [{"index": 0, "embedding": [0.2, 0.8]}],
                    "usage": {"prompt_tokens": 1, "total_tokens": 1}
                }),
            )
            .prevent_stray_requests();
        let cached = async || {
            Ok::<_, laravel::Error>(ai::embed("Project").dimensions(2).cache().await?.cached)
        };
        assert!(!acme.run(cached()).await?);
        assert!(!globex.run(cached()).await?);
        assert!(acme.run(cached()).await?);
        assert!(globex.run(cached()).await?);
        calls.assert_sent_count(2);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn resuming_a_conversation_reads_only_that_tenants_attachment() -> laravel::Result<()> {
    let provider = common::bare_provider().migrations(conversations());
    let app = common::create_from(
        common::configure_providing(provider)
            .with_env("AI_PROVIDER", "openai")
            .with_env("OPENAI_API_KEY", "test")
            .with_env("OPENAI_BASE_URL", "https://assistant.test/v1"),
    );
    app.scope(async || {
        let _disk = laravel::storage::manager().fake("local")?;
        let calls = client::fake()
            .with(
                "assistant.test/v1/responses",
                serde_json::json!({
                    "output": [{"type": "message", "role": "assistant",
                        "content": [{"type": "output_text", "text": "Received"}]}]
                }),
            )
            .prevent_stray_requests();
        app.command("migrate --force").await.assert_successful();
        let acme = common::tenant("acme").await?;
        let globex = common::tenant("globex").await?;
        let start = async || {
            let path = tenancy::storage::path("invoice.pdf");
            laravel::storage::put(&path, "Draft").await?;
            let turn = Assistant
                .for_user(("users", 1))
                .prompt("Read this invoice")
                .attach(ai::Attachment::from_storage(path))
                .await?;
            Ok::<_, laravel::Error>(turn.conversation_id.expect("a saved conversation"))
        };
        let first = acme.run(start()).await?;
        let second = globex.run(start()).await?;
        // Replace both drafts before either resume so a saved copy or shared path fails.
        for (tenant, issuer) in [(&acme, "Acme"), (&globex, "Globex")] {
            tenant
                .run(async {
                    laravel::storage::put(&tenancy::storage::path("invoice.pdf"), issuer).await
                })
                .await?;
        }
        for (tenant, id) in [(&acme, first), (&globex, second)] {
            tenant
                .run(async {
                    Assistant
                        .for_user(("users", 1))
                        .resume(&id)
                        .prompt("Who issued it?")
                        .await
                })
                .await?;
        }
        calls.assert_sent_count(4);
        // The HTTP provider receives the file contents as base64 on each turn.
        let sent = calls.sent();
        for (request, own, other) in [
            (&sent[2], "QWNtZQ==", "R2xvYmV4"),
            (&sent[3], "R2xvYmV4", "QWNtZQ=="),
        ] {
            let body = request.data().to_string();
            assert!(body.contains(own));
            assert!(!body.contains(other));
        }
        Ok(())
    })
    .await
}

#[laravel::test]
async fn concurrent_streams_keep_their_context() -> laravel::Result<()> {
    let provider = common::bare_provider().migrations(conversations());
    let app = common::create_from(common::configure_providing(provider));
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let a = common::tenant("acme").await?;
        let b = common::tenant("globex").await?;
        let _fake = Assistant::fake()
            .reply("OK")
            .reply("OK")
            .prevent_stray_prompts();
        let run = |key: &'static str| async move {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let r = Assistant
                .for_user(("users", 1))
                .prompt("Test")
                .on_start(move |_, _, _| {
                    let tx = tx.clone();
                    async move {
                        tx.send(tenancy::key()).unwrap();
                    }
                })
                .stream()
                .on_finish(move |_| async move {
                    assert_eq!(tenancy::key().as_deref(), Some(key));
                    Ok(())
                })
                .finish()
                .await?;
            assert_eq!(rx.try_recv().unwrap().as_deref(), Some(key));
            assert!(r.conversation_id.is_some());
            Ok::<_, laravel::Error>(())
        };
        let (a1, b1) = tokio::join!(a.run(run("acme")), b.run(run("globex")));
        a1?;
        b1?;
        for t in [a, b] {
            assert_eq!(
                t.run(async { db::table("agent_conversations").count().await })
                    .await?,
                1
            );
            assert_eq!(
                t.run(async { db::table("agent_conversation_messages").count().await })
                    .await?,
                2
            );
        }
        Ok(())
    })
    .await
}

#[laravel::test(app = common::create)]
async fn aborting_a_stream_uses_the_context_where_it_is_dropped(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let a = common::tenant("acme").await?;
    let _fake = Assistant::fake()
        .reply("OK")
        .reply("OK")
        .prevent_stray_prompts();
    for inside in [true, false] {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let start = async {
            Assistant.prompt("Test").stream().on_abort(move || {
                tx.send(tenancy::key()).unwrap();
            })
        };
        if inside {
            a.run(async { drop(start.await) }).await;
        } else {
            drop(a.run(start).await);
        }
        let result = rx.await.unwrap();
        assert_eq!(result.as_deref(), inside.then_some("acme"));
    }
    Ok(())
}

#[ai::agent(instructions = "Check project names.", tools = [read_names])]
struct Reader {
    seen: tokio::sync::mpsc::UnboundedSender<(Option<String>, Vec<String>)>,
}
/// List the projects.
#[ai::tool]
async fn read_names(agent: &Reader) -> laravel::Result<String> {
    agent
        .seen
        .send((tenancy::key(), common::names().await?))
        .unwrap();
    Ok("ok".into())
}

#[laravel::test(app = common::create)]
async fn tool_reads_a_tenants_records(app: Application) -> laravel::Result<()> {
    use common::Project;
    use laravel::model::create;
    app.command("migrate --force").await.assert_successful();
    create!(Project { name: "central" }).await?;
    for key in ["acme", "globex"] {
        let t = common::tenant(key).await?;
        let fake = Reader::fake()
            .script([
                ai::Reply::call("read_names", serde_json::json!({})),
                ai::Reply::text("ok"),
            ])
            .prevent_stray_prompts();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        t.run(async {
            create!(Project { name: key }).await?;
            Reader { seen: tx }.prompt("List").stream().finish().await?;
            Ok::<_, laravel::Error>(())
        })
        .await?;
        fake.assert_tool_called("read_names");
        assert_eq!(
            rx.try_recv().unwrap(),
            (Some(key.to_owned()), vec![key.to_owned()])
        );
    }
    Ok(())
}

async fn streamed_reply() -> impl laravel::http::IntoResponse {
    let owner = tenancy::key().expect("identified");
    Assistant
        .prompt("Test")
        .stream()
        .on_finish(move |_| async move {
            assert_eq!(tenancy::key().as_deref(), Some(owner.as_str()));
            let names = common::names().await?;
            assert_eq!(names, vec![owner]);
            FINISHED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })
}

static FINISHED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
fn stream_app() -> Application {
    common::create_from(common::configure().with_routing(|routing, _| {
        routing.web(|route: &mut laravel::routing::Router| {
            route
                .get("/chat", streamed_reply)
                .middleware(tenancy::http::RequireTenant);
        });
    }))
}

#[laravel::test(app = stream_app)]
async fn streamed_http_replies_keep_the_tenant_until_finished(
    app: Application,
) -> laravel::Result<()> {
    use common::Project;
    use laravel::model::create;
    app.command("migrate --force").await.assert_successful();
    create!(Project { name: "central" }).await?;
    let a = common::tenant("acme").await?;
    let b = common::tenant("globex").await?;
    a.run(async { create!(Project { name: "acme" }).await })
        .await?;
    b.run(async { create!(Project { name: "globex" }).await })
        .await?;
    let _fake = Assistant::fake()
        .reply("hello")
        .reply("hello")
        .prevent_stray_prompts();
    let ((), ()) = tokio::join!(
        async {
            app.get("/chat")
                .for_tenant(&a)
                .await
                .assert_ok()
                .assert_see("hello");
        },
        async {
            app.get("/chat")
                .for_tenant(&b)
                .await
                .assert_ok()
                .assert_see("hello");
        }
    );
    assert_eq!(FINISHED.load(std::sync::atomic::Ordering::SeqCst), 2);
    Ok(())
}

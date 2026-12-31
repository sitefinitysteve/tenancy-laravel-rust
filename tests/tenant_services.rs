mod common;

use common::tenant;
use tenancy::mail::{Identity, message};
use tenancy::storage::disk;
use tenancy::testing::prelude::*;

#[laravel::test(app = common::create)]
async fn mail_uses_only_the_approved_identity_of_the_sending_tenant(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let a = tenant("acme").await?;
    let b = tenant("globex").await?;
    assert!(message(|_, _| true).await.is_err());
    assert!(a.run(async { message(|_, _| true).await }).await.is_err());
    for t in [&a, &b] {
        t.settings()
            .put(
                "mail.identity",
                Identity {
                    from: laravel::mail::Address::new(format!("{}@example.org", t.slug)),
                    reply_to: Some(laravel::mail::Address::new(format!(
                        "help-{}@example.org",
                        t.slug
                    ))),
                },
            )
            .await?;
    }
    let render = |t: &common::Tenant| {
        let id = t.id.to_string();
        let slug = t.slug.clone();
        async move {
            let mail = message(|owner, identity| {
                owner == id
                    && identity.from.email() == format!("{slug}@example.org")
                    && identity
                        .reply_to
                        .as_ref()
                        .is_some_and(|reply| reply.email() == format!("help-{slug}@example.org"))
            })
            .await?;
            laravel::mail::render(mail.to("buyer@example.org").subject("Invoice").text("Paid"))
        }
    };
    let (first, second) = tokio::join!(a.run(render(&a)), b.run(render(&b)));
    let first = first?;
    assert_eq!(first.from().email(), "acme@example.org");
    assert_eq!(first.reply_to()[0].email(), "help-acme@example.org");
    assert_eq!(second?.from().email(), "globex@example.org");
    assert!(a.run(async { message(|_, _| false).await }).await.is_err());
    // Construct in A but poll for the first time in B.
    let carried = a
        .run(futures_util::future::lazy(|_| message(|_, _| true)))
        .await;
    assert!(b.run(carried).await.is_err());
    Ok(())
}

#[laravel::test(app = common::create)]
async fn disks_keep_names_lists_and_operations_in_the_original_scope(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let _private = laravel::storage::fake("local")?;
    let _public = laravel::storage::fake("public")?;
    let a = tenant("acme").await?;
    let b = tenant("globex").await?;
    assert!(disk("local").is_err());
    let write = |value: &'static str| async move {
        let files = disk("local")?;
        files.put("invoice", value).await?;
        assert_eq!(files.get("invoice").await?, value);
        assert_eq!(files.files("").await?, ["invoice"]);
        Ok::<_, laravel::Error>(())
    };
    let (first, second) = tokio::join!(a.run(write("A")), b.run(write("B")));
    first?;
    second?;
    a.run(async {
        let files = disk("local")?;
        assert!(files.url("invoice").await.is_err());
        let public = disk("public")?;
        public.put("invoice", "A").await?;
        let link = public.url("invoice").await?;
        assert!(link.ends_with(&tenancy::storage::path("invoice")), "{link}");
        files.copy("invoice", "copies/one").await?;
        assert_eq!(files.files("copies").await?, ["copies/one"]);
        for path in [
            "/root",
            "..",
            "../invoice",
            "a//b",
            "a\\b",
            "./x",
            "a/../b",
            "a/.laravel-storage-test",
        ] {
            assert!(files.copy("invoice", path).await.is_err());
            assert!(files.get(path).await.is_err());
        }
        let mut pending = Box::pin(files.write_stream(
            "cancelled",
            futures_util::stream::pending::<laravel::Result<laravel::storage::Bytes>>(),
        ));
        assert!(futures_util::poll!(&mut pending).is_pending());
        b.run(async {
            assert!(pending.as_mut().await.is_err());
            assert!(files.get("invoice").await.is_err());
            assert!(files.delete("invoice").await.is_err());
            assert!(public.url("invoice").await.is_err());
            assert!(files.files("").await.is_err());
            assert_eq!(disk("local")?.get("invoice").await?, "B");
            Ok::<_, laravel::Error>(())
        })
        .await?;
        drop(pending);
        assert!(!files.exists("cancelled").await?);
        files.delete("invoice").await?;
        assert!(!files.exists("invoice").await?);
        Ok::<_, laravel::Error>(())
    })
    .await?;
    b.run(async {
        let files = disk("local")?;
        assert_eq!(files.get("invoice").await?, "B");
        assert!(!files.exists("copies/one").await?);
        Ok(())
    })
    .await
}

fn public_app() -> Application {
    common::create_from(
        common::configure_providing(common::provider().public_slugs("sites"))
            .with_env("TENANCY_CENTRAL_DOMAINS", "example.com")
            .with_env("TENANCY_HEADER", "X-Tenant")
            .with_env("TENANCY_ORIGIN", "true")
            .with_env("TENANCY_LOOKUP_CACHE", "60"),
    )
}

#[laravel::test(app = public_app)]
async fn changing_a_public_slug_preserves_the_internal_owner_and_retires_old_links(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let a = tenant("acme").await?;
    let b = tenant("globex").await?;
    for name in ["", "two.words", "-bad", "CAPS", "a_b", "end-"] {
        assert!(a.set_public_slug(name).await.is_err());
    }
    assert!(
        a.run(async { b.set_public_slug("bad").await })
            .await
            .is_err()
    );
    a.set_public_slug("north").await?;
    a.set_public_slug("north").await?;
    let link = a.public_url("/whoami").await?;
    assert!(link.contains("north.sites.example.com/whoami"), "{link}");
    app.get("/whoami")
        .header("host", "north.sites.example.com")
        .await
        .assert_ok()
        .assert_see("acme");
    b.set_public_slug("south").await?;
    assert!(a.set_public_slug("south").await.is_err());
    assert_eq!(a.public_url("/whoami").await?, link);
    a.set_public_slug("west").await?;
    assert!(b.set_public_slug("north").await.is_err());
    app.get("/whoami")
        .header("host", "north.sites.example.com")
        .await
        .assert_not_found();
    app.get("/whoami")
        .header("host", "south.sites.example.com")
        .await
        .assert_ok()
        .assert_see("globex");
    app.get("/whoami")
        .header("host", "west.sites.example.com")
        .await
        .assert_ok()
        .assert_see("acme");
    app.get("/whoami")
        .header("host", "acme.example.com")
        .await
        .assert_ok()
        .assert_see("acme");
    app.get("/whoami")
        .header("host", "acme.test")
        .await
        .assert_ok()
        .assert_see("acme");
    a.drop_database().await?;
    a.delete().await?;
    let next = tenant("acme").await?;
    app.get("/whoami")
        .header("host", "west.sites.example.com")
        .await
        .assert_not_found();
    assert!(next.set_public_slug("west").await.is_err());
    Ok(())
}

#[laravel::test(app = public_app)]
async fn only_one_tenant_can_claim_an_address_even_when_they_apply_together(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let a = tenant("acme").await?;
    let b = tenant("globex").await?;
    let (one, two) = tokio::join!(a.set_public_slug("shared"), b.set_public_slug("shared"));
    assert_ne!(one.is_ok(), two.is_ok());
    let winner = if one.is_ok() { "acme" } else { "globex" };
    app.get("/whoami")
        .header("host", "shared.sites.example.com")
        .await
        .assert_ok()
        .assert_see(winner);
    Ok(())
}

#[derive(laravel::queue::Queueable)]
struct PrepareMail;

#[laravel::queue::job]
impl PrepareMail {
    fn middleware(&self) -> tenancy::queue::TenantAware {
        tenancy::queue::TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let mail = message(|_, id| {
            matches!(
                id.from.email(),
                "a@example.org" | "b@example.org" | "new@example.org"
            ) && id.reply_to.is_none()
        })
        .await?;
        let rendered =
            laravel::mail::render(mail.to("buyer@example.org").subject("Invoice").text("Paid"))?;
        laravel::model::create!(common::Project {
            name: rendered.from().email()
        })
        .await?;
        Ok(())
    }
}

#[laravel::test]
async fn queued_mail_rechecks_the_sender_and_never_runs_for_a_replacement() -> laravel::Result<()> {
    let app = common::configure_with([("QUEUE_CONNECTION", "database")]);
    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let a = tenant("acme").await?;
        let b = tenant("globex").await?;
        let identity = |email: &str| Identity {
            from: laravel::mail::Address::new(email),
            reply_to: None,
        };
        a.settings()
            .put("mail.identity", identity("a@example.org"))
            .await?;
        b.settings()
            .put("mail.identity", identity("b@example.org"))
            .await?;
        let dispatch = || async { PrepareMail.dispatch().await.map(drop) };
        let (one, two) = tokio::join!(a.run(dispatch()), b.run(dispatch()));
        one?;
        two?;
        a.settings()
            .put("mail.identity", identity("new@example.org"))
            .await?;
        app.command("queue:work --stop-when-empty").await;
        assert_eq!(a.run(common::names()).await?, ["new@example.org"]);
        assert_eq!(b.run(common::names()).await?, ["b@example.org"]);
        a.run(dispatch()).await?;
        a.drop_database().await?;
        a.delete().await?;
        let next = tenant("acme").await?;
        next.settings()
            .put("mail.identity", identity("a@example.org"))
            .await?;
        app.command("queue:work --stop-when-empty").await;
        let failed = laravel::db::table("failed_jobs")
            .pluck::<String>("error")
            .await?;
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(failed[0].contains("another tenant"), "{failed:?}");
        assert!(next.run(common::names()).await?.is_empty());
        assert!(common::names().await?.is_empty());
        Ok(())
    })
    .await
}

#[laravel::test(app = public_app)]
async fn a_public_address_must_agree_with_an_api_header_and_changes_roll_back(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let a = tenant("acme").await?;
    tenant("globex").await?;
    a.set_public_slug("north").await?;
    let rolled_back: laravel::Result<()> = laravel::db::transaction(async |_| {
        a.set_public_slug("west").await?;
        Err(laravel::abort(409))
    })
    .await;
    assert!(rolled_back.is_err());
    app.get("/whoami")
        .header("host", "west.sites.example.com")
        .await
        .assert_not_found();
    app.get("/api/whoami")
        .header("host", "example.com")
        .header("origin", "https://north.sites.example.com")
        .header("x-tenant", "globex")
        .await
        .assert_not_found();
    app.get("/api/whoami")
        .header("host", "example.com")
        .header("origin", "https://north.sites.example.com")
        .header("x-tenant", "acme")
        .await
        .assert_ok()
        .assert_see("acme");
    app.get("/whoami")
        .header("host", "example.com")
        .header("x-tenant", "acme")
        .await
        .assert_ok()
        .assert_see("central");
    Ok(())
}

#[laravel::test(app = public_app)]
async fn public_address_changes_and_retirements_match_the_lean_model(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    for row in include_str!("../proofs/slugs.txt").lines() {
        let mut fields = row.split_whitespace();
        let owner = match fields.next() {
            Some("acme") => &acme,
            Some("globex") => &globex,
            _ => panic!("unknown owner in {row}"),
        };
        let slug = fields.next().expect("a name to claim");
        let allowed = fields.next().expect("claim outcome").parse::<bool>()?;
        assert_eq!(owner.set_public_slug(slug).await.is_ok(), allowed, "{row}");
        // Check every address, including the one a failed claim would have retired.
        for name in ["north", "south", "west", "east"] {
            let response = app
                .get("/whoami")
                .header("host", format!("{name}.sites.example.com"))
                .await;
            match fields.next().expect("expected owner") {
                "-" => {
                    response.assert_not_found();
                }
                key => {
                    response.assert_ok().assert_see(key);
                }
            }
        }
        assert_eq!(fields.next(), None);
    }
    Ok(())
}

#[laravel::input]
#[validate(anyone)]
struct NewAttachment {
    #[validate(required)]
    file: laravel::http::UploadedFile,
}

/// The last upload the attachment route got, for a test to store outside the request.
static UPLOADED: std::sync::Mutex<Option<laravel::http::UploadedFile>> =
    std::sync::Mutex::new(None);

async fn attach(
    laravel::validation::Valid(form): laravel::validation::Valid<NewAttachment>,
) -> laravel::Result<String> {
    let name = disk("local")?.put_file("contracts", &form.file).await?;
    *UPLOADED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(form.file);
    Ok(name)
}

#[laravel::test]
async fn attachments_stay_with_the_tenant_that_stored_them() -> laravel::Result<()> {
    // A local file can finish on the first poll. Keep a separate loopback bucket
    // listening without ever replying so the scope change always occurs mid-operation.
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let app = common::create_from(
        common::configure()
            .with_config(move |config, _| {
                config.filesystems.add_disk(
                    "held",
                    laravel::config::filesystems::LaravelCloudDisk::new(
                        "bucket", &endpoint, "access", "test",
                    ),
                );
            })
            .with_routing(|routing, _| {
                routing.web(|route: &mut laravel::routing::Router| {
                    route
                        .post("/attachments", attach)
                        .middleware(tenancy::http::RequireTenant);
                });
            }),
    );
    app.scope(async || check_attachments(&app).await).await
}

fn assert_scope_refused<T>(result: std::task::Poll<laravel::Result<T>>) {
    let std::task::Poll::Ready(Err(error)) = result else {
        panic!("the first poll in another scope must refuse the operation");
    };
    assert!(
        error.to_string().contains("original tenant scope"),
        "{error}"
    );
}

async fn check_attachments(app: &Application) -> laravel::Result<()> {
    use laravel::http::client::Attachment;
    use laravel::storage::{NotFound, TooLarge};

    app.command("migrate --force").await.assert_successful();
    let local = laravel::storage::fake("local")?;
    let a = tenant("acme").await?;
    let b = tenant("globex").await?;

    // Through a real upload, the stored name is the tenant's own and says nothing of the disk.
    let response = app
        .post("/attachments")
        .header("host", "acme.test")
        .attach("file", Attachment::fake_image("../../evil.png", 2, 2))
        .await;
    response.assert_ok();
    let stored = response.text().to_owned();
    assert!(
        stored.starts_with("contracts/") && stored.ends_with(".png"),
        "{stored}"
    );
    assert_eq!(stored.split('/').count(), 2, "{stored}");
    let upload = UPLOADED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
        .expect("an upload");
    let size = upload.size();
    b.run(async {
        let files = disk("local")?;
        for error in [
            files.size(&stored).await.map(drop),
            files.metadata(&stored).await.map(drop),
            files.get_with_limit(&stored, size).await.map(drop),
        ] {
            assert!(error.expect_err("another tenant's file").is::<NotFound>());
        }
        Ok::<_, laravel::Error>(())
    })
    .await?;

    // One name for two tenants and central is three files.
    local.put("contracts/deal.png", "central").await?;
    b.run(async { disk("local")?.put("contracts/deal.png", "globex").await })
        .await?;
    a.run(async {
        let files = disk("local")?;
        assert_eq!(
            files.put_file_as("contracts", &upload, "deal.png").await?,
            "contracts/deal.png"
        );
        assert_eq!(
            files.put_file_as("", &upload, "2026/deal.png").await?,
            "2026/deal.png"
        );
        let at_root = files.put_file("", &upload).await?;
        assert!(!at_root.contains('/'), "{at_root}");
        assert_eq!(files.size("contracts/deal.png").await?, size);
        let metadata = files.metadata("contracts/deal.png").await?;
        assert_eq!(metadata.size, size);
        assert_eq!(metadata.content_type.as_deref(), Some("image/png"));
        assert_eq!(
            files
                .get_with_limit("contracts/deal.png", size)
                .await?
                .len() as u64,
            size
        );
        assert!(
            files
                .get_with_limit("contracts/deal.png", size - 1)
                .await
                .expect_err("over the limit")
                .is::<TooLarge>()
        );
        for bad in ["..", "../deal.png", "/deal.png", "a//b", "a\\b", "./x", ""] {
            assert!(files.put_file_as("contracts", &upload, bad).await.is_err());
            assert!(files.size(bad).await.is_err());
            assert!(files.metadata(bad).await.is_err());
            assert!(files.get_with_limit(bad, 9).await.is_err());
            if !bad.is_empty() {
                assert!(files.put_file(bad, &upload).await.is_err(), "{bad}");
                assert!(files.put_file_as(bad, &upload, "x").await.is_err());
            }
        }
        Ok::<_, laravel::Error>(())
    })
    .await?;
    local.assert_contents("contracts/deal.png", "central").await;
    assert_eq!(
        b.run(async { disk("local")?.get("contracts/deal.png").await })
            .await?,
        "globex"
    );

    // Poll every suspended operation in another tenant. An unrelated I/O
    // failure or timeout must not count as a scope refusal.
    a.run(async {
        let files = disk("held")?;
        let mut storing = Box::pin(files.put_file_as("late", &upload, "one.png"));
        assert!(futures_util::poll!(&mut storing).is_pending());
        let mut naming = Box::pin(files.put_file("late", &upload));
        assert!(futures_util::poll!(&mut naming).is_pending());
        let mut reading = Box::pin(files.get_with_limit("contracts/deal.png", size));
        assert!(futures_util::poll!(&mut reading).is_pending());
        let mut sizing = Box::pin(files.size("contracts/deal.png"));
        assert!(futures_util::poll!(&mut sizing).is_pending());
        let mut describing = Box::pin(files.metadata("contracts/deal.png"));
        assert!(futures_util::poll!(&mut describing).is_pending());
        b.run(async {
            assert_scope_refused(futures_util::poll!(&mut storing));
            assert_scope_refused(futures_util::poll!(&mut naming));
            assert_scope_refused(futures_util::poll!(&mut reading));
            assert_scope_refused(futures_util::poll!(&mut sizing));
            assert_scope_refused(futures_util::poll!(&mut describing));
        })
        .await;
        Ok::<_, laravel::Error>(())
    })
    .await?;
    a.run(async {
        // The local disk must also refuse a handle used in the wrong scope from the start.
        let files = disk("local")?;
        b.run(async {
            assert!(files.size("contracts/deal.png").await.is_err());
            assert!(files.put_file("late", &upload).await.is_err());
        })
        .await;
        assert!(files.files("late").await?.is_empty());
        Ok::<_, laravel::Error>(())
    })
    .await?;
    let kept = a.run(async { disk("local") }).await?;
    assert!(
        a.run(async { kept.size("contracts/deal.png").await })
            .await
            .is_err()
    );

    // A later tenant given the key finds none of the first one's files.
    a.drop_database().await?;
    a.delete().await?;
    let next = tenant("acme").await?;
    next.run(async {
        let files = disk("local")?;
        for name in [stored.as_str(), "contracts/deal.png"] {
            assert!(
                files
                    .size(name)
                    .await
                    .expect_err("the first tenant's file")
                    .is::<NotFound>()
            );
        }
        Ok(())
    })
    .await
}

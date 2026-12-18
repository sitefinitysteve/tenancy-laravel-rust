//! Copies of central records kept in the tenants they're attached to.
//!
//! The central database has a `members` table too, with the same columns as the tenants' copies,
//! so a copy written to the central database by mistake is found there.

mod common;

use common::{Account, Member, Tenant, tenant};
use laravel::db::{self, col, values};
use laravel::model::{create, model, update};
use laravel::time::Timestamp;
use tenancy::Synced;
use tenancy::sync::Columns;
use tenancy::testing::prelude::*;

async fn account(name: &str) -> laravel::Result<Account> {
    create!(Account {
        name: name,
        email: format!("{}@example.com", name.to_lowercase()),
        plan: "free",
    })
    .await
}

/// The copies in `tenant`, as `(name, email, role)`.
async fn copies(tenant: &Tenant) -> laravel::Result<Vec<(String, String, String)>> {
    let members = tenant
        .run(async { Member::query().order_by(Member::id).get().await })
        .await?;

    Ok(members
        .into_iter()
        .map(|member| (member.name, member.email, member.role))
        .collect())
}

fn copy(name: &str, role: &str) -> (String, String, String) {
    (
        name.to_owned(),
        format!(
            "{}@example.com",
            name.split(' ').next().unwrap_or(name).to_lowercase()
        ),
        role.to_owned(),
    )
}

/// How many copies the central database's own `members` table holds, which must stay none.
async fn strays() -> laravel::Result<u64> {
    tenancy::central(async { Member::query().count().await }).await
}

async fn attachments() -> laravel::Result<u64> {
    tenancy::central(async { db::table("tenant_resources").count().await }).await
}

fn slugs(tenants: &[Tenant]) -> Vec<&str> {
    let mut slugs: Vec<&str> = tenants.iter().map(|tenant| tenant.slug.as_str()).collect();
    slugs.sort_unstable();
    slugs
}

#[laravel::test(app = common::create)]
async fn attaching_a_record_copies_it_into_that_tenant_alone(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    let ada = account("Ada").await?;

    ada.attach(&acme).await?;
    // Attaching again changes nothing.
    ada.attach(&acme).await?;

    assert_eq!(copies(&acme).await?, [copy("Ada", "member")]);
    assert!(copies(&globex).await?.is_empty());
    assert_eq!(strays().await?, 0);
    let attached: Vec<Tenant> = ada.attached_tenants().await?;
    assert_eq!(slugs(&attached), ["acme"]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_records_changes_reach_every_attached_tenant_and_no_other(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    let initech = tenant("initech").await?;
    let mut ada = account("Ada").await?;
    ada.attach(&acme).await?;
    ada.attach(&globex).await?;

    // A tenant's own columns stay the tenant's to change.
    acme.run(async {
        let mut member = Member::query().first_or_fail().await?;
        update!(member { role: "owner" }).await
    })
    .await?;

    update!(ada {
        name: "Ada Lovelace"
    })
    .await?;

    assert_eq!(copies(&acme).await?, [copy("Ada Lovelace", "owner")]);
    assert_eq!(copies(&globex).await?, [copy("Ada Lovelace", "member")]);
    assert!(copies(&initech).await?.is_empty());
    assert_eq!(strays().await?, 0);

    // A change to a column that isn't copied reaches no tenant.
    update!(ada { plan: "pro" }).await?;
    assert_eq!(copies(&globex).await?, [copy("Ada Lovelace", "member")]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn detaching_or_deleting_a_record_removes_its_copies(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    let ada = account("Ada").await?;
    ada.attach(&acme).await?;
    ada.attach(&globex).await?;

    assert_eq!(ada.detach(&acme).await?, 1);
    assert_eq!(ada.detach(&acme).await?, 0);
    assert!(copies(&acme).await?.is_empty());
    assert_eq!(copies(&globex).await?, [copy("Ada", "member")]);
    let attached: Vec<Tenant> = ada.attached_tenants().await?;
    assert_eq!(slugs(&attached), ["globex"]);

    ada.delete().await?;

    assert!(copies(&globex).await?.is_empty());
    assert_eq!(attachments().await?, 0);
    assert_eq!(strays().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_rolled_back_write_never_reaches_a_tenant(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    let ada = account("Ada").await?;
    ada.attach(&acme).await?;

    let rolled_back = db::transaction(async |_| {
        let mut ada = Account::find_or_fail(ada.id).await?;
        update!(ada {
            name: "Rolled back"
        })
        .await?;
        ada.attach(&globex).await?;

        Err::<(), _>(laravel::abort(500))
    })
    .await;

    assert!(rolled_back.is_err());
    assert_eq!(copies(&acme).await?, [copy("Ada", "member")]);
    assert!(copies(&globex).await?.is_empty());
    let attached: Vec<Tenant> = ada.attached_tenants().await?;
    assert_eq!(slugs(&attached), ["acme"]);

    // Inside a transaction that commits, the copy is made once it has.
    let during = db::transaction(async |_| {
        ada.attach(&globex).await?;

        copies(&globex).await
    })
    .await?;
    assert!(during.is_empty());
    assert_eq!(copies(&globex).await?, [copy("Ada", "member")]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_cant_make_change_or_delete_a_copy(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let ada = account("Ada").await?;
    ada.attach(&acme).await?;

    acme.run(async {
        let forged = create!(Member {
            account_id: ada.id,
            name: "Forged",
            email: "forged@example.com",
            role: "owner",
        })
        .await;
        assert!(forged.is_err());

        let mut member = Member::query().first_or_fail().await?;
        assert!(
            update!(member {
                email: "spoofed@example.com"
            })
            .await
            .is_err()
        );
        assert!(
            Member::query()
                .first_or_fail()
                .await?
                .delete()
                .await
                .is_err()
        );

        let mut member = Member::query().first_or_fail().await?;
        update!(member { role: "admin" }).await
    })
    .await?;

    assert_eq!(copies(&acme).await?, [copy("Ada", "admin")]);
    assert_eq!(strays().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_given_a_deleted_tenants_key_never_receives_its_copies(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let mut ada = account("Ada").await?;
    ada.attach(&acme).await?;

    // The tenant is deleted by a query, which fires no events, so its attachment stays behind.
    acme.drop_database().await?;
    Tenant::query()
        .filter(Tenant::id.eq(acme.id))
        .delete()
        .await?;
    let reborn = tenant("acme").await?;
    assert_ne!(reborn.id, acme.id);

    tenancy::sync::resync(&ada).await?;
    update!(ada {
        name: "Ada Lovelace"
    })
    .await?;
    app.command("tenants:sync").await.assert_successful();

    assert!(copies(&reborn).await?.is_empty());
    let attached: Vec<Tenant> = ada.attached_tenants().await?;
    assert!(attached.is_empty());
    assert_eq!(attachments().await?, 0);
    assert_eq!(strays().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn deleting_a_tenant_forgets_its_attachments(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let ada = account("Ada").await?;
    ada.attach(&acme).await?;

    acme.drop_database().await?;
    acme.delete().await?;

    assert_eq!(attachments().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_given_a_deleted_tenants_primary_key_in_the_same_transaction_keeps_only_its_own_attachments(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let ada = account("Ada").await?;
    let bob = account("Bob").await?;
    ada.attach(&acme).await?;
    acme.drop_database().await?;

    // Boxed, as a transaction is a deep future.
    let reborn = Box::pin(db::transaction(async |_| {
        let id = acme.id;
        acme.delete().await?;
        let reborn = create!(Tenant {
            id,
            slug: "reborn",
            name: "Reborn"
        })
        .await?;
        assert_eq!(reborn.id, id);
        // Acme's attachment went with it, and Bob's is the new tenant's own.
        assert!(ada.attached_tenants::<Tenant>().await?.is_empty());
        bob.attach(&reborn).await?;

        Ok(reborn)
    }))
    .await?;
    reborn.create_database().await?;
    app.command("tenants:sync").await.assert_successful();

    assert!(ada.attached_tenants::<Tenant>().await?.is_empty());
    assert_eq!(slugs(&bob.attached_tenants::<Tenant>().await?), ["reborn"]);
    assert_eq!(copies(&reborn).await?, [copy("Bob", "member")]);
    assert_eq!(strays().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn tenants_sync_repairs_a_drifted_copy(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let ada = account("Ada").await?;
    ada.attach(&acme).await?;

    // Queries skip the copy's guards: one changes a copied column, the other makes a copy of a
    // record that isn't attached.
    acme.run(async {
        Member::query().update().name("Tampered").await?;
        db::table("members")
            .insert(values! {
                account_id: ada.id + 100,
                name: "Stray",
                email: "stray@example.com",
                created_at: Timestamp::now(),
                updated_at: Timestamp::now(),
            })
            .await
    })
    .await?;

    app.command("tenants:sync")
        .await
        .assert_successful()
        .assert_error_output_contains("acme: 1 synced copy.");

    assert_eq!(copies(&acme).await?, [copy("Ada", "member")]);
    assert_eq!(strays().await?, 0);
    app.command("tenants:sync Project")
        .await
        .assert_failed()
        .assert_error_output_contains("`Project` isn't synced");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn resyncing_after_a_query_brings_the_copies_up_to_date(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let ada = account("Ada").await?;
    ada.attach(&acme).await?;

    // A query fires no events, so the copy doesn't follow until it's resynced.
    Account::query()
        .filter(Account::id.eq(ada.id))
        .update()
        .name("Ada Lovelace")
        .await?;
    assert_eq!(copies(&acme).await?, [copy("Ada", "member")]);
    tenancy::sync::resync(Account::query().filter(Account::id.eq(ada.id))).await?;
    assert_eq!(copies(&acme).await?, [copy("Ada Lovelace", "member")]);

    // A record a query deleted has its copies removed.
    Account::query()
        .filter(Account::id.eq(ada.id))
        .delete()
        .await?;
    tenancy::sync::resync(&ada).await?;
    assert!(copies(&acme).await?.is_empty());
    assert_eq!(attachments().await?, 0);
    assert_eq!(strays().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn rebuilding_a_tenants_database_restores_its_copies(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let ada = account("Ada").await?;
    ada.attach(&acme).await?;

    app.command("tenants:migrate-fresh --tenant acme")
        .await
        .assert_successful();

    assert_eq!(copies(&acme).await?, [copy("Ada", "member")]);
    assert_eq!(strays().await?, 0);

    Ok(())
}

/// An account read through a model that isn't registered for syncing.
#[model(connection = "central", table = "accounts")]
pub struct Unregistered {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub plan: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Synced for Unregistered {
    type TenantModel = Member;

    fn columns() -> Columns<Self, Member> {
        Columns::linked_by(Member::account_id).column(Unregistered::name, Member::name)
    }
}

#[laravel::test(app = common::create)]
async fn a_model_that_isnt_registered_is_never_synced(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let ada = account("Ada").await?;
    let unregistered = Unregistered::find_or_fail(ada.id).await?;

    let error = unregistered
        .attach(&acme)
        .await
        .expect_err("an unregistered model isn't synced");
    assert!(
        error
            .to_string()
            .contains("add `.sync::<Unregistered>()` to `TenancyServiceProvider`"),
        "{error}"
    );
    assert!(copies(&acme).await?.is_empty());

    Ok(())
}

/// An account whose model isn't pinned to the central connection.
#[model(table = "accounts")]
pub struct Unpinned {
    pub id: i64,
    pub name: String,
}

impl Synced for Unpinned {
    type TenantModel = Member;

    fn columns() -> Columns<Self, Member> {
        Columns::linked_by(Member::account_id).column(Unpinned::name, Member::name)
    }
}

/// A copy pinned to the central connection, where every tenant's copy would land together.
#[model(connection = "central", table = "members")]
pub struct CentralCopy {
    pub id: i64,
    pub account_id: i64,
    pub name: String,
}

/// An account copied into the central connection's `members`.
#[model(connection = "central", table = "accounts")]
pub struct CopiedCentrally {
    pub id: i64,
    pub name: String,
}

impl Synced for CopiedCentrally {
    type TenantModel = CentralCopy;

    fn columns() -> Columns<Self, CentralCopy> {
        Columns::linked_by(CentralCopy::account_id).column(CopiedCentrally::name, CentralCopy::name)
    }
}

/// An account that copies no columns.
#[model(connection = "central", table = "accounts")]
pub struct CopiesNothing {
    pub id: i64,
}

impl Synced for CopiesNothing {
    type TenantModel = Member;

    fn columns() -> Columns<Self, Member> {
        Columns::linked_by(Member::account_id)
    }
}

/// An account that copies into the column that links the copy.
#[model(connection = "central", table = "accounts")]
pub struct CopiesIntoTheLink {
    pub id: i64,
}

impl Synced for CopiesIntoTheLink {
    type TenantModel = Member;

    fn columns() -> Columns<Self, Member> {
        Columns::linked_by(Member::account_id).column(CopiesIntoTheLink::id, Member::account_id)
    }
}

#[laravel::test]
async fn a_synced_model_declared_unsafely_stops_the_application() -> laravel::Result<()> {
    let base = common::bare_provider;
    for (provider, expected) in [
        (base().sync::<Unpinned>(), "belongs there"),
        (base().sync::<CopiedCentrally>(), "must follow the tenant"),
        (base().sync::<CopiesNothing>(), "copies no columns"),
        (base().sync::<CopiesIntoTheLink>(), "its key or the link"),
        (base().sync::<Account>().sync::<Account>(), "twice"),
    ] {
        let app = common::create_from(common::configure_providing(provider));

        let error = app
            .boot()
            .await
            .expect_err("the application refuses to boot");
        assert!(format!("{error:#}").contains(expected), "{error:#}");
    }

    Ok(())
}

#[laravel::test(app = common::create)]
async fn copies_are_kept_by_the_link_column_alone(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let ada = account("Ada").await?;
    let bob = account("Bob").await?;
    ada.attach(&acme).await?;
    bob.attach(&acme).await?;

    ada.detach(&acme).await?;

    let left: Vec<i64> = acme
        .run(async {
            db::table("members")
                .filter(col("account_id").is_not_null())
                .pluck("account_id")
                .await
        })
        .await?;
    assert_eq!(left, [bob.id]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn syncing_from_inside_another_tenant_reaches_only_the_tenant_it_names(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    let ada = account("Ada").await?;

    acme.run(async {
        ada.attach(&globex).await?;
        let mut ada = Account::find_or_fail(ada.id).await?;
        update!(ada {
            name: "Ada Lovelace"
        })
        .await
    })
    .await?;

    assert_eq!(copies(&globex).await?, [copy("Ada Lovelace", "member")]);
    assert!(copies(&acme).await?.is_empty());
    assert_eq!(strays().await?, 0);

    acme.run(async { ada.detach(&globex).await }).await?;
    assert!(copies(&globex).await?.is_empty());
    assert!(copies(&acme).await?.is_empty());
    assert_eq!(strays().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenants_transaction_doesnt_hold_central_work(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let globex = tenant("globex").await?;
    let ada = account("Ada").await?;

    // The tenant's transaction is on the tenant's database. The attachment is central, so it
    // stands, along with its copy, whatever the tenant's transaction does. `db::transaction`
    // takes its connection when it's called, so it's called inside the tenant's work: called
    // outside, it would open a central transaction instead.
    let rolled_back = acme
        .run(async {
            db::transaction(async |_| {
                ada.attach(&globex).await?;

                Err::<(), _>(laravel::abort(500))
            })
            .await
        })
        .await;

    assert!(rolled_back.is_err());
    assert!(ada.is_attached_to(&globex).await?);
    assert_eq!(copies(&globex).await?, [copy("Ada", "member")]);
    assert!(copies(&acme).await?.is_empty());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_rolled_back_detach_or_delete_keeps_the_copy(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let ada = account("Ada").await?;
    ada.attach(&acme).await?;

    let detached = db::transaction(async |_| {
        ada.detach(&acme).await?;

        Err::<(), _>(laravel::abort(500))
    })
    .await;
    let deleted = db::transaction(async |_| {
        Account::find_or_fail(ada.id).await?.delete().await?;

        Err::<(), _>(laravel::abort(500))
    })
    .await;

    assert!(detached.is_err());
    assert!(deleted.is_err());
    assert!(ada.is_attached_to(&acme).await?);
    assert_eq!(copies(&acme).await?, [copy("Ada", "member")]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn an_attachment_whose_copy_cant_be_made_isnt_kept(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // A tenant whose database hasn't been made yet.
    let acme = create!(Tenant {
        slug: "acme",
        name: "Acme"
    })
    .await?;
    let ada = account("Ada").await?;

    assert!(ada.attach(&acme).await.is_err());

    assert!(!ada.is_attached_to(&acme).await?);
    assert_eq!(attachments().await?, 0);
    assert_eq!(strays().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_keeps_its_copies_when_its_key_changes(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // A database named apart from the key, so it stays the tenant's when the key changes.
    let mut acme = create!(Tenant {
        slug: "acme",
        name: "acme_data",
        database: Some("acme_data".to_owned())
    })
    .await?;
    acme.create_database().await?;
    let mut ada = account("Ada").await?;
    ada.attach(&acme).await?;

    // An update can't say which key the row had before it, so it's refused, and rolled back with
    // the transaction it's in.
    let mut updating = acme.clone();
    let updated = db::transaction(async |_| {
        update!(updating { slug: "acme-corp" }).await?;

        Ok(())
    })
    .await;
    assert!(updated.is_err());
    assert_eq!(tenant_by_slug("acme").await?.id, acme.id);

    acme.rename("acme-corp").await?;
    assert_eq!(acme.slug, "acme-corp");
    update!(ada {
        name: "Ada Lovelace"
    })
    .await?;
    app.command("tenants:sync").await.assert_successful();

    assert!(ada.is_attached_to(&acme).await?);
    assert_eq!(copies(&acme).await?, [copy("Ada Lovelace", "member")]);
    assert_eq!(strays().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_record_detached_as_its_tenant_is_renamed_in_one_transaction_leaves_no_copy(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // A database named apart from the key, so it stays the tenant's when the key changes.
    let mut acme = create!(Tenant {
        slug: "acme",
        name: "acme_data",
        database: Some("acme_data".to_owned())
    })
    .await?;
    acme.create_database().await?;
    let ada = account("Ada").await?;
    ada.attach(&acme).await?;
    assert_eq!(copies(&acme).await?, [copy("Ada", "member")]);

    // The detach is delivered once the transaction commits, under the key the tenant had.
    db::transaction(async |_| {
        ada.detach(&acme).await?;
        acme.rename("acme-corp").await?;

        Ok(())
    })
    .await?;

    let renamed = tenant_by_slug("acme-corp").await?;
    assert!(copies(&renamed).await?.is_empty());
    assert!(!ada.is_attached_to(&renamed).await?);
    assert_eq!(strays().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_inserted_by_hand_with_a_deleted_tenants_primary_key_gets_none_of_its_copies(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // A database named apart from the key, which the next tenant is given too.
    let acme = create!(Tenant {
        slug: "acme",
        name: "Acme",
        database: Some("shared_name".to_owned())
    })
    .await?;
    acme.create_database().await?;
    let ada = account("Ada").await?;
    ada.attach(&acme).await?;
    acme.drop_database().await?;

    // Deleted and replaced by queries, so its attachment stays behind under its primary key, made
    // under its key.
    tenancy::central(async {
        db::table("tenants")
            .filter(col("id").eq(acme.id))
            .delete()
            .await?;
        db::table("tenants")
            .insert([values! {
                id: acme.id,
                slug: "globex",
                name: "Globex",
                database: "shared_name",
                created_at: Timestamp::now(),
                updated_at: Timestamp::now(),
            }])
            .await
    })
    .await?;
    let globex = tenant_by_slug("globex").await?;
    globex.create_database().await?;
    app.command("tenants:sync").await.assert_successful();

    assert!(copies(&globex).await?.is_empty());
    assert!(!ada.is_attached_to(&globex).await?);
    assert!(
        ada.attached_tenants::<Tenant>()
            .await?
            .iter()
            .all(|tenant| tenant.slug != "globex")
    );

    // A value kept from before Acme was removed can't rename Globex, which has its primary key
    // now, and hand it what Acme left.
    let mut kept = acme.clone();
    assert!(kept.rename("acme-new").await.is_err());
    assert_eq!(tenant_by_slug("globex").await?.id, acme.id);
    assert!(!ada.is_attached_to(&globex).await?);

    // Renamed itself, it takes nothing made under Acme's key with it.
    let mut globex = globex;
    globex.rename("globex-new").await?;
    app.command("tenants:sync").await.assert_successful();
    assert!(copies(&globex).await?.is_empty());
    assert!(!ada.is_attached_to(&globex).await?);

    // Nor can it take Acme's key, which would hand it Acme's attachment.
    assert!(globex.rename("acme").await.is_err());
    assert_eq!(globex.slug, "globex-new");
    assert_eq!(tenant_by_slug("globex-new").await?.id, acme.id);
    app.command("tenants:sync").await.assert_successful();
    assert!(copies(&globex).await?.is_empty());
    assert!(!ada.is_attached_to(&globex).await?);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_rename_whose_model_hook_picks_a_deleted_tenants_key_gets_none_of_its_copies(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    // Under a key the test model's `updating` hook gives a rename to `hooked-s1`.
    let acme = create!(Tenant {
        slug: "hooked-s1-final",
        name: "Acme",
        database: Some("s1_shared".to_owned())
    })
    .await?;
    acme.create_database().await?;
    let ada = account("Ada").await?;
    ada.attach(&acme).await?;
    acme.drop_database().await?;
    tenancy::central(async {
        db::table("tenants")
            .filter(col("id").eq(acme.id))
            .delete()
            .await?;
        db::table("tenants")
            .insert([values! {
                id: acme.id,
                slug: "s1-globex",
                name: "Globex",
                database: "s1_shared",
                created_at: Timestamp::now(),
                updated_at: Timestamp::now(),
            }])
            .await
    })
    .await?;
    let mut globex = tenant_by_slug("s1-globex").await?;
    globex.create_database().await?;

    // Asked for a key of its own, it's given Acme's by the hook, so it's refused.
    assert!(globex.rename("hooked-s1").await.is_err());
    assert_eq!(globex.slug, "s1-globex");
    assert_eq!(tenant_by_slug("s1-globex").await?.id, acme.id);
    app.command("tenants:sync").await.assert_successful();
    assert!(copies(&globex).await?.is_empty());
    assert!(!ada.is_attached_to(&globex).await?);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_tenant_kept_past_its_deletion_never_reaches_the_attachments_of_its_successor(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let kept = tenant_by_slug("acme").await?;
    let ada = account("Ada").await?;

    // Deleted through its model, and its primary key given to a tenant under another key.
    acme.drop_database().await?;
    let id = acme.id;
    acme.delete().await?;
    let globex = create!(Tenant {
        id: id,
        slug: "globex",
        name: "Globex"
    })
    .await?;
    globex.create_database().await?;
    ada.attach(&globex).await?;

    assert!(!ada.is_attached_to(&kept).await?);
    assert_eq!(ada.detach(&kept).await?, 0);
    assert!(ada.is_attached_to(&globex).await?);
    assert_eq!(copies(&globex).await?.len(), 1);

    Ok(())
}

async fn tenant_by_slug(slug: &str) -> laravel::Result<Tenant> {
    tenancy::central(Tenant::query().filter(Tenant::slug.eq(slug)).first())
        .await?
        .ok_or_else(|| laravel::Error::msg(format!("no tenant `{slug}`")))
}

#[laravel::test]
async fn a_queued_copy_never_reaches_a_later_tenant_given_the_same_key() -> laravel::Result<()> {
    let app = common::configure_with([("QUEUE_CONNECTION", "database")]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let mut ada = account("Ada").await?;
        ada.attach(&acme).await?;

        // The change is queued for `acme`. Before a worker runs it, `acme` is deleted by a query,
        // which leaves its attachment behind, and a new tenant is given its key.
        update!(ada {
            name: "Ada Lovelace"
        })
        .await?;
        acme.drop_database().await?;
        Tenant::query()
            .filter(Tenant::id.eq(acme.id))
            .delete()
            .await?;
        let reborn = tenant("acme").await?;

        app.command("queue:work --stop-when-empty").await;

        assert!(copies(&reborn).await?.is_empty());
        assert_eq!(attachments().await?, 0);
        assert_eq!(strays().await?, 0);

        Ok(())
    })
    .await
}

/// An account copied into a table whose link column has no unique index.
#[model(connection = "central", table = "accounts")]
pub struct LooselyLinked {
    pub id: i64,
    pub name: String,
}

/// A copy in a table made without a unique index on its link.
#[model(table = "loose_members")]
pub struct LooseMember {
    pub id: i64,
    pub account_id: i64,
    pub name: String,
}

impl Synced for LooselyLinked {
    type TenantModel = LooseMember;

    fn columns() -> Columns<Self, LooseMember> {
        Columns::linked_by(LooseMember::account_id).column(LooselyLinked::name, LooseMember::name)
    }
}

fn loosely_linked() -> Application {
    common::create_from(common::configure_providing(
        common::bare_provider().sync::<LooselyLinked>(),
    ))
}

#[laravel::test(app = loosely_linked)]
async fn a_copy_table_without_a_unique_link_is_refused(app: Application) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    let acme = tenant("acme").await?;
    let ada = account("Ada").await?;
    acme.run(async {
        let connection = db::manager().default_connection_name();
        db::connection(&connection)?
            .schema()
            .create("loose_members", |table| {
                table.id();
                table.big_integer("account_id");
                table.string("name");
            })
            .await
    })
    .await?;
    let loose = LooselyLinked::find_or_fail(ada.id).await?;

    // On MySQL, an upsert without the index would add a copy on every sync.
    let error = loose
        .attach(&acme)
        .await
        .expect_err("the copy table is refused");
    assert!(
        error.to_string().contains("needs a unique index"),
        "{error}"
    );
    let left: u64 = acme
        .run(async { LooseMember::query().count().await })
        .await?;
    assert_eq!(left, 0);

    Ok(())
}

/// Runs only on a server, where Laravel's `refresh_database` gives a test one connection.
#[laravel::test]
async fn syncing_works_in_a_test_that_refreshes_the_database() -> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_err() {
        return Ok(());
    }
    let app = common::configure_refreshed();

    // A copy is written while its attachment is locked on the test's only central connection.
    // It must not wait for a second one, which would never come.
    app.scope(async || {
        let acme = tenant("acme").await?;
        let mut ada = account("Ada").await?;
        ada.attach(&acme).await?;
        assert_eq!(copies(&acme).await?, [copy("Ada", "member")]);

        update!(ada {
            name: "Ada Lovelace"
        })
        .await?;
        assert_eq!(copies(&acme).await?, [copy("Ada Lovelace", "member")]);

        ada.detach(&acme).await?;
        assert!(copies(&acme).await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn an_attach_waiting_for_room_holds_up_no_central_writes() -> laravel::Result<()> {
    // Room for one tenant's pool, and work that waits for room rather than going past it.
    let app = common::configure_with([
        ("TENANCY_MAX_OPEN_TENANTS", "1"),
        ("TENANCY_OPEN_TENANT_WAIT", "5"),
    ]);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let acme = tenant("acme").await?;
        let globex = tenant("globex").await?;
        let ada = account("Ada").await?;

        // `globex`'s work holds the only room while `ada` is attached to `acme`, so the attach
        // waits for it.
        let (started, waiting) = tokio::sync::oneshot::channel::<()>();
        let (finish, finished) = tokio::sync::oneshot::channel::<()>();
        let busy = globex.run(async {
            let _ = started.send(());
            let _ = finished.await;
        });
        let attached = async {
            let _ = waiting.await;
            ada.attach(&acme).await
        };
        // Meanwhile another central write goes ahead. On SQLite, an attach that waited inside its
        // central transaction would hold the database's only write lock all that time.
        let written = async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let written =
                tokio::time::timeout(std::time::Duration::from_secs(2), account("Bob")).await;
            let _ = finish.send(());

            written
        };
        let ((), attached, written) = futures_util::join!(busy, attached, written);

        written
            .expect("a central write waited for the attach")
            .map(drop)?;
        attached?;
        assert_eq!(copies(&acme).await?, [copy("Ada", "member")]);
        assert!(copies(&globex).await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn attaching_inside_a_tenant_a_replica_has_at_its_old_database_keeps_the_tenants_connection()
-> laravel::Result<()> {
    if std::env::var("TENANCY_TEST_SERVER").is_ok() {
        // Shown with SQLite files for the replica. The lookups are the same on every server.
        return Ok(());
    }
    let (builder, replica) = common::Replica::of(common::configure());
    let app = common::create_from(builder);

    app.scope(async || {
        app.command("migrate --force").await.assert_successful();
        let moved = create!(Tenant {
            slug: "acme",
            name: "Acme",
            database: Some("acme_before_move".to_owned())
        })
        .await?;
        moved.create_database().await?;
        replica.fall_behind().await?;
        // The writer has the tenant moved to a new database; the replica still has the old one.
        tenancy::central(async {
            db::table("tenants")
                .filter(col("id").eq(moved.id))
                .update(values! { database: "acme_after_move" })
                .await
        })
        .await?;
        let acme = tenancy::central(async {
            Tenant::query()
                .filter(col("id").eq(moved.id))
                .use_write_connection()
                .first()
                .await
        })
        .await?
        .expect("the moved tenant");
        acme.create_database().await?;
        let ada = account("Ada").await?;

        let projects = acme
            .run(async {
                ada.attach(&acme).await?;
                // The tenant's own connection still works after syncing bound it.
                common::Project::query().count().await
            })
            .await?;

        assert_eq!(projects, 0);
        assert_eq!(copies(&acme).await?, [copy("Ada", "member")]);

        Ok(())
    })
    .await
}

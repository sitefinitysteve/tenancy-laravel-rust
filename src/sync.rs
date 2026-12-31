//! Keeping a copy of a central record in each tenant it belongs to.
//!
//! A central model, such as a `User`, names a model in the tenants' databases, such as a
//! `Member`, and the columns to copy into it. Attaching a user to a tenant gives that tenant a
//! copy, and the copies follow the user's changes. Changes only ever flow from the central
//! database to the tenants, never back, so no tenant can change what another tenant sees.
//!
//! ```no_run
//! # use laravel::prelude::*;
//! # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/sync.rs"));
//! # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
//! # impl Tenantable for Tenant {}
//! impl tenancy::Synced for User {
//!     type TenantModel = Member;
//!
//!     fn columns() -> tenancy::sync::Columns<Self, Member> {
//!         Columns::linked_by(Member::user_id)
//!             .column(User::name, Member::name)
//!             .column(User::email, Member::email)
//!     }
//! }
//!
//! # async fn attach(user: User, acme: Tenant) -> laravel::Result<()> {
//! user.attach(&acme).await?;
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! Each tenant's copy is kept by a job that runs for that tenant alone, so a tenant whose
//! database is down only delays its own copy. `tenants:sync` repairs any copy that has drifted.

use std::any::TypeId;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use laravel::Result;
use laravel::db::{
    self, AssertSqlSafe, Builder, Driver, FromRow, Transaction, Value, Values, col, values,
};
use laravel::event::{Dispatcher, Event};
use laravel::model::{Changes, Column, Deleted, Model, Updated};
use laravel::queue::{Queueable, job};
use serde::de::DeserializeOwned;

use crate::framework;
use crate::scope;
use crate::tenancy::Tenancy;
use crate::tenant::{Entry, Tenantable};

/// The central table that records which tenants each synced record belongs to.
pub(crate) const TABLE: &str = "tenant_resources";

type Boxed<T> = Pin<Box<dyn Future<Output = Result<T>> + Send>>;

/// A central model whose records are copied into the tenants they're attached to.
///
/// Name the model the copies are kept in, and which of its columns hold what:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/sync.rs"));
/// impl tenancy::Synced for User {
///     type TenantModel = Member;
///
///     fn columns() -> tenancy::sync::Columns<Self, Member> {
///         Columns::linked_by(Member::user_id)
///             .column(User::name, Member::name)
///             .column(User::email, Member::email)
///     }
/// }
/// # fn main() {}
/// ```
///
/// Then register it with [`TenancyServiceProvider::sync`](crate::TenancyServiceProvider::sync).
/// Only the columns you list are copied. Keep passwords and other credentials out of them.
pub trait Synced: Model + FromRow + Send + Sync + 'static {
    /// The model each tenant keeps its copy in. Leave it unpinned, so it follows the tenant.
    type TenantModel: Model + FromRow + Send + Sync + 'static;

    /// The column on the copy that holds this record's primary key, and the columns to copy.
    fn columns() -> Columns<Self, Self::TenantModel>;

    /// Removes a tenant's copy, when the record is detached from the tenant or deleted.
    ///
    /// The default deletes the copy's row. Override it to keep the row, such as to mark it
    /// inactive so the tenant's records that refer to it keep their history:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/sync.rs"));
    /// # impl Synced for User {
    /// #     type TenantModel = Member;
    /// #     fn columns() -> Columns<Self, Member> {
    /// #         Columns::linked_by(Member::user_id).column(User::name, Member::name)
    /// #     }
    /// # }
    /// # use laravel::model::update;
    /// async fn remove(mut copy: Member) -> laravel::Result<()> {
    ///     update!(copy { active: false }).await
    /// }
    /// # fn main() {}
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the copy can't be removed. The package tries again later.
    fn remove(copy: Self::TenantModel) -> impl Future<Output = Result<()>> + Send {
        framework::delete(copy)
    }

    /// Undoes what an overridden [`remove`](Self::remove) kept, once the record is attached to the
    /// tenant again.
    ///
    /// It runs whenever an existing copy is brought up to date while the record is attached, so
    /// make it, and `remove`, safe to run more than once. The default does nothing, which is right
    /// when `remove` deletes the row:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/sync.rs"));
    /// # impl Synced for User {
    /// #     type TenantModel = Member;
    /// #     fn columns() -> Columns<Self, Member> {
    /// #         Columns::linked_by(Member::user_id).column(User::name, Member::name)
    /// #     }
    /// # }
    /// # use laravel::model::update;
    /// async fn restore(mut copy: Member) -> laravel::Result<()> {
    ///     update!(copy { active: true }).await
    /// }
    /// # fn main() {}
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the copy can't be restored. The package tries again later.
    fn restore(copy: Self::TenantModel) -> impl Future<Output = Result<()>> + Send {
        drop(copy);

        async { Ok(()) }
    }

    /// Attaches this record to `tenant`, which then gets a copy of it.
    ///
    /// Outside a transaction, the attachment and the copy are made together: when this returns an
    /// error, neither was. Inside a transaction on the central database, the copy is made once the
    /// transaction commits. If it can't be then, the error is reported and a job makes the copy
    /// later. A tenant's transaction doesn't hold central work, so an attachment made inside one
    /// stands whatever the tenant's transaction does. Attaching a record that's already attached
    /// changes nothing.
    ///
    /// # Errors
    ///
    /// Returns an error when the model isn't registered with
    /// [`TenancyServiceProvider::sync`](crate::TenancyServiceProvider::sync), or, outside a
    /// transaction, when the copy can't be made, such as before the tenant's database is migrated.
    fn attach<T: Tenantable>(&self, tenant: &T) -> impl Future<Output = Result<()>> + Send {
        let id = framework::key_text(self);
        let tenant = Entry::of(tenant);

        async move {
            crate::tenant::refuse_mid_rename(&tenant)?;
            let resource = registered::<Self>().await?;
            let delivery = Delivery::new(resource.name, id, &tenant);

            // On the heap, as `deliver` explains.
            Box::pin(scope::central(change(delivery, |delivery| {
                Box::pin(async move {
                    // The tenant's row is locked first, as deleting the tenant and opening it
                    // lock it, so an attachment never lands between a provisioning's last look
                    // at the tenant's attachments and its opening, nor between the cleanup that
                    // forgets a deleted tenant's and the delete.
                    let tenancy = Tenancy::resolve().await;
                    let locked = (tenancy.catalog.locked_by_id)(delivery.tenant_id.clone())
                        .await?
                        .filter(|locked| {
                            scope::same_id(&delivery.tenant_id, &locked.id, locked.ulid)
                        });
                    match locked {
                        Some(locked) if locked.key == delivery.tenant_key => {
                            // A torn-down tenant gets no new copies: its teardown may have
                            // dropped its database, or be about to.
                            crate::lifecycle::refuse_retired_locked(
                                &tenancy,
                                &locked,
                                "have records attached",
                            )
                            .await?;
                        }
                        Some(_) => {
                            return Err(laravel::Error::msg(format!(
                                "the record `{}` can't be attached to the tenant `{}`: its \
                                 primary key belongs to another tenant now",
                                delivery.resource_id, delivery.tenant_key
                            )));
                        }
                        None => {
                            return Err(laravel::Error::msg(format!(
                                "the record `{}` can't be attached to the tenant `{}`: it was \
                                 deleted",
                                delivery.resource_id, delivery.tenant_key
                            )));
                        }
                    }
                    // MySQL's default collation, in a table made before 0.19, would match a row of
                    // the tenant `AbC`'s for `abc`, or of the record `X1`'s for `x1`, and the
                    // upsert would then attach that one again, for the tenant or record it
                    // names. Refused until the table compares exactly.
                    let found: Vec<(String, String)> = db::table(TABLE)
                        .select(["resource_id", "tenant_id"])
                        .filter(col("resource").eq(delivery.resource))
                        .filter(col("resource_id").eq(delivery.resource_id.as_str()))
                        .filter(col("tenant_id").eq(delivery.tenant_id.as_str()))
                        .use_write_connection()
                        .lock_for_update()
                        .get()
                        .await?;
                    // A key of the type `Ulid`, in either case, is the same key. Any other key,
                    // even text that looks like a ULID, is told apart by case.
                    if found.iter().any(|(resource_id, tenant_id)| {
                        !scope::same_id(
                            resource_id,
                            &delivery.resource_id,
                            framework::keyed_by_ulid::<Self>(),
                        ) || !scope::same_id(
                            tenant_id,
                            &delivery.tenant_id,
                            framework::keyed_by_ulid::<T>(),
                        )
                    }) {
                        return Err(laravel::Error::msg(format!(
                            "the record `{}` can't be attached to the tenant `{}`: the table \
                             `{TABLE}` compares keys without regard to case, so it holds another \
                             tenant's or record's attachment under this one's; make it compare \
                             exactly, as the upgrade guide shows",
                            delivery.resource_id, delivery.tenant_key
                        )));
                    }
                    db::table(TABLE)
                        .upsert(
                            values! {
                                resource: delivery.resource,
                                resource_id: delivery.resource_id.as_str(),
                                tenant_id: delivery.tenant_id.as_str(),
                                tenant_key: delivery.tenant_key.as_str(),
                                synced_at: Option::<i64>::None,
                                detached_at: Option::<i64>::None,
                            },
                            ["resource", "resource_id", "tenant_id"],
                            values! {
                                tenant_key: delivery.tenant_key.as_str(),
                                synced_at: Option::<i64>::None,
                                detached_at: Option::<i64>::None,
                            },
                        )
                        .await
                })
            })))
            .await
            .map(drop)
        }
    }

    /// Detaches this record from `tenant`, whose copy is then removed, and returns how many
    /// attachments it ended: `1`, or `0` when it wasn't attached.
    ///
    /// The copy is removed when [`attach`](Self::attach) would make it, with errors returned or
    /// reported the same way.
    ///
    /// # Errors
    ///
    /// Returns an error when the model isn't registered, or, outside a transaction, when the copy
    /// can't be removed. The record stays attached then.
    fn detach<T: Tenantable>(&self, tenant: &T) -> impl Future<Output = Result<u64>> + Send {
        let id = framework::key_text(self);
        let tenant = Entry::of(tenant);

        async move {
            crate::tenant::refuse_mid_rename(&tenant)?;
            let resource = registered::<Self>().await?;
            let delivery = Delivery::new(resource.name, id, &tenant);

            // On the heap, as `deliver` explains.
            Box::pin(scope::central(change(delivery, |delivery| {
                Box::pin(async move {
                    let attachment = || {
                        db::table(TABLE)
                            .filter(col("resource").eq(delivery.resource))
                            .filter(col("resource_id").eq(delivery.resource_id.as_str()))
                            .filter(col("tenant_id").eq(delivery.tenant_id.as_str()))
                            .filter(col("tenant_key").eq(delivery.tenant_key.as_str()))
                            .filter(col("detached_at").is_null())
                    };
                    // Only the tenant's own attachment ends, under the key it has: one under
                    // another key was left by a tenant given its primary key before it, or the
                    // tenant was renamed without `rename`. MySQL's default collation, in a table
                    // made before 0.19, also finds the one a deleted tenant `AbC` left for `abc`.
                    let found: Vec<(String, String, String)> = attachment()
                        .select(["resource_id", "tenant_id", "tenant_key"])
                        .lock_for_update()
                        .get()
                        .await?;
                    if !found.iter().any(|(resource_id, tenant_id, tenant_key)| {
                        *resource_id == delivery.resource_id
                            && *tenant_id == delivery.tenant_id
                            && *tenant_key == delivery.tenant_key
                    }) {
                        return Ok(0);
                    }

                    attachment().update(values! { detached_at: now() }).await
                })
            })))
            .await
        }
    }

    /// Whether this record is attached to `tenant`.
    ///
    /// # Errors
    ///
    /// Returns an error when the model isn't registered, or the attachments can't be read.
    fn is_attached_to<T: Tenantable>(
        &self,
        tenant: &T,
    ) -> impl Future<Output = Result<bool>> + Send {
        let id = framework::key_text(self);
        let tenant = Entry::of(tenant);

        async move {
            crate::tenant::refuse_mid_rename(&tenant)?;
            let resource = registered::<Self>().await?;
            scope::central(async {
                let found: Vec<(String, String, String)> = db::table(TABLE)
                    .select(["resource_id", "tenant_id", "tenant_key"])
                    .filter(col("resource").eq(resource.name))
                    .filter(col("resource_id").eq(id.as_str()))
                    .filter(col("tenant_id").eq(tenant.id.as_str()))
                    .filter(col("detached_at").is_null())
                    .get()
                    .await?;

                Ok(found.iter().any(|(resource_id, tenant_id, tenant_key)| {
                    *resource_id == id && *tenant_id == tenant.id && *tenant_key == tenant.key
                }))
            })
            .await
        }
    }

    /// Returns the tenants this record is attached to.
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/sync.rs"));
    /// # impl Synced for User {
    /// #     type TenantModel = Member;
    /// #     fn columns() -> Columns<Self, Member> {
    /// #         Columns::linked_by(Member::user_id).column(User::name, Member::name)
    /// #     }
    /// # }
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # async fn example(user: User) -> laravel::Result<()> {
    /// let tenants: Vec<Tenant> = user.attached_tenants().await?;
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the model isn't registered, or the tenants can't be read.
    fn attached_tenants<T: Tenantable + FromRow>(
        &self,
    ) -> impl Future<Output = Result<Vec<T>>> + Send {
        let id = framework::key_text(self);

        async move {
            let resource = registered::<Self>().await?;
            scope::central(async {
                let rows: Vec<(String, String, String)> = db::table(TABLE)
                    .select(["resource_id", "tenant_id", "tenant_key"])
                    .filter(col("resource").eq(resource.name))
                    .filter(col("resource_id").eq(id.as_str()))
                    .filter(col("detached_at").is_null())
                    .get()
                    .await?;
                // Compared here too: MySQL's default collation, in a table made before 0.19, finds
                // `Ada`'s attachments for `ada`, and a tenant `abc` for `AbC`. Each attachment is
                // the tenant's with its primary key and the key it was made under.
                let attached: HashSet<(String, String)> = rows
                    .into_iter()
                    .filter(|(resource_id, _, _)| *resource_id == id)
                    .map(|(_, tenant_id, tenant_key)| (tenant_id, tenant_key))
                    .collect();
                let ids: HashSet<&String> =
                    attached.iter().map(|(tenant_id, _)| tenant_id).collect();
                let keys: Vec<<T as Model>::Key> =
                    ids.iter().filter_map(|id| parse_key(id)).collect();
                if keys.is_empty() {
                    return Ok(Vec::new());
                }

                let tenants = db::table(T::META.table)
                    .filter(col(T::META.key.name()).is_in(keys))
                    .get::<T>()
                    .await?;

                Ok(tenants
                    .into_iter()
                    .filter(|tenant| {
                        let entry = Entry::of(tenant);
                        // Not one whose key a rename in this task hasn't settled.
                        crate::tenant::refuse_mid_rename(&entry).is_ok()
                            && attached.contains(&(entry.id, entry.key))
                    })
                    .collect())
            })
            .await
        }
    }
}

/// Which column of a tenant's copy holds the central record's key, and which columns are copied.
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/sync.rs"));
/// # fn example() -> Columns<User, Member> {
/// Columns::linked_by(Member::user_id)
///     .column(User::name, Member::name)
///     .column(User::email, Member::email)
/// # }
/// # fn main() {}
/// ```
pub struct Columns<M: Model, N> {
    link: &'static str,
    pairs: Vec<(&'static str, &'static str)>,
    models: PhantomData<fn() -> (M, N)>,
}

impl<M: Model, N> Columns<M, N> {
    /// Names the column of the copy that holds the central record's primary key. Give it a
    /// unique index in your tenant migration.
    #[must_use]
    pub fn linked_by(column: Column<N, M::Key>) -> Self {
        Self {
            link: column.name(),
            pairs: Vec::new(),
            models: PhantomData,
        }
    }

    /// Copies the central record's `central` column into the copy's `tenant` column.
    #[must_use]
    pub fn column<T>(mut self, central: Column<M, T>, tenant: Column<N, T>) -> Self {
        self.pairs.push((central.name(), tenant.name()));
        self
    }
}

/// Defines the migration that creates the table recording which tenants each synced record
/// belongs to. Put it in a central migration of its own:
///
/// ```no_run
/// # use laravel::prelude::*;
/// // database/migrations/2026_12_02_000000_create_tenant_resources_table.rs
/// tenancy::sync::tables!();
/// # fn main() {}
/// ```
#[doc(hidden)]
#[macro_export]
macro_rules! __sync_tables {
    () => {
        pub async fn migrate(tx: &mut ::laravel::db::Transaction<'_>) -> ::laravel::Result<()> {
            $crate::sync::__create_tables(tx).await
        }
    };
}

#[doc(inline)]
pub use crate::__sync_tables as tables;

#[doc(hidden)]
pub async fn __create_tables(tx: &mut Transaction<'_>) -> Result<()> {
    // MySQL compares text without regard to case by default, and a tenant whose primary key is
    // `abc` would then be given the attachments a deleted tenant `AbC` left behind.
    let exact = match tx.driver() {
        Driver::MySql | Driver::MariaDb => " CHARACTER SET utf8mb4 COLLATE utf8mb4_bin",
        _ => "",
    };
    tx.query(AssertSqlSafe(format!(
        "CREATE TABLE tenant_resources (\
         resource varchar(64){exact} NOT NULL, \
         resource_id varchar(191){exact} NOT NULL, \
         tenant_id varchar(191){exact} NOT NULL, \
         tenant_key varchar(64){exact} NOT NULL, \
         synced_at bigint NULL, \
         detached_at bigint NULL, \
         PRIMARY KEY (resource, resource_id, tenant_id))"
    )))
    .statement()
    .await?;
    tx.query("CREATE INDEX tenant_resources_tenant_id_index ON tenant_resources (tenant_id)")
        .statement()
        .await
        .map(drop)
}

tokio::task_local! {
    /// Set while the package itself writes a tenant's copy, which the guards let through.
    static SYNCING: ();
}

fn syncing() -> bool {
    SYNCING.try_with(|()| ()).is_ok()
}

fn refused<M: Synced>(what: &str) -> laravel::Error {
    laravel::abort_with(
        403,
        format!(
            "`{copy}` is a copy of `{model}` that the central application keeps: {what}",
            copy = M::TenantModel::META.name,
            model = M::META.name,
        ),
    )
}

/// Refuses to create a copy outside syncing. Call it from the copy model's `Hooks::creating`, with
/// the central model as `M`:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/sync.rs"));
/// # impl Synced for User {
/// #     type TenantModel = Member;
/// #     fn columns() -> Columns<Self, Member> {
/// #         Columns::linked_by(Member::user_id).column(User::name, Member::name)
/// #     }
/// # }
/// # use laravel::model::{Draft, Changes};
/// # impl Member {
/// async fn creating(_: &mut Draft<Self>) -> laravel::Result<()> {
///     tenancy::sync::creating::<User>()
/// }
/// # }
/// # fn main() {}
/// ```
///
/// # Errors
///
/// Returns a `403`, unless the package is making the copy.
pub fn creating<M: Synced>() -> Result<()> {
    if syncing() {
        return Ok(());
    }

    Err(refused::<M>(&format!(
        "attach the `{}` to this tenant centrally instead",
        M::META.name
    )))
}

/// Refuses to change a copy's synced columns outside syncing. Call it from the copy model's
/// `Hooks::updating`:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/sync.rs"));
/// # impl Synced for User {
/// #     type TenantModel = Member;
/// #     fn columns() -> Columns<Self, Member> {
/// #         Columns::linked_by(Member::user_id).column(User::name, Member::name)
/// #     }
/// # }
/// # use laravel::model::{Draft, Changes};
/// # impl Member {
/// async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
///     tenancy::sync::updating::<User>(changes)
/// }
/// # }
/// # fn main() {}
/// ```
///
/// The copy's other columns, such as a tenant's own `role`, stay the tenant's to change.
///
/// # Errors
///
/// Returns a `403` when `changes` touch a synced column or the link, unless the package is
/// making the change.
pub fn updating<M: Synced>(changes: &Changes<M::TenantModel>) -> Result<()> {
    if syncing() {
        return Ok(());
    }
    let columns = M::columns();
    let synced = changes.columns().find(|changed| {
        *changed == columns.link || columns.pairs.iter().any(|(_, tenant)| tenant == changed)
    });

    match synced {
        Some(column) => Err(refused::<M>(&format!(
            "change `{column}` on the `{}` centrally instead",
            M::META.name
        ))),
        None => Ok(()),
    }
}

/// Refuses to delete a copy outside syncing. Call it from the copy model's `Hooks::deleting`:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/sync.rs"));
/// # impl Synced for User {
/// #     type TenantModel = Member;
/// #     fn columns() -> Columns<Self, Member> {
/// #         Columns::linked_by(Member::user_id).column(User::name, Member::name)
/// #     }
/// # }
/// # use laravel::model::{Draft, Changes};
/// # impl Member {
/// async fn deleting(&self) -> laravel::Result<()> {
///     tenancy::sync::deleting::<User>()
/// }
/// # }
/// # fn main() {}
/// ```
///
/// # Errors
///
/// Returns a `403`, unless the package is removing the copy.
pub fn deleting<M: Synced>() -> Result<()> {
    if syncing() {
        return Ok(());
    }

    Err(refused::<M>(&format!(
        "detach the `{}` from this tenant centrally instead",
        M::META.name
    )))
}

/// Records that may be resynced: a model, a list of them, or a query for them.
pub trait IntoResync<M> {
    #[doc(hidden)]
    fn __keys(self) -> Boxed<Vec<String>>;
}

impl<M: Synced> IntoResync<M> for &M {
    fn __keys(self) -> Boxed<Vec<String>> {
        let key = framework::key_text(self);

        Box::pin(async move { Ok(vec![key]) })
    }
}

impl<M: Synced> IntoResync<M> for &[M] {
    fn __keys(self) -> Boxed<Vec<String>> {
        let keys = self.iter().map(framework::key_text).collect();

        Box::pin(async move { Ok(keys) })
    }
}

impl<M: Synced> IntoResync<M> for &Vec<M> {
    fn __keys(self) -> Boxed<Vec<String>> {
        self.as_slice().__keys()
    }
}

impl<M: Synced> IntoResync<M> for Vec<M> {
    fn __keys(self) -> Boxed<Vec<String>> {
        self.as_slice().__keys()
    }
}

impl<M: Synced> IntoResync<M> for Builder<M> {
    fn __keys(self) -> Boxed<Vec<String>> {
        Box::pin(async move {
            // The model is pinned to the central connection, which the query already names.
            let rows = self.get().await?;

            Ok(rows.iter().map(framework::key_text).collect())
        })
    }
}

/// Copies `rows` to the tenants they're attached to again, after a write that fired no model
/// events: a query's `update` or `delete`, `update().quietly()`, `delete_quietly`, or raw SQL.
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/sync.rs"));
/// # impl Synced for User {
/// #     type TenantModel = Member;
/// #     fn columns() -> Columns<Self, Member> {
/// #         Columns::linked_by(Member::user_id).column(User::name, Member::name)
/// #     }
/// # }
/// # async fn example() -> laravel::Result<()> {
/// User::query().filter(User::team_id.eq(7)).update().plan("pro").await?;
///
/// tenancy::sync::resync(User::query().filter(User::team_id.eq(7))).await?;
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
///
/// A record that no longer exists has its copies removed.
///
/// # Errors
///
/// Returns an error when the model isn't registered, the records can't be read, or, outside a
/// transaction, a copy's job can't be dispatched.
pub async fn resync<M: Synced>(rows: impl IntoResync<M>) -> Result<()> {
    let resource = registered::<M>().await?;
    let keys = rows.__keys().await?;
    let deliveries = stale(resource.name, &keys).await?;

    dispatch_after_commit(deliveries, true).await
}

/// One tenant's copy of one record, to bring up to date.
#[derive(Debug, Clone)]
struct Delivery {
    resource: &'static str,
    resource_id: String,
    tenant_key: String,
    tenant_id: String,
}

impl Delivery {
    fn new(resource: &'static str, resource_id: String, tenant: &Entry) -> Self {
        Self {
            resource,
            resource_id,
            tenant_key: tenant.key.clone(),
            tenant_id: tenant.id.clone(),
        }
    }

    fn job(&self) -> SyncCopy {
        SyncCopy {
            resource: self.resource.to_owned(),
            resource_id: self.resource_id.clone(),
            tenant_key: self.tenant_key.clone(),
            tenant_id: self.tenant_id.clone(),
        }
    }
}

/// Brings one tenant's copy of one record up to date, for the record's tenant alone.
///
/// It carries only keys, so the job's payload holds no tenant's data, and reads the central record
/// when it runs, so a late or repeated job still leaves the copy right.
#[derive(Queueable)]
pub(crate) struct SyncCopy {
    resource: String,
    resource_id: String,
    tenant_key: String,
    tenant_id: String,
}

#[job(name = "tenancy.sync.v1", tries = 3, backoff = [10.seconds(), 1.minutes()])]
impl SyncCopy {
    async fn handle(self) -> Result<()> {
        let tenancy = Tenancy::resolve().await;
        let resource = tenancy.resource(&self.resource)?;

        // On the heap, as `deliver` explains.
        Box::pin(reconcile(
            &tenancy,
            resource,
            &self.tenant_key,
            &self.tenant_id,
            &self.resource_id,
        ))
        .await
    }
}

/// A model registered with `TenancyServiceProvider::sync`, behind functions that don't name it.
#[derive(Clone, Copy)]
pub(crate) struct Resource {
    /// The central model's table, which names its records in the table of attachments.
    pub name: &'static str,
    pub model: &'static str,
    pub type_id: fn() -> TypeId,
    /// Checks the model's declaration, at boot.
    pub check: fn(&Tenancy) -> Result<()>,
    /// Listens for the model's updates and deletes.
    pub listen: fn(&mut Dispatcher),
    /// Brings the current tenant's copy of the record up to date: writes these synced columns,
    /// when `Some`, or removes it.
    copy: fn(String, Option<SyncedValues>) -> Boxed<()>,
    /// The keys of the records the current tenant has copies of.
    copies: fn() -> Boxed<Vec<String>>,
    /// The central record's synced columns, by the copy's column names, or `None` when it doesn't
    /// exist. Runs on the caller's central connection.
    read: fn(String) -> Boxed<Option<SyncedValues>>,
}

/// A central record's synced values, by the copy's column names.
type SyncedValues = Vec<(&'static str, Value<'static>)>;

impl Resource {
    pub(crate) fn of<M: Synced>() -> Self {
        Self {
            name: M::META.table,
            model: M::META.name,
            type_id: TypeId::of::<M>,
            check: check::<M>,
            listen: listen::<M>,
            copy: |id, values| Box::pin(copy::<M>(id, values)),
            copies: || Box::pin(copies::<M>()),
            read: |id| Box::pin(read::<M>(id)),
        }
    }
}

/// Fails the boot when `M` or its copy are declared in a way that would put a copy in the wrong
/// place, or copy the wrong columns.
fn check<M: Synced>(tenancy: &Tenancy) -> Result<()> {
    let (central, _) = &tenancy.central;
    let copy = M::TenantModel::META;
    let columns = M::columns();
    let fail = |message: String| Err(laravel::Error::msg(message));

    if M::META.connection != Some(central.as_str()) {
        return fail(format!(
            "`{model}` is synced to tenants from the central database, so it belongs there: declare it with \
             `#[model(connection = \"{central}\")]`",
            model = M::META.name,
        ));
    }
    if let Some(connection) = copy.connection {
        return fail(format!(
            "`{copy}` is each tenant's copy of `{model}`, so it must follow the tenant: remove \
             `connection = \"{connection}\"` from its `#[model]`",
            copy = copy.name,
            model = M::META.name,
        ));
    }
    if columns.pairs.is_empty() {
        return fail(format!(
            "`{model}` is synced, but `Synced::columns` copies no columns: add them with `.column(..)`",
            model = M::META.name,
        ));
    }
    let key = copy.key.name();
    let mut seen = HashSet::new();
    for (_, tenant) in &columns.pairs {
        if *tenant == key || *tenant == columns.link {
            return fail(format!(
                "`Synced::columns` for `{model}` copies into `{copy}::{tenant}`, which is its key or the link: \
                 only copy ordinary columns",
                model = M::META.name,
                copy = copy.name,
            ));
        }
        if !seen.insert(*tenant) {
            return fail(format!(
                "`Synced::columns` for `{model}` copies into `{copy}::{tenant}` twice",
                model = M::META.name,
                copy = copy.name,
            ));
        }
    }
    if columns.link == key {
        return fail(format!(
            "`{copy}` links to `{model}` by its own key: link it by a column of its own, such as `{}_id`",
            M::META.table.trim_end_matches('s'),
            copy = copy.name,
            model = M::META.name,
        ));
    }

    Ok(())
}

/// The key of a record, as the table of attachments keeps it.
fn key_of<M: Synced>(model: &M) -> String {
    framework::key_text(model)
}

/// Listens for `M`'s updates and deletes, which every attached tenant's copy follows.
fn listen<M: Synced>(events: &mut Dispatcher) {
    // At dispatch, inside the write's transaction: the attachments are marked out of date with
    // the write, and roll back with it. The copies are brought up to date once it commits.
    events.listen_at_dispatch(|event: Event<Updated<M>>| {
        let columns = M::columns();
        let copied = event
            .changes
            .columns()
            .any(|changed| columns.pairs.iter().any(|(central, _)| *central == changed));
        let key = key_of(&event.model);

        // On the heap, as `deliver` explains: the listener runs inside the caller's write, which
        // may be deep in tenants' work already.
        Box::pin(async move {
            if !copied {
                return Ok(());
            }
            let deliveries = stale(M::META.table, &[key]).await?;

            // The record is saved whatever happens to its copies, so a copy that can't be
            // queued is reported, and `tenants:sync` makes it later.
            dispatch_after_commit(deliveries, false).await
        })
    });
    events.listen_at_dispatch(|event: Event<Deleted<M>>| {
        let key = key_of(&event.model);

        Box::pin(async move {
            let tenancy = Tenancy::resolve().await;
            let deliveries = scope::central(async {
                // Read from the writer and locked until they're ended: a replica that's behind
                // would miss an attachment made a moment ago, and leave its copy in place.
                db::transaction(async |_| {
                    // Only the record's own attachments end, each by its primary key: MySQL's
                    // default collation, in a table made before 0.19, would also end record
                    // `abc`'s with a filter on `AbC`, and remove copies of a record that's still
                    // there.
                    let own = async |lock: bool| -> Result<Vec<Delivery>> {
                        Ok(attachments(M::META.table, std::slice::from_ref(&key), lock)
                            .await?
                            .into_iter()
                            .filter(|delivery| delivery.resource_id == key)
                            .collect())
                    };
                    // Each tenant's row, then its provisioning's, is locked before its
                    // attachment, the order opening a tenant locks them in, so neither waits on
                    // the other.
                    let mut tenants: Vec<String> = own(false)
                        .await?
                        .into_iter()
                        .map(|delivery| delivery.tenant_id)
                        .collect();
                    tenants.sort();
                    tenants.dedup();
                    let mut noted = HashMap::new();
                    for tenant in tenants {
                        let note = crate::provisioning::lock_for_change(&tenancy, &tenant).await?;
                        noted.insert(tenant, note);
                    }
                    let deliveries = own(true).await?;
                    for delivery in &deliveries {
                        let ended = db::table(TABLE)
                            .filter(col("resource").eq(M::META.table))
                            .filter(col("resource_id").eq(delivery.resource_id.as_str()))
                            .filter(col("tenant_id").eq(delivery.tenant_id.as_str()))
                            .filter(col("detached_at").is_null())
                            .update(values! { detached_at: now() })
                            .await?;
                        if ended == 0 {
                            continue;
                        }
                        // Attached since the first read: locked now.
                        if !noted.contains_key(&delivery.tenant_id) {
                            let note =
                                crate::provisioning::lock_for_change(&tenancy, &delivery.tenant_id)
                                    .await?;
                            noted.insert(delivery.tenant_id.clone(), note);
                        }
                        if let Some(note) = noted.get(&delivery.tenant_id) {
                            note.record().await?;
                        }
                    }

                    Ok(deliveries)
                })
                .await
            })
            .await?;

            dispatch_after_commit(deliveries, false).await
        })
    });
}

/// Marks the attachments of the records `keys` out of date, and returns them.
async fn stale(resource: &'static str, keys: &[String]) -> Result<Vec<Delivery>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }

    // MySQL's default collation, in a table made before 0.19, marks record `abc`'s attachments
    // for `AbC` too, and they're delivered with these: a copy brought up to date that was right
    // already.
    scope::central(async {
        db::table(TABLE)
            .filter(col("resource").eq(resource))
            .filter(col("resource_id").is_in(keys))
            .filter(col("detached_at").is_null())
            .update(values! { synced_at: Option::<i64>::None })
            .await?;

        attachments(resource, keys, false).await
    })
    .await
}

/// Every attachment of the records `keys`, detached or not, read from the writer, so one made a
/// moment ago isn't missed, and with `lock`, locked until the transaction ends.
async fn attachments(resource: &'static str, keys: &[String], lock: bool) -> Result<Vec<Delivery>> {
    let query = db::table(TABLE)
        .select(["resource_id", "tenant_key", "tenant_id"])
        .filter(col("resource").eq(resource))
        .filter(col("resource_id").is_in(keys))
        .use_write_connection();
    let rows: Vec<(String, String, String)> = if lock {
        query.lock_for_update().get().await?
    } else {
        query.get().await?
    };

    Ok(rows
        .into_iter()
        .map(|(resource_id, tenant_key, tenant_id)| Delivery {
            resource,
            resource_id,
            tenant_key,
            tenant_id,
        })
        .collect())
}

/// Queues a job for each delivery once the current transaction commits, or now.
///
/// Errors are returned when the jobs are queued now and `returned` is set, and reported
/// otherwise: a transaction that has committed can't be undone by them.
async fn dispatch_after_commit(deliveries: Vec<Delivery>, returned: bool) -> Result<()> {
    if deliveries.is_empty() {
        return Ok(());
    }

    // Registered in the central context, so the jobs wait for a central transaction, never a
    // tenant's, and carry no tenant of the caller's.
    Box::pin(scope::central(after_commit_or_report(
        returned,
        move || async move {
            // On a task of its own, which starts from the top of a thread's stack: with a `sync`
            // queue, each job runs right here, inside the write that fired the event, and that can
            // be deep in other work already. The task shares this context, which has no
            // transaction: this runs after the commit, or where there's none.
            let dispatched = laravel::task::spawn(async move {
                let mut first = None;
                for delivery in &deliveries {
                    if let Err(error) = delivery.job().dispatch().await {
                        first.get_or_insert(error);
                    }
                }

                first.map_or(Ok(()), Err)
            })
            .await;

            dispatched.unwrap_or_else(|error| {
                Err(laravel::Error::msg(format!("syncing stopped: {error}")))
            })
        },
    )))
    .await
}

/// Records a change to an attachment with `record`, which returns how many it changed, and
/// brings the copy up to date. Runs in the central context.
///
/// Outside a transaction, the two are one piece of work: when the copy can't be brought up to
/// date, the change isn't kept either, and the error is returned. Inside one, the copy follows
/// once the transaction commits, and a copy that can't be made then is left to a job.
async fn change(delivery: Delivery, record: fn(Delivery) -> Boxed<u64>) -> Result<u64> {
    // Asked of the central connection, which `change` runs on and records the attachment on. A
    // transaction open on another connection, such as a tenant's, isn't this one's to join.
    if db::in_transaction()? {
        let tenancy = Tenancy::resolve().await;
        let noted = crate::provisioning::lock_for_change(&tenancy, &delivery.tenant_id).await?;
        let changed = record(delivery.clone()).await?;
        if changed > 0 {
            // Recorded with the change, as the delivery after the commit may never come.
            noted.record().await?;
            db::after_commit(move || async move {
                if let Err(error) = deliver(&delivery).await {
                    laravel::report(error);
                    // The job tries again, with a backoff, and lands in `failed_jobs` if the
                    // tenant's database stays out of reach.
                    if let Err(error) = delivery.job().dispatch().await {
                        laravel::report(error);
                    }
                }

                Ok(())
            })
            .await?;
        }

        return Ok(changed);
    }

    // On a task of its own, which starts from the top of a thread's stack: the copy is made
    // inside this transaction, a central context, and the tenant's, and the caller may be deep in
    // other work already. The task shares the caller's context, which has no transaction open.
    let changed = laravel::task::spawn(async move {
        // Held until the copy is made, so the pool it opened stays open for it.
        let _bound = prebind(&delivery).await;
        db::transaction(async |_| {
            // Recorded with the change as inside a caller's transaction: the delivery below
            // finds no tenant when the one it was made for has another key now, and a tenant
            // given its key back later would otherwise open with the copy.
            let tenancy = Tenancy::resolve().await;
            let noted = crate::provisioning::lock_for_change(&tenancy, &delivery.tenant_id).await?;
            let changed = record(delivery.clone()).await?;
            if changed > 0 {
                noted.record().await?;
                deliver(&delivery).await?;
            }

            Ok(changed)
        })
        .await
    })
    .await;

    changed.unwrap_or_else(|error| Err(laravel::Error::msg(format!("syncing stopped: {error}"))))
}

/// Binds the delivery's tenant before the central transaction that records the change opens, so
/// the slow part of binding, the tenant's checks and any wait for room under
/// `TENANCY_MAX_OPEN_TENANTS`, happens without the central database's write lock held. The copy
/// binds again inside, and finds this pool open and checked; who the tenant is and whether it's
/// attached are still decided there, under the attachment's lock.
///
/// `None` when the tenant can't be bound now, which the copy finds out again, and decides about.
async fn prebind(delivery: &Delivery) -> Option<scope::Bound> {
    let tenancy = Tenancy::resolve().await;
    // From the writer: a replica that's behind a move would bind the tenant's old database, and
    // replace the pool work already bound to the tenant is using.
    let tenant = (tenancy.catalog.keyed)(delivery.tenant_key.clone())
        .await
        .ok()?
        .into_iter()
        .next()?;
    if !scope::same_id(&delivery.tenant_id, &tenant.id, tenant.ulid) {
        return None;
    }

    tenancy.bound(&tenant).await.ok()
}

/// Brings one tenant's copy of one record up to date, now.
async fn deliver(delivery: &Delivery) -> Result<()> {
    let tenancy = Tenancy::resolve().await;
    let resource = tenancy.resource(delivery.resource)?;

    // On the heap: syncing nests a transaction, a central context, and a tenant's, and the
    // futures of a few of those, held inline, outgrow a thread's stack.
    Box::pin(reconcile(
        &tenancy,
        resource,
        &delivery.tenant_key,
        &delivery.tenant_id,
        &delivery.resource_id,
    ))
    .await
}

/// Runs `work` once the current transaction commits, or now when there's none.
///
/// When it runs now, its error is returned if `returned` is set, and reported otherwise. When it
/// runs after a commit, its error is always reported: the transaction's other after-commit work,
/// such as another package's, mustn't be stopped by one tenant's database being down.
async fn after_commit_or_report<F, Fut>(returned: bool, work: F) -> Result<()>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    let registered = Arc::new(AtomicBool::new(false));
    let failed: Arc<Mutex<Option<laravel::Error>>> = Arc::default();

    db::after_commit({
        let registered = Arc::clone(&registered);
        let failed = Arc::clone(&failed);
        move || async move {
            if let Err(error) = work().await {
                if returned && !registered.load(Ordering::SeqCst) {
                    *failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
                } else {
                    laravel::report(error);
                }
            }

            Ok(())
        }
    })
    .await?;
    registered.store(true, Ordering::SeqCst);

    let failed = failed.lock().unwrap_or_else(PoisonError::into_inner).take();
    failed.map_or(Ok(()), Err)
}

/// Brings `tenant`'s copy of the record `resource_id` up to date: copies the record while it's
/// attached and exists, and removes the copy otherwise.
async fn reconcile(
    tenancy: &Tenancy,
    resource: Resource,
    tenant_key: &str,
    tenant_id: &str,
    resource_id: &str,
) -> Result<()> {
    reconcile_at(tenancy, resource, tenant_key, tenant_id, resource_id, None).await
}

/// As [`reconcile`]. With `checked`, the tenant must still be as it was when it was checked,
/// under the same key and at the same database, or it's an error: a copy put right somewhere
/// else, or not at all, leaves the checked database's as it was, which the check would then
/// open the tenant with.
async fn reconcile_at(
    tenancy: &Tenancy,
    resource: Resource,
    tenant_key: &str,
    tenant_id: &str,
    resource_id: &str,
    checked: Option<&Entry>,
) -> Result<()> {
    let found = identify(tenancy, tenant_key, tenant_id).await?;
    if let Some(checked) = checked {
        let same = found
            .as_ref()
            .is_some_and(|tenant| checked.same_target(tenant));
        if !same {
            return Err(moved_while_checked(checked));
        }
    }
    let Some(tenant) = found else {
        return Ok(());
    };
    // A torn-down tenant's copies are obsolete: its teardown removes its attachments, and until
    // then it's skipped, so it holds up no other tenant's copy.
    if crate::lifecycle::is_closed(tenancy, &tenant).await? {
        return Ok(());
    }
    // With provisioning, a tenant that isn't ready yet is brought up to date as soon as its
    // database is built, and otherwise when its provisioning builds it.
    let Some(tenant) = crate::provisioning::for_sync(tenancy, tenant).await? else {
        return match checked {
            Some(checked) => Err(moved_while_checked(checked)),
            None => Ok(()),
        };
    };
    let bound = tenancy.bound(&tenant).await?;

    Box::pin(scope::central(async {
        // The attachment stays locked until the copy matches it, so two runs for one copy, such
        // as a job and a detach, take turns. Otherwise one could bring back a copy the other has
        // just removed. The copy is written on the tenant's own connection, outside this
        // transaction.
        db::transaction(async |_| {
            let rows: Vec<(String, String, String, Option<i64>)> = db::table(TABLE)
                .select(["resource_id", "tenant_id", "tenant_key", "detached_at"])
                .filter(col("resource").eq(resource.name))
                .filter(col("resource_id").eq(resource_id))
                .filter(col("tenant_id").eq(tenant_id))
                .lock_for_update()
                .get()
                .await?;
            // Only this tenant's own attachment counts, made under its key. MySQL's default
            // collation, in a table made before 0.19, also finds the one a deleted tenant `AbC`
            // left behind for `abc`.
            let detached: Vec<Option<i64>> = rows
                .into_iter()
                .filter(|(found, id, key, _)| {
                    found == resource_id && id == tenant_id && *key == tenant.key
                })
                .map(|(_, _, _, detached)| detached)
                .collect();
            let attached = matches!(detached.as_slice(), [None]);
            // Read here, on the connection that holds the lock, so a copy never needs a second
            // central connection while it waits for its tenant's. With one connection, as in a
            // test that refreshes the database, a second one would never come.
            let values = if attached {
                (resource.read)(resource_id.to_owned()).await?
            } else {
                None
            };
            let exists = values.is_some();

            let id = resource_id.to_owned();
            Box::pin(scope::enter(
                bound.clone(),
                SYNCING.scope((), (resource.copy)(id, values)),
            ))
            .await?;

            let attachment = db::table(TABLE)
                .filter(col("resource").eq(resource.name))
                .filter(col("resource_id").eq(resource_id))
                .filter(col("tenant_id").eq(tenant_id))
                .filter(col("tenant_key").eq(tenant.key.as_str()));
            // Another tenant's attachment, found by a lookup that ignores case, is left alone.
            if exists {
                attachment.update(values! { synced_at: now() }).await?;
            } else if !detached.is_empty() {
                attachment.delete().await?;
            }

            Ok(())
        })
        .await
    }))
    .await
}

/// The error for a tenant whose copies were being put right where it was checked, and that
/// moved, was renamed, or was deleted meanwhile. Nothing opens it, and checking it again puts
/// them right where it is then.
fn moved_while_checked(tenant: &Entry) -> laravel::Error {
    laravel::Error::msg(format!(
        "the tenant `{}` changed while its synced copies were put right, so they may not be: \
         try again",
        tenant.key
    ))
}

/// The tenant an attachment names: by its key, or by its primary key when its key has changed
/// since. `None` when it no longer exists, and its attachments are then forgotten.
///
/// A later tenant given a deleted tenant's key has another primary key, so it's never mistaken
/// for the tenant the attachment was made for, and no database is touched for it. Both lookups
/// read from the writer, since a replica that's behind would have a tenant signed up a moment
/// ago missing, and its attachments forgotten. The tenant found by its primary key must have
/// that very primary key: MySQL can answer a lookup of `AbC` with a later tenant's `abc`.
async fn identify(tenancy: &Tenancy, key: &str, id: &str) -> Result<Option<Entry>> {
    let by_key = (tenancy.catalog.keyed)(key.to_owned()).await?;
    if let Some(tenant) = by_key
        .into_iter()
        .find(|tenant| scope::same_id(id, &tenant.id, tenant.ulid))
    {
        return Ok(Some(tenant));
    }

    let tenant = (tenancy.catalog.fresh_by_id)(id.to_owned())
        .await?
        .filter(|tenant| scope::same_id(id, &tenant.id, tenant.ulid));
    if tenant.is_none() {
        forget_left(tenancy, id, key).await?;
    }
    // A tenant with the primary key under another key: renamed without `rename`, or given the
    // primary key of a tenant removed without its model's events. An attachment follows a rename
    // only when `rename` makes it, so this one is no one's.

    Ok(None)
}

/// Forgets the attachments made for the tenant whose primary key is `id` under the key `key`,
/// once no tenant has that primary key: what a delivery for a deleted tenant finds. Only those,
/// and only while no tenant has the primary key, with its row's place locked: a tenant given the
/// primary key since keeps the attachments made for it.
async fn forget_left(tenancy: &Tenancy, id: &str, key: &str) -> Result<()> {
    let locked_by_id = tenancy.catalog.locked_by_id.clone();
    scope::central(async {
        db::transaction(async |_| {
            let current = locked_by_id(id.to_owned())
                .await?
                .filter(|current| scope::same_id(id, &current.id, current.ulid));
            if current.is_some() {
                return Ok(());
            }
            let rows: Vec<(String, String, String, String)> = db::table(TABLE)
                .select(["resource", "resource_id", "tenant_id", "tenant_key"])
                .filter(col("tenant_id").eq(id))
                .filter(col("tenant_key").eq(key))
                .use_write_connection()
                .lock_for_update()
                .get()
                .await?;
            for (resource, resource_id, _, _) in rows
                .iter()
                .filter(|(_, _, found_id, found_key)| found_id == id && found_key == key)
            {
                db::table(TABLE)
                    .filter(col("resource").eq(resource.as_str()))
                    .filter(col("resource_id").eq(resource_id.as_str()))
                    .filter(col("tenant_id").eq(id))
                    .filter(col("tenant_key").eq(key))
                    .delete()
                    .await?;
            }

            Ok(())
        })
        .await
    })
    .await
}

/// An attachment as `follow_rename` reads it: its resource, record, tenant's primary key and
/// key, and when it was synced and detached.
type Attachment = (String, String, String, String, Option<i64>, Option<i64>);

/// Whether an attachment is recorded for the primary key `id` under `key`, though the tenant
/// with that primary key is `previous`: one a tenant removed without its model's events left,
/// which a rename to `key` would hand to the tenant. Locked until the caller's transaction ends.
pub(crate) async fn claims(id: &str, previous: &str, key: &str) -> Result<bool> {
    let rows: Vec<(String, String)> = scope::central(async {
        db::table(TABLE)
            .select(["tenant_id", "tenant_key"])
            .filter(col("tenant_id").eq(id))
            .use_write_connection()
            .lock_for_update()
            .get()
            .await
    })
    .await?;

    // Compared exactly: MySQL's default collation, in a table made before 0.19, also finds a
    // tenant `AbC`'s for `abc`.
    Ok(rows.iter().any(|(tenant_id, tenant_key)| {
        tenant_id == id && tenant_key != previous && tenant_key == key
    }))
}

/// Gives the attachments of the tenant whose primary key is `id`, made under the key `previous`
/// that [`rename`](crate::TenantOperations::rename) found its row locked with, its new key `key`,
/// in the central transaction that renames it. Attachments under any other key, as ones left by
/// a tenant removed without its model's events, stay no one's.
///
/// A change to an attachment made earlier in that transaction is delivered under the key the
/// tenant had, which no longer finds it once the rename commits. So each attachment whose copy
/// isn't in place yet is delivered again, under the new key, once the transaction commits.
pub(crate) async fn follow_rename(id: &str, previous: &str, key: &str) -> Result<()> {
    if previous == key {
        return Ok(());
    }
    let tenancy = Tenancy::resolve().await;
    let deliveries = scope::central(async {
        let rows: Vec<Attachment> = db::table(TABLE)
            .select([
                "resource",
                "resource_id",
                "tenant_id",
                "tenant_key",
                "synced_at",
                "detached_at",
            ])
            .filter(col("tenant_id").eq(id))
            .use_write_connection()
            .lock_for_update()
            .get()
            .await?;
        let mut deliveries = Vec::new();
        // Only the tenant's own, made under its previous key, compared exactly: MySQL's default
        // collation, in a table made before 0.19, also finds a tenant `AbC`'s for `abc`, and takes
        // `Acme` for `acme`. Each is written by its primary key, which finds that one row whatever
        // the collation.
        for (resource, resource_id, tenant_id, tenant_key, synced_at, detached_at) in rows {
            if tenant_id != id || tenant_key != previous {
                continue;
            }
            db::table(TABLE)
                .filter(col("resource").eq(resource.as_str()))
                .filter(col("resource_id").eq(resource_id.as_str()))
                .filter(col("tenant_id").eq(tenant_id.as_str()))
                .update(values! { tenant_key: key })
                .await?;
            if synced_at.is_some() && detached_at.is_none() {
                continue;
            }
            // A resource no longer registered has no copies to bring up to date.
            if let Ok(registered) = tenancy.resource(&resource) {
                deliveries.push(Delivery {
                    resource: registered.name,
                    resource_id,
                    tenant_key: key.to_owned(),
                    tenant_id,
                });
            }
        }

        Ok::<_, laravel::Error>(deliveries)
    })
    .await?;

    dispatch_after_commit(deliveries, false).await
}

/// The synced columns of the central record `id`, by the copy's column names, or `None` when it
/// doesn't exist. Runs in the central context.
async fn read<M: Synced>(id: String) -> Result<Option<SyncedValues>> {
    let Some(key) = parse_key::<M::Key>(&id) else {
        return Ok(None);
    };
    let Some(record) = db::table(M::META.table)
        .filter(col(M::META.key.name()).eq(key))
        .first::<M>()
        .await?
    else {
        return Ok(None);
    };
    // Only the very record: MySQL's default collation answers a lookup of `x1` with `X1`, a
    // different record, whose columns would then be copied in for `x1`'s.
    if !scope::same_id(
        &id,
        &framework::key_text(&record),
        framework::keyed_by_ulid::<M>(),
    ) {
        return Ok(None);
    }

    Ok(Some(
        M::columns()
            .pairs
            .iter()
            .map(|(central, tenant)| (*tenant, value_of(&record, central)))
            .collect(),
    ))
}

/// Writes `values`, read from the central record `id`, to the current tenant's copy, or removes
/// the copy when there are none. Runs as the tenant.
async fn copy<M: Synced>(id: String, values: Option<SyncedValues>) -> Result<()> {
    let columns = M::columns();
    let Some(key) = parse_key::<M::Key>(&id) else {
        return Ok(());
    };
    let copies = M::TenantModel::META;

    let Some(values) = values else {
        let found: Vec<M::TenantModel> = db::table(copies.table)
            .filter(col(columns.link).eq(key))
            .get()
            .await?;
        for found in found {
            M::remove(found).await?;
        }

        return Ok(());
    };

    // On MySQL, an upsert without a unique index on the link would add a copy on every sync.
    linked_uniquely(copies.table, columns.link).await?;
    let existing: Option<M::TenantModel> = db::table(copies.table)
        .filter(col(columns.link).eq(key.clone()))
        .first()
        .await?;

    let now = laravel::now().timestamp();
    let mut row = Values::new().set(columns.link, key);
    let mut updates = Vec::new();
    for (tenant, value) in values {
        row = row.set(tenant, value);
        updates.push(tenant);
    }
    if let Some(created) = &copies.created_at {
        row = row.set(created.name, now);
    }
    if let Some(updated) = &copies.updated_at {
        row = row.set(updated.name, now);
        updates.push(updated.name);
    }

    db::table(copies.table)
        .upsert(row, [columns.link], updates)
        .await?;

    match existing {
        Some(existing) => M::restore(existing).await,
        None => Ok(()),
    }
}

/// Fails unless `table` has a unique index on just `link`. Each tenant connection is checked once.
async fn linked_uniquely(table: &'static str, link: &'static str) -> Result<()> {
    let tenancy = Tenancy::resolve().await;
    let connection = db::manager().default_connection_name();
    let checked = format!("{connection}.{table}.{link}");
    if tenancy
        .linked
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&checked)
    {
        return Ok(());
    }

    if !db::connection(&connection)?
        .schema()
        .has_unique(table, [link])
        .await?
    {
        return Err(laravel::Error::msg(format!(
            "`{table}.{link}` links each copy to its central record, so it needs a unique index of \
                 its own: add `table.unique(\"{link}\")` to your tenant migration"
        )));
    }
    tenancy
        .linked
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(checked);

    Ok(())
}

/// The keys of the records the current tenant has copies of. Runs as the tenant.
async fn copies<M: Synced>() -> Result<Vec<String>> {
    let columns = M::columns();
    let keys: Vec<M::Key> = db::table(M::TenantModel::META.table)
        .pluck(columns.link)
        .await?;

    Ok(keys.iter().map(ToString::to_string).collect())
}

/// `record`'s value for `column`.
fn value_of<M: Model>(record: &M, column: &str) -> Value<'static> {
    M::META
        .columns
        .iter()
        .find(|field| field.name == column)
        .map_or(Value::Text(None), |field| {
            (field.value)(record).into_owned()
        })
}

/// The registration of `M`.
async fn registered<M: Synced>() -> Result<Resource> {
    let tenancy = Tenancy::resolve().await;

    tenancy
        .synced
        .iter()
        .find(|resource| (resource.type_id)() == TypeId::of::<M>())
        .copied()
        .ok_or_else(|| {
            laravel::Error::msg(format!(
                "`{model}` isn't synced: add `.sync::<{model}>()` to `TenancyServiceProvider`",
                model = M::META.name
            ))
        })
}

/// Brings every copy in `tenant` up to date, for `tenants:sync` and `tenants:migrate-fresh`, and
/// returns how many records it has copies of. It's an error if the tenant moves, is renamed, or
/// is deleted meanwhile, so whoever checks it, such as `provisioning:adopt`, doesn't go on as if
/// the copies where it was checked were right.
pub(crate) async fn sync_tenant(
    tenancy: &Tenancy,
    tenant: &Entry,
    resources: &[Resource],
) -> Result<usize> {
    let mut synced = 0;
    for resource in resources {
        // Inside `central`: a query takes its connection when its last method, such as `get`, is
        // called, not when it's awaited.
        // From the writer, so an attachment made a moment ago isn't missed.
        let rows: Vec<(String, String, String, Option<i64>)> = scope::central(async {
            db::table(TABLE)
                .select(["resource_id", "tenant_id", "tenant_key", "detached_at"])
                .filter(col("resource").eq(resource.name))
                .filter(col("tenant_id").eq(tenant.id.as_str()))
                .use_write_connection()
                .get()
                .await
        })
        .await?;
        // Only the tenant's own attachments, made under its key. MySQL's default collation, in a
        // table made before 0.19, also finds those a deleted tenant `AbC` left behind for `abc`.
        let attached: Vec<(String, Option<i64>)> = rows
            .into_iter()
            .filter(|(_, id, key, _)| *id == tenant.id && *key == tenant.key)
            .map(|(resource_id, _, _, detached)| (resource_id, detached))
            .collect();
        for (resource_id, _) in &attached {
            reconcile_at(
                tenancy,
                *resource,
                &tenant.key,
                &tenant.id,
                resource_id,
                Some(tenant),
            )
            .await?;
        }
        synced += attached
            .iter()
            .filter(|(_, detached)| detached.is_none())
            .count();

        // Copies no attachment accounts for, such as ones a tenant made with a query, are removed.
        // Each is reconciled like any other, with its attachment locked, so a record attached
        // since the attachments were read above keeps the copy it was just given.
        let bound = tenancy.bound(tenant).await?;
        let known: HashSet<&str> = attached.iter().map(|(id, _)| id.as_str()).collect();
        let copies = scope::enter(bound, (resource.copies)()).await?;
        for orphan in copies.iter().filter(|id| !known.contains(id.as_str())) {
            reconcile_at(
                tenancy,
                *resource,
                &tenant.key,
                &tenant.id,
                orphan,
                Some(tenant),
            )
            .await?;
        }
    }

    Ok(synced)
}

/// Whether the tenant has an attachment of a registered resource whose copy isn't in place yet:
/// one never synced, or one detached whose copy hasn't been removed. Called inside a central
/// transaction, it locks every attachment the tenant has of those resources until the
/// transaction ends, so none is detached between this answer and what the transaction does
/// with it.
pub(crate) async fn outstanding(tenant: &Entry, resources: &[Resource]) -> Result<bool> {
    let names: Vec<&str> = resources.iter().map(|resource| resource.name).collect();
    if names.is_empty() {
        return Ok(false);
    }
    let rows: Vec<(String, String, Option<i64>, Option<i64>)> = scope::central(async {
        db::table(TABLE)
            .select(["tenant_id", "tenant_key", "synced_at", "detached_at"])
            .filter(col("tenant_id").eq(tenant.id.as_str()))
            .filter(col("resource").is_in(names))
            .use_write_connection()
            .lock_for_update()
            .get()
            .await
    })
    .await?;

    // Only the tenant's own, under its key. MySQL's default collation, in a table made before
    // 0.19, also finds a deleted tenant `AbC`'s for `abc`.
    Ok(rows.iter().any(|(id, key, synced_at, detached_at)| {
        *id == tenant.id && *key == tenant.key && (synced_at.is_none() || detached_at.is_some())
    }))
}

/// Forgets the attachments of the tenant whose primary key is `id`, once it's deleted.
pub(crate) async fn forget_tenant(id: String) -> Result<()> {
    // In the transaction the tenant is created in, whatever tenant or connection the caller is
    // on, so it goes with that transaction and needs no second central connection.
    Box::pin(scope::central_read(async {
        // One at a time, by the whole primary key, and only the tenant's own: MySQL's default
        // collation, in a table made before 0.19, would have `AbC`'s delete take `abc`'s
        // attachments too. Its primary key then holds one row per record for both.
        // Locked, which reads what's committed now: under MySQL's repeatable read, an ordinary
        // read in the deleting transaction would answer from its snapshot, and miss an
        // attachment made since, which a tenant given the primary key would then inherit.
        let rows: Vec<(String, String, String)> = db::table(TABLE)
            .select(["resource", "resource_id", "tenant_id"])
            .filter(col("tenant_id").eq(id.as_str()))
            .use_write_connection()
            .lock_for_update()
            .get()
            .await?;
        for (resource, resource_id, _) in rows.iter().filter(|(_, _, found)| *found == id) {
            db::table(TABLE)
                .filter(col("resource").eq(resource.as_str()))
                .filter(col("resource_id").eq(resource_id.as_str()))
                .filter(col("tenant_id").eq(id.as_str()))
                .delete()
                .await?;
        }

        Ok(())
    }))
    .await?
}

/// Parses a key the table of attachments keeps as text.
pub(crate) fn parse_key<K: DeserializeOwned>(text: &str) -> Option<K> {
    serde_json::from_value(serde_json::Value::String(text.to_owned()))
        .ok()
        .or_else(|| serde_json::from_str(text).ok())
}

fn now() -> i64 {
    laravel::now().timestamp().as_second()
}

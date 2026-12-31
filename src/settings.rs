//! Settings of each tenant's own, such as its plan or its brand colour, kept in your central
//! database without a column for each.
//!
//! Turn them on with [`settings`](crate::TenancyServiceProvider::settings), and keep them in a
//! table made by a central migration that holds only [`table!`]:
//!
//! ```no_run
//! # use laravel::prelude::*;
//! // database/migrations/2026_12_14_000000_create_tenant_settings_table.rs
//! tenancy::settings::table!();
//! # fn main() {}
//! ```
//!
//! Then read and write a tenant's settings from anywhere, through the tenant:
//!
//! ```no_run
//! # use laravel::prelude::*;
//! # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
//! # impl Tenantable for Tenant {}
//! # async fn example(acme: Tenant) -> laravel::Result<()> {
//! acme.settings().put("plan", "pro").await?;
//! let plan: Option<String> = acme.settings().get("plan").await?;
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! or, in work that runs as a tenant, through [`tenancy::settings()`](crate::settings()):
//!
//! ```no_run
//! # use laravel::prelude::*;
//! # async fn example() -> laravel::Result<()> {
//! let seats = tenancy::settings().get::<u32>("seats").await?.unwrap_or(5);
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! A setting belongs to the tenant's primary key, so a later tenant given a deleted tenant's key
//! never sees its settings, and a tenant's settings are deleted with it. A value is anything
//! `serde` can write as JSON. A setting you read often, or query on, is better as a column of
//! your tenant model.

use laravel::Result;
use laravel::db::{self, AssertSqlSafe, Driver, Transaction, col, values};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::scope;
use crate::tenancy::Tenancy;
use crate::tenant::not_turned_on;

pub(crate) const TABLE: &str = "tenant_settings";

/// The longest a setting's name may be.
const MAX_NAME: usize = 191;

/// Defines the migration that creates the table of tenants' settings.
#[doc(hidden)]
#[macro_export]
macro_rules! __settings_table {
    () => {
        pub async fn migrate(tx: &mut ::laravel::db::Transaction<'_>) -> ::laravel::Result<()> {
            $crate::settings::__create_table(tx).await
        }
    };
}

#[doc(inline)]
pub use crate::__settings_table as table;

#[doc(hidden)]
pub async fn __create_table(tx: &mut Transaction<'_>) -> Result<()> {
    // MySQL compares text without regard to case by default, and a tenant whose primary key is
    // `Acme` would then read the settings of one whose primary key is `acme`.
    let exact = match tx.driver() {
        Driver::MySql | Driver::MariaDb => " CHARACTER SET utf8mb4 COLLATE utf8mb4_bin",
        _ => "",
    };
    tx.query(AssertSqlSafe(format!(
        "CREATE TABLE tenant_settings (\
         tenant_id varchar(191){exact} NOT NULL, \
         name varchar(191){exact} NOT NULL, \
         value text NOT NULL, \
         PRIMARY KEY (tenant_id, name))"
    )))
    .statement()
    .await
    .map(drop)
}

/// One tenant's settings. Get them from [`TenantOperations::settings`](crate::TenantOperations::settings)
/// or [`tenancy::settings()`](crate::settings()).
#[derive(Debug, Clone)]
#[must_use]
pub struct Settings {
    /// The tenant's primary key, as text, or `None` for the current work's settings in the
    /// central context, which has none.
    tenant: Option<String>,
}

impl Settings {
    pub(crate) fn of(tenant: Option<String>) -> Self {
        Self { tenant }
    }

    /// The setting `name`, or `None` when it isn't set:
    ///
    /// ```no_run
    /// # use laravel::prelude::*;
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
    /// # impl Tenantable for Tenant {}
    /// # async fn example(tenant: Tenant) -> laravel::Result<()> {
    /// let plan: Option<String> = tenant.settings().get("plan").await?;
    /// # Ok(())
    /// # }
    /// # fn main() {}
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the provider doesn't turn settings on, in the central context, and
    /// when the value can't be read as a `V`.
    pub async fn get<V: DeserializeOwned>(&self, name: &str) -> Result<Option<V>> {
        self.read(name, false).await
    }

    pub(crate) async fn read<V: DeserializeOwned>(
        &self,
        name: &str,
        writer: bool,
    ) -> Result<Option<V>> {
        let tenant = self.tenant(name).await?;
        let exact = Tenancy::resolve().await.is_tenant_id(&tenant);
        let rows = scope::central(async {
            let query = db::table(TABLE)
                .filter(exact)
                .filter(col("name").eq(name))
                .into_query();
            let query = if writer {
                query.use_write_connection()
            } else {
                query
            };
            query.select().await
        })
        .await?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let value: String = row.try_get("value")?;

        serde_json::from_str(&value).map(Some).map_err(|error| {
            laravel::Error::from(error)
                .context(format!("the tenant's setting `{name}` can't be read"))
        })
    }

    /// Sets the setting `name` to `value`.
    ///
    /// It's written to the central database straight away, outside any transaction the caller
    /// has open on the tenant's database, so it stays written if that transaction rolls back.
    ///
    /// # Errors
    ///
    /// Returns an error when the provider doesn't turn settings on, in the central context, and
    /// when the value can't be written as JSON.
    pub async fn put(&self, name: &str, value: impl Serialize) -> Result<()> {
        let tenant = self.tenant(name).await?;
        let value = serde_json::to_string(&value).map_err(|error| {
            laravel::Error::from(error)
                .context(format!("the tenant's setting `{name}` can't be written"))
        })?;

        scope::central(async {
            // A setting saved before this release by a tenant whose key ends in a space holds the
            // name for `pad` too where MySQL ignores trailing spaces, and the upsert would write
            // into it.
            if !held_by_other(&tenant, Some(name)).await?.is_empty() {
                return Err(laravel::Error::msg(format!(
                    "the tenant's setting `{name}` can't be written: a setting of the tenant whose \
                     key is this one's with a trailing space holds its name, and MySQL can't \
                     tell them apart: delete that tenant's settings"
                )));
            }
            // One statement, so a failure never leaves a transaction the caller has open on the
            // central database unusable, as a failed insert does on PostgreSQL.
            db::table(TABLE)
                .upsert(
                    [values! {
                        tenant_id: tenant.as_str(),
                        name: name,
                        value: value.as_str(),
                    }],
                    ["tenant_id", "name"],
                    ["value"],
                )
                .await?;
            // A handle kept past its tenant's deletion would leave a setting no tenant has. Read
            // from the writer: a replica that's behind would take a tenant saved a moment ago for
            // a deleted one, and delete its settings.
            let fresh_by_id = Tenancy::resolve().await.catalog.fresh_by_id.clone();
            let found = fresh_by_id(tenant.clone()).await?;
            if !found.is_some_and(|found| scope::same_id(&found.id, &tenant, found.ulid)) {
                delete_exactly(&tenant, None).await?;

                return Err(laravel::Error::msg(format!(
                    "the tenant's setting `{name}` can't be written: the tenant was deleted"
                )));
            }

            Ok(())
        })
        .await
    }

    /// Removes the setting `name`, and returns whether it was set.
    ///
    /// # Errors
    ///
    /// Returns an error when the provider doesn't turn settings on, and in the central context.
    pub async fn forget(&self, name: &str) -> Result<bool> {
        let tenant = self.tenant(name).await?;
        let deleted = scope::central(delete_exactly(&tenant, Some(name))).await?;

        Ok(deleted > 0)
    }

    /// The tenant's primary key, once settings are known to be turned on and `name` to be one a
    /// setting may have.
    async fn tenant(&self, name: &str) -> Result<String> {
        if !Tenancy::resolve().await.settings {
            return Err(not_turned_on("settings", "tenant settings"));
        }
        if name.is_empty() || name.chars().count() > MAX_NAME {
            return Err(laravel::Error::msg(format!(
                "`{name}` can't name a setting: a name has 1 to {MAX_NAME} characters"
            )));
        }

        let tenant = self.tenant.clone().ok_or_else(|| {
            laravel::Error::msg(
                "this work runs centrally, which has no tenant settings: use `tenant.settings()`",
            )
        })?;
        if tenant.chars().count() > crate::tenancy::MAX_TENANT_ID {
            return Err(laravel::Error::msg(format!(
                "a tenant whose primary key is longer than {} characters has no settings: the \
                 settings table holds no more",
                crate::tenancy::MAX_TENANT_ID
            )));
        }
        if Tenancy::resolve().await.pads_away(&tenant) {
            return Err(laravel::Error::msg(
                "a tenant whose primary key ends in a space has no settings on MySQL: the \
                 settings table can't tell it from the tenant whose key has no space",
            ));
        }

        Ok(tenant)
    }
}

/// Deletes every setting of the tenant whose primary key, as text, is `id`, as the tenant's row
/// is deleted.
pub(crate) async fn forget_tenant(id: String) -> Result<()> {
    // In the transaction the tenant is created in, whatever tenant or connection the caller is
    // on, so it goes with that transaction and needs no second central connection.
    Box::pin(scope::central_read(async {
        delete_exactly(&id, None).await.map(drop)
    }))
    .await?
}

/// The names of the settings a lookup for `tenant` finds that are stored under another primary
/// key, which differs from it only in trailing spaces.
async fn held_by_other(tenant: &str, name: Option<&str>) -> Result<Vec<String>> {
    let mut query = db::table(TABLE).filter(col("tenant_id").eq(tenant));
    if let Some(name) = name {
        query = query.filter(col("name").eq(name));
    }
    let rows = query.into_query().use_write_connection().select().await?;
    let mut names = Vec::new();
    for row in &rows {
        if row.try_get::<String>("tenant_id")? != tenant {
            names.push(row.try_get::<String>("name")?);
        }
    }

    Ok(names)
}

/// Deletes the settings stored under exactly `tenant`, or only its setting `name`, never one of
/// a key that differs from it only in trailing spaces.
async fn delete_exactly(tenant: &str, name: Option<&str>) -> Result<u64> {
    let mut query = db::table(TABLE).filter(Tenancy::resolve().await.is_tenant_id(tenant));
    if let Some(name) = name {
        query = query.filter(col("name").eq(name));
    }

    query.delete().await
}

/// The settings of the tenant the current work runs as:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # async fn example() -> laravel::Result<()> {
/// let seats = tenancy::settings().get::<u32>("seats").await?.unwrap_or(5);
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
///
/// In the central context they're no tenant's, and reading or writing them is an error.
///
/// # Panics
///
/// Panics outside the application, and with `TENANCY_STRICT` in work that's neither a tenant's nor
/// central.
pub fn current() -> Settings {
    Settings::of(scope::bound_in("tenancy::settings()").map(|bound| bound.id.clone()))
}

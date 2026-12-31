//! Editable public addresses. The internal tenant key, jobs and storage names stay unchanged.

use crate::{http::TenantNotFound, scope, tenancy::Tenancy, tenant::Entry};
use laravel::Result;
use laravel::db::{self, AssertSqlSafe, Driver, Transaction, col, values};

const TABLE: &str = "tenant_public_slugs";

/// Create the central registry. Retired names stay reserved even after tenant deletion.
#[doc(hidden)]
#[macro_export]
macro_rules! __public_slugs_table {
    () => {
        pub async fn migrate(tx: &mut ::laravel::db::Transaction<'_>) -> ::laravel::Result<()> {
            $crate::slugs::create_table(tx).await
        }
    };
}

#[doc(inline)]
pub use crate::__public_slugs_table as table;

#[doc(hidden)]
pub async fn create_table(tx: &mut Transaction<'_>) -> Result<()> {
    let exact = match tx.driver() {
        Driver::MySql | Driver::MariaDb => " CHARACTER SET utf8mb4 COLLATE utf8mb4_bin",
        _ => "",
    };
    // A nullable unique owner leaves room for many retired names on every supported backend.
    tx.query(AssertSqlSafe(format!(
        "CREATE TABLE tenant_public_slugs (slug varchar(48){exact} PRIMARY KEY, \
         tenant_key varchar(48){exact} NOT NULL, tenant_id varchar(191){exact} NULL UNIQUE)"
    )))
    .statement()
    .await
    .map(drop)
}

fn label(name: &str) -> bool {
    crate::tenancy::is_key(name)
        && !name.contains('_')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

pub(crate) fn validate(tenancy: &Tenancy) -> Result<()> {
    if let Some(prefix) = &tenancy.public_slugs {
        let roots = crate::tenancy::subdomain_roots(&tenancy.config);
        if !label(prefix)
            || roots.iter().any(|root| {
                let suffix = format!("{prefix}.{root}");
                tenancy
                    .central_domains()
                    .iter()
                    .chain(&roots)
                    .any(|domain| *domain == suffix || domain.ends_with(&format!(".{suffix}")))
            })
        {
            return Err(laravel::Error::msg(
                "public_slugs needs a lower-case DNS label outside your central domains",
            ));
        }
    }
    Ok(())
}

fn enabled(tenancy: &Tenancy) -> Result<&str> {
    tenancy
        .public_slugs
        .as_deref()
        .ok_or_else(|| laravel::Error::msg("enable public_slugs on TenancyServiceProvider"))
}

pub(crate) fn from_host(tenancy: &Tenancy, host: &str) -> Option<String> {
    let prefix = tenancy.public_slugs.as_ref()?;
    tenancy
        .subdomain(host)?
        .strip_suffix(&format!(".{prefix}"))
        .map(str::to_owned)
}

pub(crate) async fn set<T: crate::Tenantable>(entry: Entry, slug: &str) -> Result<()> {
    let tenancy = Tenancy::resolve().await;
    enabled(&tenancy)?;
    if tenancy.catalog.model != T::META.name {
        return Err(laravel::Error::msg(
            "set_public_slug needs the registered tenant model",
        ));
    }
    if !label(slug) || !crate::tenancy::is_key(&entry.key) || tenancy.pads_away(&entry.id) {
        return Err(laravel::Error::msg(
            "invalid public slug or tenant identity",
        ));
    }
    Tenancy::refuse_long_id(&entry, "claim a public slug")?;
    tenancy.refuse_reserved(slug)?;
    tenancy.refuse_reserved(&entry.key)?;
    if scope::in_tenant_work()? {
        return Err(laravel::Error::msg(
            "assign public slugs from a central administration command or request",
        ));
    }
    scope::central(async {
        db::transaction(async |_| {
            let current = (tenancy.catalog.locked_by_id)(entry.id.clone())
                .await?
                .filter(|current| entry.same_target(current))
                .ok_or_else(|| laravel::Error::from(TenantNotFound))?;
            crate::lifecycle::admit(&tenancy, &current).await?;
            // Serialize changes on the tenant row. If the claim conflicts, the transaction
            // restores the previous address. A retired row can never be claimed again.
            if active(&tenancy, &current).await?.as_deref() == Some(slug) {
                return Ok(());
            }
            db::table(TABLE)
                .filter(tenancy.is_tenant_id(&entry.id))
                .update(values! { tenant_id: None::<String> })
                .await?;
            db::table(TABLE)
                .insert(values! {
                    slug: slug,
                    tenant_key: entry.key.as_str(),
                    tenant_id: entry.id.as_str(),
                })
                .await?;
            Ok(())
        })
        .await
    })
    .await
}

async fn active(tenancy: &Tenancy, entry: &Entry) -> Result<Option<String>> {
    let rows = db::table(TABLE)
        .filter(tenancy.is_tenant_id(&entry.id))
        .filter(col("tenant_key").eq(&entry.key))
        .into_query()
        .use_write_connection()
        .select()
        .await?;
    rows.first().map(|row| row.try_get("slug")).transpose()
}

pub(crate) async fn url(entry: Entry, path: &str) -> Result<String> {
    let tenancy = Tenancy::resolve().await;
    let prefix = enabled(&tenancy)?;
    let slug = scope::central(async { active(&tenancy, &entry).await })
        .await?
        .ok_or_else(|| laravel::Error::from(TenantNotFound))?;
    if !entry.same_target(&resolve(&tenancy, &slug).await?) {
        return Err(TenantNotFound.into());
    }
    let roots = crate::tenancy::subdomain_roots(&tenancy.config);
    let root = roots
        .first()
        .ok_or_else(|| laravel::Error::from(TenantNotFound))?;
    Ok(crate::tenant::url_on(
        &laravel::config().app.url,
        &format!("{slug}.{prefix}.{root}"),
        path,
    ))
}

async fn resolve(tenancy: &Tenancy, slug: &str) -> Result<Entry> {
    find(tenancy, slug).await?.open()
}

/// The tenant that holds `slug`, whether or not it takes requests now: the caller opens it.
pub(crate) async fn find(tenancy: &Tenancy, slug: &str) -> Result<Entry> {
    enabled(tenancy)?;
    if !label(slug) || tenancy.is_reserved(slug) {
        return Err(TenantNotFound.into());
    }
    // Never cache an editable address. Other processes must see a committed retirement.
    let rows = scope::central(async {
        db::table(TABLE)
            .filter(col("slug").eq(slug))
            .into_query()
            .use_write_connection()
            .select()
            .await
    })
    .await?;
    let row = rows
        .first()
        .ok_or_else(|| laravel::Error::from(TenantNotFound))?;
    let id = row
        .try_get::<Option<String>>("tenant_id")?
        .ok_or_else(|| laravel::Error::from(TenantNotFound))?;
    let key: String = row.try_get("tenant_key")?;
    if !crate::tenancy::is_key(&key) || tenancy.is_reserved(&key) {
        return Err(TenantNotFound.into());
    }
    let current = (tenancy.catalog.fresh_by_id)(id.clone())
        .await?
        .filter(|entry| entry.key == key && scope::same_id(&id, &entry.id, entry.ulid))
        .ok_or_else(|| laravel::Error::from(TenantNotFound))?;
    crate::lifecycle::admit(tenancy, &current).await?;
    Ok(current)
}

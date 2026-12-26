//! Returning an encrypted result from central work to the tenant browser that started it.

use laravel::db::{self, Transaction, col, values};
use laravel::session::Session;
use laravel::{Result, crypt};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

use crate::scope;

const TABLE: &str = "tenant_browser_handoffs";

/// Creates the optional central handoff table in a migration of its own.
pub async fn migrate(tx: &mut Transaction<'_>) -> Result<()> {
    tx.query(
        "CREATE TABLE tenant_browser_handoffs (\
         reference varchar(64) NOT NULL PRIMARY KEY, \
         owner varchar(64) NOT NULL, \
         expires_at bigint NOT NULL, \
         payload text NULL)",
    )
    .statement()
    .await
    .map(drop)
}

fn digest(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn now() -> i64 {
    laravel::now().timestamp().as_second()
}

fn outside_transaction() -> Result<()> {
    if db::connection(&scope::central_connection())?.in_transaction() {
        return Err(laravel::Error::msg(
            "run browser handoffs outside central transactions",
        ));
    }
    Ok(())
}

fn owner(session: &Session, marker: &str) -> Result<String> {
    crate::http::verify_session(session)?;
    let tenant = scope::current().ok_or_else(|| laravel::abort(403))?;
    Ok(digest(&[&tenant.key, &tenant.id, &session.id(), marker]))
}

/// Starts a five-minute handoff. Starting another for this purpose replaces the browser marker.
pub async fn begin(session: &Session, purpose: &'static str) -> Result<String> {
    outside_transaction()?;
    let reference = laravel::str::random(64);
    let marker = laravel::str::random(64);
    let browser = owner(session, &marker)?;
    let key = digest(&[purpose, &reference]);
    scope::central(async {
        db::table(TABLE)
            .filter(col("expires_at").le(now()))
            .delete()
            .await?;
        db::table(TABLE)
            .insert(values! {
                reference: key, owner: browser, expires_at: now().saturating_add(300),
            })
            .await
    })
    .await?;
    session.put(&format!("_handoff_{}", digest(&[purpose])), marker);
    Ok(reference)
}

/// Stores the first result for a live reference. Call only after validating the provider response
/// and its state in central work. This neither selects a user nor signs one in.
pub async fn complete(
    reference: &str,
    purpose: &'static str,
    value: impl Serialize,
) -> Result<bool> {
    if scope::in_tenant_work()? {
        return Err(laravel::abort(403));
    }
    outside_transaction()?;
    let key = digest(&[purpose, reference]);
    let payload = crypt::encrypt((&key, value))
        .map_err(|_| laravel::Error::msg("could not encrypt the browser result"))?;
    let changed = scope::central(async {
        db::table(TABLE)
            .filter(col("reference").eq(key.as_str()))
            .filter(col("expires_at").gt(now()))
            .filter(col("payload").is_null())
            .update(values! {payload: payload})
            .await
    })
    .await?;
    Ok(changed == 1)
}

/// Consumes a completed result once. An unrelated browser, purpose or tenant cannot consume it.
/// A claimed result stays spent even if decryption or deserialization fails.
pub async fn take<T: DeserializeOwned>(
    session: &Session,
    reference: &str,
    purpose: &'static str,
) -> Result<Option<T>> {
    outside_transaction()?;
    let slot = format!("_handoff_{}", digest(&[purpose]));
    let Some(marker) = session.get::<String>(&slot) else {
        return Ok(None);
    };
    let browser = owner(session, &marker)?;
    let key = digest(&[purpose, reference]);
    let payload = scope::central(async {
        let matching = || {
            db::table(TABLE)
                .filter(col("reference").eq(key.as_str()))
                .filter(col("owner").eq(browser.as_str()))
                .filter(col("expires_at").gt(now()))
                .filter(col("payload").is_not_null())
        };
        let rows = matching()
            .into_query()
            .use_write_connection()
            .select()
            .await?;
        let Some(row) = rows.first() else {
            return Ok::<_, laravel::Error>(None);
        };
        let payload: String = row.try_get("payload")?;
        // Only the successful delete receives the saved value, even with concurrent arrivals.
        Ok((matching().delete().await? == 1).then_some(payload))
    })
    .await?;
    let Some(payload) = payload else {
        return Ok(None);
    };
    session.forget(&slot);
    let (stored, value): (String, T) = crypt::decrypt(&payload)
        .map_err(|_| laravel::Error::msg("could not read the browser result"))?;
    if stored != key {
        return Err(laravel::abort(403));
    }
    Ok(Some(value))
}

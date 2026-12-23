use std::time::Duration;

use super::JobId;
use super::job::__Registration;
use super::payload::{Payload, unix_now};
use crate::Error;
use crate::cache::Repository;

const MIN_TTL: Duration = Duration::from_secs(5 * 60);

struct Keys {
    latest: String,
    waiting_since: String,
}

impl Keys {
    fn new(job: &str, id: &str) -> Self {
        Self {
            latest: format!("laravel:debounce:{job}:{id}"),
            waiting_since: format!("laravel:debounce-wait:{job}:{id}"),
        }
    }

    fn of(payload: &Payload) -> Option<Self> {
        payload.debounce_id.as_deref().map(|id| Self::new(&payload.job, id))
    }
}

// The Redis repository uses the configured prefix and JSON values. Resolve the
// same value connection for operations that must be atomic across dispatchers.
#[cfg(feature = "redis")]
fn connection(store: &Repository) -> crate::Result<crate::redis::Connection> {
    let cache = &crate::config().cache;
    let Some(crate::config::cache::StoreConfig::Redis(redis)) = cache.stores.get(store.name()) else {
        return Err(crate::error::fail("the queue cache must be a Redis store"));
    };
    crate::redis::connection(&redis.connection)
}

#[cfg(feature = "redis")]
async fn forget_if_current(store: &Repository, key: &str, id: JobId) -> crate::Result<()> {
    use crate::redis::client::Script;
    use std::sync::LazyLock;

    static FORGET: LazyLock<Script> = LazyLock::new(|| {
        Script::new(
            r"if redis.call('get', KEYS[1]) == ARGV[1] then return redis.call('del', KEYS[1]) end
            return 0",
        )
    });

    FORGET
        .key(format!("{}{key}", crate::config().cache.prefix))
        .arg(serde_json::to_string(&id)?)
        .invoke_async::<()>(&mut connection(store)?)
        .await?;
    Ok(())
}

// One dispatcher ends the wait. Record its ID in the same operation, so a
// concurrent dispatch can't both win the wait and supersede a newer claim.
#[cfg(feature = "redis")]
async fn claim_window(
    store: &Repository,
    keys: &Keys,
    id: JobId,
    ttl: Duration,
    max_wait: Duration,
    window: Duration,
) -> crate::Result<bool> {
    use crate::redis::{client::Script, milliseconds};
    use std::sync::LazyLock;

    static CLAIM: LazyLock<Script> = LazyLock::new(|| {
        Script::new(
            r"local since = redis.call('get', KEYS[2])
            local waited = 0
            if not since then
                redis.call('set', KEYS[2], ARGV[3], 'PX', ARGV[5])
            elseif tonumber(ARGV[3]) - tonumber(since) >= tonumber(ARGV[4]) then
                redis.call('del', KEYS[2])
                waited = 1
            end
            redis.call('set', KEYS[1], ARGV[1], 'PX', ARGV[2])
            return waited",
        )
    });

    let prefix = &crate::config().cache.prefix;
    Ok(CLAIM
        .key(format!("{prefix}{}", keys.latest))
        .key(format!("{prefix}{}", keys.waiting_since))
        .arg(serde_json::to_string(&id)?)
        .arg(milliseconds(ttl))
        .arg(unix_now())
        .arg(max_wait.as_secs())
        .arg(milliseconds(window))
        .invoke_async(&mut connection(store)?)
        .await?)
}

pub(super) struct Claim {
    latest: String,
    id: JobId,
}

impl Claim {
    pub(super) async fn release(self) {
        let released = async {
            let store = super::cache_store()?;
            #[cfg(feature = "redis")]
            if super::manager().drivers.cache.is_some() {
                return forget_if_current(&store, &self.latest, self.id).await;
            }
            if store.get::<JobId>(&self.latest).await? == Some(self.id) {
                store.forget(&self.latest).await?;
            }
            Ok::<_, Error>(())
        };

        if let Err(error) = released.await {
            cache_failed(&error);
        }
    }
}

pub(super) async fn claim(payload: &mut Payload, delay: Option<Duration>) -> crate::Result<(Duration, Option<Claim>)> {
    let options = __Registration::find(&payload.job)
        .map(|registered| registered.options())
        .unwrap_or_default();
    let (Some(keys), Some(debounce_for)) = (Keys::of(payload), options.debounce_for.map(Duration::from)) else {
        return Ok((delay.unwrap_or_default(), None));
    };
    // The job macro already rejects this combination. A manual Job mustn't
    // replace the latest dispatch before its unique lock refuses the push.
    if payload.unique.is_some() && super::manager().drivers.cache.is_some() {
        return Err(crate::error::fail("choose either a unique job or `debounce_for`"));
    }
    let ttl = debounce_for.saturating_mul(10).max(MIN_TTL);
    let store = super::cache_store()?;

    let waited = match options.max_wait {
        #[cfg(feature = "redis")]
        Some(wait) if super::manager().drivers.cache.is_some() => {
            let window = ttl.max(wait.saturating_add(debounce_for));
            claim_window(&store, &keys, payload.id, ttl, *wait, window).await?
        }
        Some(wait) => {
            store.put(&keys.latest, payload.id, ttl).await?;
            waited(&store, &keys, *wait, ttl.max(wait.saturating_add(debounce_for))).await?
        }
        None => {
            store.put(&keys.latest, payload.id, ttl).await?;
            false
        }
    };
    if waited {
        payload.debounce_id = None;
    }
    let claim = Claim {
        latest: keys.latest,
        id: payload.id,
    };

    Ok((
        delay.unwrap_or(if waited { Duration::ZERO } else { debounce_for }),
        Some(claim),
    ))
}

async fn waited(store: &Repository, keys: &Keys, max_wait: Duration, ttl: Duration) -> crate::Result<bool> {
    let now = unix_now();
    if store.add(&keys.waiting_since, now, ttl).await? {
        return Ok(false);
    }
    let Some(since) = store.get::<i64>(&keys.waiting_since).await? else {
        return Ok(false);
    };
    if now.saturating_sub(since) < i64::try_from(max_wait.as_secs()).unwrap_or(i64::MAX) {
        return Ok(false);
    }

    store.forget(&keys.waiting_since).await?;
    Ok(true)
}

pub(super) async fn superseded(payload: &Payload) -> crate::Result<bool> {
    let Some(keys) = Keys::of(payload) else {
        return Ok(false);
    };
    match async { super::cache_store()?.get::<JobId>(&keys.latest).await }.await {
        Ok(latest) => Ok(latest.is_some_and(|latest| latest != payload.id)),
        Err(error) if super::manager().drivers.cache.is_none() => {
            cache_failed(&error);
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

pub(super) async fn running(job: &str, id: &str) {
    let keys = Keys::new(job, id);
    if let Err(error) = async { super::cache_store()?.forget(&keys.waiting_since).await }.await {
        cache_failed(&error);
    }
}

fn cache_failed(error: &Error) {
    crate::foundation::telemetry::logging(
        error,
        || tracing::warn!(target: "laravel::queue", %error, "A debounced job couldn't be checked in the cache"),
    );
}

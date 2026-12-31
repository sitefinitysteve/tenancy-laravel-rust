//! The raw store behind `tenant-redis`: Laravel's Redis connections for the `redis` cache store,
//! reached through `laravel::redis`.
//!
//! Names arrive from `TenantStore` with their owner already in them. Redis compares keys byte for
//! byte, so they're used as they come.

use std::sync::LazyLock;
use std::time::Duration;

use futures_util::future::try_join_all;
use laravel::cache::Store;
use laravel::redis::client::{ExistenceCheck, RedisError, Script, SetExpiry, SetOptions};
use laravel::redis::{Commands, Connection};

/// A lifetime longer than this many milliseconds has no expiry: Redis refuses an expiry past the
/// end of its clock, and a lock held "for good", as a unique job's is, asks for `Duration::MAX`.
/// Every lifetime up to it, over a hundred million years, keeps its expiry.
const LONGEST_EXPIRY: u128 = 1 << 62;

/// Removes a key's expiry if the key exists, and says whether it did, in one step, so a key that
/// expires in between isn't reported as kept.
static PERSIST: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"if redis.call('exists', KEYS[1]) == 1 then
            redis.call('persist', KEYS[1])
            return 1
        end
        return 0",
    )
});

/// Adds to a counter only if it exists, and returns it as Redis stores it, a decimal string, so
/// no 64-bit value passes through Lua's floating-point numbers.
static INCREMENT: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"if redis.call('exists', KEYS[1]) == 1 then
            redis.call('incrby', KEYS[1], ARGV[1])
            return redis.call('get', KEYS[1])
        end
        return false",
    )
});

/// Starts a counter at zero with an expiry if it's missing, then adds to it.
static INCREMENT_OR_ADD: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"if ARGV[2] == '' then
            redis.call('set', KEYS[1], 0, 'NX')
        else
            redis.call('set', KEYS[1], 0, 'NX', 'PX', ARGV[2])
        end
        redis.call('incrby', KEYS[1], ARGV[1])
        return redis.call('get', KEYS[1])",
    )
});

static COMPARE_AND_SWAP: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"local current = redis.call('get', KEYS[1])
        if (ARGV[1] == '1' and current == ARGV[2]) or (ARGV[1] == '0' and not current) then
            if ARGV[4] == '' then
                redis.call('set', KEYS[1], ARGV[3])
            else
                redis.call('set', KEYS[1], ARGV[3], 'PX', ARGV[4])
            end
            return 1
        end
        return 0",
    )
});

static RELEASE_LOCK: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"if redis.call('get', KEYS[1]) == ARGV[1] then return redis.call('del', KEYS[1]) end
        return 0",
    )
});

static REFRESH_LOCK: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"if redis.call('get', KEYS[1]) ~= ARGV[1] then return 0 end
        if ARGV[2] == '' then return redis.call('persist', KEYS[1]) + 1 end
        return redis.call('pexpire', KEYS[1], ARGV[2])",
    )
});

pub(crate) struct RedisStore {
    connection: String,
    lock_connection: String,
}

impl RedisStore {
    pub(crate) fn new(connection: String, lock_connection: String) -> Self {
        Self {
            connection,
            lock_connection,
        }
    }

    fn connection(&self) -> laravel::Result<Connection> {
        laravel::redis::connection(&self.connection)
    }

    fn lock_connection(&self) -> laravel::Result<Connection> {
        laravel::redis::connection(&self.lock_connection)
    }

    fn failed(&self) -> impl FnOnce(RedisError) -> laravel::Error + '_ {
        |error| failed(&self.connection, error)
    }

    fn lock_failed(&self) -> impl FnOnce(RedisError) -> laravel::Error + '_ {
        |error| failed(&self.lock_connection, error)
    }
}

fn failed(connection: &str, error: RedisError) -> laravel::Error {
    laravel::Error::from(error).context(format!("Redis connection `{connection}` failed"))
}

/// A counter's error: the store's own when the value isn't an integer or would overflow, since
/// Redis works, otherwise the connection's.
fn counter_failed(connection: &str, error: RedisError) -> laravel::Error {
    let detail = error.detail().unwrap_or_default();
    if detail.contains("not an integer") {
        laravel::Error::msg("the cached value isn't an integer, so it can't be incremented")
    } else if detail.contains("overflow") {
        laravel::Error::msg("incrementing the cached value would overflow")
    } else {
        failed(connection, error)
    }
}

/// The counter Redis returned as a decimal string.
fn counter(value: &str) -> laravel::Result<i64> {
    value
        .parse()
        .map_err(|_| laravel::Error::msg("Redis returned a counter that isn't an integer"))
}

/// `ttl` in milliseconds, rounded up, or `None` for a lifetime with no expiry.
fn expiry(ttl: Duration) -> Option<u64> {
    let part = u128::from(!ttl.subsec_nanos().is_multiple_of(1_000_000));
    let milliseconds = ttl.as_millis() + part;
    // Redis refuses zero, so the shortest lifetime is a millisecond.
    (milliseconds <= LONGEST_EXPIRY).then(|| u64::try_from(milliseconds.max(1)).unwrap_or(u64::MAX))
}

/// `ttl` as a script argument: milliseconds, or empty for no expiry.
fn expiry_argument(ttl: Duration) -> String {
    expiry(ttl)
        .map(|milliseconds| milliseconds.to_string())
        .unwrap_or_default()
}

fn only_new(ttl: Duration) -> SetOptions {
    let options = SetOptions::default().conditional_set(ExistenceCheck::NX);
    match expiry(ttl) {
        Some(milliseconds) => options.with_expiration(SetExpiry::PX(milliseconds)),
        None => options,
    }
}

impl Store for RedisStore {
    async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
        self.connection()?.get(key).await.map_err(self.failed())
    }

    async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> {
        let mut connection = self.connection()?;
        match expiry(ttl) {
            Some(milliseconds) => connection.pset_ex(key, value, milliseconds).await,
            None => connection.set(key, value).await,
        }
        .map_err(self.failed())
    }

    async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> {
        let stored = self
            .connection()?
            .set_options(key, value, only_new(ttl))
            .await
            .map_err(self.failed())?;

        Ok(stored.is_some())
    }

    async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
        let value: Option<String> = INCREMENT
            .key(key)
            .arg(by)
            .invoke_async(&mut self.connection()?)
            .await
            .map_err(|error| counter_failed(&self.connection, error))?;

        value.as_deref().map(counter).transpose()
    }

    async fn forget(&self, key: &str) -> laravel::Result<bool> {
        Ok(self.connection()?.del(key).await.map_err(self.failed())? > 0)
    }

    /// Refused: a Redis database can hold far more than this store's entries.
    async fn flush(&self) -> laravel::Result<()> {
        Err(laravel::Error::msg(
            "the `tenant-redis` cache store can't be flushed, since its Redis database may hold \
             more than its entries: forget the keys you mean to clear",
        ))
    }

    async fn increment_or_add(&self, key: &str, by: i64, ttl: Duration) -> laravel::Result<i64> {
        let value: String = INCREMENT_OR_ADD
            .key(key)
            .arg(by)
            .arg(expiry_argument(ttl))
            .invoke_async(&mut self.connection()?)
            .await
            .map_err(|error| counter_failed(&self.connection, error))?;

        counter(&value)
    }

    async fn compare_and_swap(
        &self,
        key: &str,
        current: Option<&str>,
        new: String,
        ttl: Duration,
    ) -> laravel::Result<bool> {
        COMPARE_AND_SWAP
            .key(key)
            .arg(u8::from(current.is_some()))
            .arg(current.unwrap_or_default())
            .arg(new)
            .arg(expiry_argument(ttl))
            .invoke_async(&mut self.connection()?)
            .await
            .map_err(self.failed())
    }

    async fn touch(&self, key: &str, ttl: Duration) -> laravel::Result<bool> {
        let mut connection = self.connection()?;
        match expiry(ttl) {
            Some(milliseconds) => {
                let milliseconds = i64::try_from(milliseconds).unwrap_or(i64::MAX);
                connection.pexpire(key, milliseconds).await
            }
            // `persist` alone says whether it removed an expiry, not whether the key exists.
            None => PERSIST
                .key(key)
                .invoke_async::<i64>(&mut connection)
                .await
                .map(|kept| kept == 1),
        }
        .map_err(self.failed())
    }

    /// Keep individual `GET`s for cluster slots and Laravel's read retries. Clones share the
    /// connection, so a bounded batch can be in flight together without spawning any work.
    async fn many(&self, keys: &[String]) -> laravel::Result<Vec<Option<String>>> {
        let mut connection = self.connection()?;
        if let [key] = keys {
            return Ok(vec![connection.get(key).await.map_err(self.failed())?]);
        }

        let mut values = Vec::with_capacity(keys.len());
        for batch in keys.chunks(64) {
            let reads = batch.iter().map(|key| {
                let mut connection = connection.clone();
                async move { connection.get(key).await }
            });
            values.extend(try_join_all(reads).await.map_err(self.failed())?);
        }

        Ok(values)
    }

    async fn put_many(&self, values: Vec<(String, String)>, ttl: Duration) -> laravel::Result<()> {
        for (key, value) in values {
            self.put(&key, value, ttl).await?;
        }

        Ok(())
    }

    /// Redis removes expired keys itself.
    async fn prune(&self) -> laravel::Result<bool> {
        Ok(false)
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        let acquired = self
            .lock_connection()?
            .set_options(name, owner, only_new(ttl))
            .await
            .map_err(self.lock_failed())?;

        Ok(acquired.is_some())
    }

    async fn release_lock(&self, name: &str, owner: &str) -> laravel::Result<bool> {
        RELEASE_LOCK
            .key(name)
            .arg(owner)
            .invoke_async(&mut self.lock_connection()?)
            .await
            .map_err(self.lock_failed())
    }

    async fn force_release_lock(&self, name: &str) -> laravel::Result<()> {
        self.lock_connection()?
            .del(name)
            .await
            .map_err(self.lock_failed())?;

        Ok(())
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        REFRESH_LOCK
            .key(name)
            .arg(owner)
            .arg(expiry_argument(ttl))
            .invoke_async(&mut self.lock_connection()?)
            .await
            .map_err(self.lock_failed())
    }

    async fn lock_owner(&self, name: &str) -> laravel::Result<Option<String>> {
        self.lock_connection()?
            .get(name)
            .await
            .map_err(self.lock_failed())
    }
}

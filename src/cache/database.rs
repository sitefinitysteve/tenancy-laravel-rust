//! The raw store behind `tenant-database`: Laravel's `cache` and `cache_locks` tables on the
//! central connection, reached through the public query builder.
//!
//! Names arrive from `TenantStore` with their owner already in them. This store only keeps them
//! byte-exact: it writes each one in a form that every database and collation compares exactly,
//! and refuses one too long for the tables' columns rather than shorten it.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use laravel::cache::Store;
use laravel::db::{self, Builder, Connection, Driver, Values, col, values};
use laravel::time::Timestamp;

/// The longest name, and owner token, the tables' `string` columns hold.
const LONGEST: usize = 255;

/// How many times an increment that lost a race to create its row tries again.
const ATTEMPTS: usize = 5;

/// How many times a transaction the database aborted, such as for a deadlock between two
/// pieces of work creating the same counter, runs again.
const TRANSACTION_ATTEMPTS: u32 = 3;

pub(crate) struct DatabaseStore {
    /// The central connection, by name, never the work's default.
    connection: String,
    /// The encoded start of every name this store's installation gives it.
    head: String,
}

impl DatabaseStore {
    /// A store on `connection`'s cache tables, holding the names that start with `head`.
    pub(crate) fn new(connection: String, head: &str) -> laravel::Result<Self> {
        Ok(Self {
            connection,
            head: encode(head)?,
        })
    }

    fn connection(&self) -> laravel::Result<Connection> {
        db::manager().connection(&self.connection)
    }

    /// Locks stay outside a transaction the work has open, so other work sees one while it's
    /// held, as Laravel's database store does, except on SQLite, where a lock outside would wait
    /// for the transaction's writes.
    fn lock_connection(&self) -> laravel::Result<Connection> {
        let connection = self.connection()?;
        Ok(match connection.driver() {
            Driver::Sqlite => connection,
            _ => connection.outside_transaction(),
        })
    }

    fn values(&self) -> laravel::Result<Builder> {
        Ok(self.connection()?.table("cache"))
    }

    fn locks(&self) -> laravel::Result<Builder> {
        Ok(self.lock_connection()?.table("cache_locks"))
    }

    fn value_expiration(&self, ttl: Duration) -> laravel::Result<Timestamp> {
        Ok(expiration(
            ttl,
            self.connection()?.configuration().time_precision,
        ))
    }

    fn lock_expiration(&self, ttl: Duration) -> laravel::Result<Timestamp> {
        Ok(expiration(
            ttl,
            self.lock_connection()?.configuration().time_precision,
        ))
    }

    /// The row for `key`, if it hasn't expired, read from the writer.
    async fn live(&self, key: &str, lock: bool) -> laravel::Result<Option<String>> {
        let mut row = self
            .values()?
            .filter(col("key").eq(key))
            .select(["value", "expiration"])
            .use_write_connection();
        if lock {
            row = row.lock_for_update();
        }
        let row = row.first::<(String, Timestamp)>().await?;

        Ok(row.and_then(|(value, expires)| (expires > now()).then_some(value)))
    }
}

impl Store for DatabaseStore {
    async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
        let key = encode(key)?;
        let values = self.values()?.filter(col("key").eq(key.as_str()));
        let row = values
            .clone()
            .select(["value", "expiration"])
            .use_write_connection()
            .first::<(String, Timestamp)>()
            .await?;
        let Some((value, expires)) = row else {
            return Ok(None);
        };
        let now = now();
        if expires <= now {
            values.filter(col("expiration").le(now)).delete().await?;
            return Ok(None);
        }

        Ok(Some(value))
    }

    async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> {
        self.put_many(vec![(key.to_owned(), value)], ttl).await
    }

    async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> {
        let key = encode(key)?;
        let values = self.values()?;
        values
            .clone()
            .filter(col("key").eq(key.as_str()) & col("expiration").le(now()))
            .delete()
            .await?;
        let inserted = values
            .insert_or_ignore(values! {
                key: key,
                value: value,
                expiration: self.value_expiration(ttl)?,
            })
            .await?;

        Ok(inserted > 0)
    }

    async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
        let key = encode(key)?;
        self.connection()?
            .transaction_with_attempts(TRANSACTION_ATTEMPTS, async |_| {
                let Some(current) = self.live(&key, true).await? else {
                    return Ok(None);
                };
                let value = add(&current, by)?;
                self.values()?
                    .filter(col("key").eq(key.as_str()))
                    .update(values! { value: value.to_string() })
                    .await?;

                Ok(Some(value))
            })
            .await
    }

    async fn forget(&self, key: &str) -> laravel::Result<bool> {
        let key = encode(key)?;
        let values = self.values()?.filter(col("key").eq(key.as_str()));
        let now = now();
        let removed = values
            .clone()
            .filter(col("expiration").gt(now))
            .delete()
            .await?;
        if removed > 0 {
            return Ok(true);
        }
        values.filter(col("expiration").le(now)).delete().await?;

        Ok(false)
    }

    /// Clears every value under this installation's store, central's and every tenant's, and
    /// nothing else: not another store's or installation's values, and no locks.
    async fn flush(&self) -> laravel::Result<()> {
        self.values()?
            .filter(col("key").starts_with(&self.head))
            .delete()
            .await?;

        Ok(())
    }

    async fn increment_or_add(&self, key: &str, by: i64, ttl: Duration) -> laravel::Result<i64> {
        let key = encode(key)?;
        for _ in 0..ATTEMPTS {
            let counted = self
                .connection()?
                .transaction_with_attempts(TRANSACTION_ATTEMPTS, async |_| {
                    if let Some(current) = self.live(&key, true).await? {
                        let value = add(&current, by)?;
                        self.values()?
                            .filter(col("key").eq(key.as_str()))
                            .update(values! { value: value.to_string() })
                            .await?;
                        return Ok(Some(value));
                    }
                    // Absent or expired: start the counter at `by`, unless other work just did.
                    let values = self.values()?;
                    values
                        .clone()
                        .filter(col("key").eq(key.as_str()) & col("expiration").le(now()))
                        .delete()
                        .await?;
                    let inserted = values
                        .insert_or_ignore(values! {
                            key: key.as_str(),
                            value: by.to_string(),
                            expiration: self.value_expiration(ttl)?,
                        })
                        .await?;

                    Ok((inserted > 0).then_some(by))
                })
                .await?;
            if let Some(value) = counted {
                return Ok(value);
            }
        }

        Err(laravel::Error::msg(
            "the cache counter kept changing while it was being created: try again",
        ))
    }

    async fn compare_and_swap(
        &self,
        key: &str,
        current: Option<&str>,
        new: String,
        ttl: Duration,
    ) -> laravel::Result<bool> {
        let Some(current) = current else {
            return self.add(key, new, ttl).await;
        };
        let key = encode(key)?;
        self.connection()?
            .transaction_with_attempts(TRANSACTION_ATTEMPTS, async |_| {
                // Compared here, byte for byte, since a database collation may call two values
                // that differ in case or trailing spaces equal.
                if self.live(&key, true).await?.as_deref() != Some(current) {
                    return Ok(false);
                }
                self.values()?
                    .filter(col("key").eq(key.as_str()))
                    .update(values! { value: new, expiration: self.value_expiration(ttl)? })
                    .await?;

                Ok(true)
            })
            .await
    }

    async fn touch(&self, key: &str, ttl: Duration) -> laravel::Result<bool> {
        let key = encode(key)?;
        // Decided by the row read, not by how many rows the update changed: MySQL counts a row
        // given the expiration it already has as unchanged.
        self.connection()?
            .transaction_with_attempts(TRANSACTION_ATTEMPTS, async |_| {
                if self.live(&key, true).await?.is_none() {
                    return Ok(false);
                }
                self.values()?
                    .filter(col("key").eq(key.as_str()))
                    .update(values! { expiration: self.value_expiration(ttl)? })
                    .await?;

                Ok(true)
            })
            .await
    }

    async fn many(&self, keys: &[String]) -> laravel::Result<Vec<Option<String>>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let encoded = keys
            .iter()
            .map(|key| encode(key))
            .collect::<laravel::Result<Vec<_>>>()?;
        let rows = self
            .values()?
            .select(["key", "value", "expiration"])
            .filter(col("key").is_in(&encoded))
            .use_write_connection()
            .get::<(String, String, Timestamp)>()
            .await?;
        let now = now();
        let found: HashMap<String, String> = rows
            .into_iter()
            .filter(|(_, _, expires)| *expires > now)
            .map(|(key, value, _)| (key, value))
            .collect();

        Ok(encoded.iter().map(|key| found.get(key).cloned()).collect())
    }

    async fn put_many(&self, values: Vec<(String, String)>, ttl: Duration) -> laravel::Result<()> {
        // Every name is checked before anything is written. A repeated key keeps its last value,
        // as one statement can't change a row twice.
        let unique = values
            .into_iter()
            .map(|(key, value)| Ok((encode(&key)?, value)))
            .collect::<laravel::Result<BTreeMap<_, _>>>()?;
        if unique.is_empty() {
            return Ok(());
        }
        let expiration = self.value_expiration(ttl)?;
        let rows: Vec<Values> = unique
            .into_iter()
            .map(|(key, value)| values! { key: key, value: value, expiration: expiration })
            .collect();
        self.values()?
            .upsert(rows, ["key"], ["value", "expiration"])
            .await?;

        Ok(())
    }

    /// Removes this installation's store's expired values and locks, and no others.
    async fn prune(&self) -> laravel::Result<bool> {
        let now = now();
        self.values()?
            .filter(col("key").starts_with(&self.head) & col("expiration").le(now))
            .delete()
            .await?;
        self.locks()?
            .filter(col("key").starts_with(&self.head) & col("expiration").le(now))
            .delete()
            .await?;

        Ok(true)
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        let name = encode(name)?;
        let owner = encode(owner)?;
        let locks = self.locks()?;
        let expiration = self.lock_expiration(ttl)?;
        let inserted = locks
            .insert_or_ignore(
                values! { key: name.as_str(), owner: owner.as_str(), expiration: expiration },
            )
            .await?;

        let acquired = inserted > 0
            || locks
                .filter(col("key").eq(name.as_str()) & col("expiration").le(now()))
                .update(values! { owner: owner, expiration: expiration })
                .await?
                > 0;

        // A write that waited longer than the lock lasts, such as for a busy pool, got a lock
        // other work may already have taken over.
        Ok(acquired && now() < expiration)
    }

    async fn release_lock(&self, name: &str, owner: &str) -> laravel::Result<bool> {
        let (name, owner) = (encode(name)?, encode(owner)?);
        let released = self
            .locks()?
            .filter(
                col("key").eq(name.as_str())
                    & col("owner").eq(owner.as_str())
                    & col("expiration").gt(now()),
            )
            .delete()
            .await?;

        Ok(released > 0)
    }

    async fn force_release_lock(&self, name: &str) -> laravel::Result<()> {
        let name = encode(name)?;
        self.locks()?
            .filter(col("key").eq(name.as_str()))
            .delete()
            .await?;

        Ok(())
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        let (name, owner) = (encode(name)?, encode(owner)?);
        // The lease is read under a row lock and checked against the clock only once that lock
        // is held, so a refresh that waited behind another write can't revive a lease that
        // expired meanwhile. Decided by the row read, not by how many rows the update changed:
        // MySQL counts a row given the expiration it already has as unchanged.
        //
        // The transaction starts outside any the work has open, as every lock write does, and
        // its queries go through the ordinary connection so they join it: a query on the
        // outside handle would run in a transaction of its own and drop the row lock at once.
        self.lock_connection()?
            .transaction_with_attempts(TRANSACTION_ATTEMPTS, async |_| {
                let locks = self.connection()?.table("cache_locks");
                let held = locks
                    .clone()
                    .filter(col("key").eq(name.as_str()))
                    .select(["owner", "expiration"])
                    .use_write_connection()
                    .lock_for_update()
                    .first::<(String, Timestamp)>()
                    .await?;
                if !held.is_some_and(|(held, expires)| held == owner && expires > now()) {
                    return Ok(false);
                }
                let expiration = self.lock_expiration(ttl)?;
                locks
                    .filter(col("key").eq(name.as_str()) & col("owner").eq(owner.as_str()))
                    .update(values! { expiration: expiration })
                    .await?;

                Ok(now() < expiration)
            })
            .await
    }

    async fn lock_owner(&self, name: &str) -> laravel::Result<Option<String>> {
        let name = encode(name)?;
        let owner: Option<String> = self
            .locks()?
            .filter(col("key").eq(name.as_str()) & col("expiration").gt(now()))
            .use_write_connection()
            .value("owner")
            .await?;

        owner.map(|owner| decode(&owner)).transpose()
    }
}

/// `text` in a form every database compares byte for byte, whatever its collation: lowercase
/// ASCII letters, digits, `:`, `-`, `.` and `_` as they are, and every other byte as `~` and two
/// lowercase hex digits. Upper case, spaces, accents and the `~` itself are all escaped, so two
/// different names never compare equal, even where case, trailing spaces or accents don't count.
fn encode(text: &str) -> laravel::Result<String> {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'a'..=b'z' | b'0'..=b'9' | b':' | b'-' | b'.' | b'_' => encoded.push(char::from(byte)),
            _ => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                encoded.push('~');
                encoded.push(char::from(HEX[usize::from(byte >> 4)]));
                encoded.push(char::from(HEX[usize::from(byte & 0xf)]));
            }
        }
    }
    if encoded.len() > LONGEST {
        return Err(laravel::Error::msg(format!(
            "a cache key or lock name is too long for the `tenant-database` store: with its \
             tenant, it takes more than {LONGEST} characters once stored. Use a shorter key"
        )));
    }

    Ok(encoded)
}

/// The text `encode` wrote.
fn decode(encoded: &str) -> laravel::Result<String> {
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'~' {
            let byte = encoded
                .get(index + 1..index + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                .ok_or_else(|| laravel::Error::msg("a cache lock's owner is malformed"))?;
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }

    String::from_utf8(decoded).map_err(|_| laravel::Error::msg("a cache lock's owner is malformed"))
}

/// The integer counter `current` plus `by`.
fn add(current: &str, by: i64) -> laravel::Result<i64> {
    let current: i64 = serde_json::from_str(current).map_err(|_| {
        laravel::Error::msg("the cached value isn't an integer, so it can't be incremented")
    })?;

    current
        .checked_add(by)
        .ok_or_else(|| laravel::Error::msg("incrementing the cached value would overflow"))
}

fn now() -> Timestamp {
    laravel::now().timestamp()
}

/// When a value or lock with this lifetime expires, rounded up to the connection's `precision`,
/// as Laravel's database store does, since a write truncates a time to that precision.
fn expiration(ttl: Duration, precision: u8) -> Timestamp {
    let Ok(expires) = now().checked_add(ttl) else {
        return Timestamp::MAX;
    };
    let step = 10_i128.pow(9 - u32::from(precision.min(9)));
    let nanoseconds = expires.as_nanosecond();
    let rounded = nanoseconds + (step - nanoseconds.rem_euclid(step)) % step;

    Timestamp::from_nanosecond(rounded).unwrap_or(Timestamp::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_kept_apart_where_case_spaces_and_accents_dont_count() {
        let names = ["acme", "ACME", "Acme", "acme ", "acmé", "acme~41", "acmeA"];
        let encoded: Vec<String> = names.iter().map(|name| encode(name).unwrap()).collect();
        for (index, one) in encoded.iter().enumerate() {
            assert!(one.bytes().all(|byte| byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || b":-._~".contains(&byte)));
            for other in &encoded[index + 1..] {
                assert!(!one.eq_ignore_ascii_case(other), "{one} and {other}");
            }
            assert_eq!(decode(one).unwrap(), names[index]);
        }
    }

    #[test]
    fn a_name_too_long_to_store_is_refused() {
        assert!(encode(&"a".repeat(LONGEST)).is_ok());
        assert!(encode(&"a".repeat(LONGEST + 1)).is_err());
        // Escaped bytes count at their stored length.
        assert!(encode(&"A".repeat(LONGEST / 3 + 1)).is_err());
    }
}

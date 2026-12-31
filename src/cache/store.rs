//! A cache store that keeps each tenant's entries and locks apart from every other tenant's and
//! from central's.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as Task, Poll};
use std::time::Duration;

use laravel::cache::Store;

use crate::scope::{self, Owner};

/// A cache store that names every entry and lock after the tenant whose work uses it, so tenants
/// sharing the store, and central work, never read or replace each other's.
///
/// The package registers `tenant-memory`, built on it. Set `CACHE_STORE=tenant-memory` and the
/// ordinary `laravel::cache` calls keep tenants apart with no prefix in your code.
///
/// Wrap a store of your own to do the same:
///
/// ```no_run
/// # use laravel::prelude::*;
/// # use laravel::cache::MemoryStore as ReportsStore;
/// # async fn example(app: &mut laravel::container::Registrar) -> laravel::Result<()> {
/// app.cache().extend("tenant-reports", |_app, _definition| async {
///     Ok(tenancy::cache::TenantStore::new(ReportsStore::default()))
/// });
/// # Ok(())
/// # }
/// # fn main() {}
/// ```
///
/// Whose entry an operation reads is asked again on every operation: a tenant's, while the work
/// runs as that tenant; central's, in clean central work such as `tenancy::central(..)`. Any
/// other work gets an error, never central's entries: work outside the application, a queued
/// job before its `TenantAware` middleware, and, with `TENANCY_STRICT`, work that's neither a
/// tenant's nor central.
///
/// A store you wrap can't be flushed, since flushing it would clear every tenant's entries along
/// with whatever else shares its backend, and pruning it does nothing.
///
/// The names your store is given are only as far apart as your store keeps them. Give each
/// wrapped store, in each application, a namespace of its own in its backend, keep every name
/// exactly as it's given, never shortened or changed in case unless the backend tells every
/// name apart that way, and let nothing else write there.
pub struct TenantStore<S> {
    inner: S,
    naming: Naming,
}

/// How a store builds the names it gives its inner store.
enum Naming {
    /// A store you wrap keeps the whole key it's given, cache prefix and all, after the owner.
    Wrapped,
    /// One of the package's stores, whose backend holds this installation's entries and nothing
    /// else's, so a clean central flush may clear it.
    Packaged {
        /// The configured cache prefix, which every key and lock name arrives with.
        prefix: Arc<str>,
        /// The names' start: the prefix and the store's name.
        head: Arc<str>,
    },
}

/// Which namespace a name is in: a value and a lock with the same name are separate.
#[derive(Clone, Copy)]
enum Kind {
    Value,
    Lock,
}

impl<S: Store> TenantStore<S> {
    /// Wraps `inner`, which then receives every key and lock name with its owner in front:
    /// `tenant:{key}:{id}:value:{key}` or `central:value:{key}`.
    #[must_use]
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            naming: Naming::Wrapped,
        }
    }

    /// One of the package's own stores, named `store`, which keeps its entries in `inner` alone.
    pub(crate) fn packaged(inner: S, prefix: &str, store: &str) -> Self {
        Self {
            inner,
            naming: Naming::Packaged {
                prefix: prefix.into(),
                head: head(prefix, store).into(),
            },
        }
    }

    /// The name `key` has in the inner store for `owner`.
    fn name(&self, owner: &Owner, kind: Kind, key: &str) -> laravel::Result<String> {
        let (head, logical) = match &self.naming {
            Naming::Wrapped => ("", key),
            Naming::Packaged { prefix, head } => {
                let logical = key.strip_prefix(&**prefix).ok_or_else(|| {
                    laravel::Error::msg(
                        "a tenant cache store was given a key without the configured cache \
                         prefix, which only Laravel's cache repository adds: use the store \
                         through `laravel::cache`",
                    )
                })?;
                (&**head, logical)
            }
        };
        let kind = match kind {
            Kind::Value => "value",
            Kind::Lock => "lock",
        };

        Ok(match owner {
            Owner::Central => format!("{head}central:{kind}:{logical}"),
            Owner::Tenant { key: tenant, id } => {
                format!("{head}tenant:{tenant}:{id}:{kind}:{logical}")
            }
        })
    }

    /// The current owner and `key`'s name for it.
    fn named(&self, kind: Kind, key: &str) -> laravel::Result<(Owner, String)> {
        let owner = scope::owner()?;
        let name = self.name(&owner, kind, key)?;

        Ok((owner, name))
    }

    /// Refuses an operation that would reach past the current owner's names, unless it's used by
    /// clean central work: central, and not inside a tenant's work. A job a tenant dispatched
    /// without `TenantAware` still carries that tenant, so it counts as the tenant's work, as it
    /// does for a teardown.
    fn clean_central(operation: &str) -> laravel::Result<()> {
        let owner = scope::owner()?;
        if owner != Owner::Central || scope::in_tenant_work()? {
            return Err(laravel::Error::msg(format!(
                "a tenant can't {operation} a tenant cache store, since that would reach every \
                 tenant's entries: {operation} it from central work, outside any tenant's"
            )));
        }

        Ok(())
    }

    /// Refuses an operation that would reach past the current owner's names, unless it's one of
    /// the package's stores used by clean central work.
    fn central_only(&self, operation: &str) -> laravel::Result<()> {
        Self::clean_central(operation)?;
        if matches!(self.naming, Naming::Wrapped) {
            return Err(laravel::Error::msg(format!(
                "a cache store wrapped in `TenantStore` can't {operation}, since its backend may \
                 hold more than this store's entries"
            )));
        }

        Ok(())
    }
}

impl<S: Store> Store for TenantStore<S> {
    async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
        let (owner, name) = self.named(Kind::Value, key)?;

        Kept::new(owner, self.inner.get(&name)).await
    }

    async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> {
        let (owner, name) = self.named(Kind::Value, key)?;

        Kept::new(owner, self.inner.put(&name, value, ttl)).await
    }

    async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> {
        let (owner, name) = self.named(Kind::Value, key)?;

        Kept::new(owner, self.inner.add(&name, value, ttl)).await
    }

    async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
        let (owner, name) = self.named(Kind::Value, key)?;

        Kept::new(owner, self.inner.increment(&name, by)).await
    }

    async fn forget(&self, key: &str) -> laravel::Result<bool> {
        let (owner, name) = self.named(Kind::Value, key)?;

        Kept::new(owner, self.inner.forget(&name)).await
    }

    /// Clears every value in the store, central's and every tenant's, keeping locks. Only one of
    /// the package's stores, from clean central work, can.
    async fn flush(&self) -> laravel::Result<()> {
        self.central_only("flush")?;

        Kept::new(Owner::Central, self.inner.flush()).await
    }

    async fn increment_or_add(&self, key: &str, by: i64, ttl: Duration) -> laravel::Result<i64> {
        let (owner, name) = self.named(Kind::Value, key)?;

        Kept::new(owner, self.inner.increment_or_add(&name, by, ttl)).await
    }

    async fn compare_and_swap(
        &self,
        key: &str,
        current: Option<&str>,
        new: String,
        ttl: Duration,
    ) -> laravel::Result<bool> {
        let (owner, name) = self.named(Kind::Value, key)?;

        Kept::new(owner, self.inner.compare_and_swap(&name, current, new, ttl)).await
    }

    async fn touch(&self, key: &str, ttl: Duration) -> laravel::Result<bool> {
        let (owner, name) = self.named(Kind::Value, key)?;

        Kept::new(owner, self.inner.touch(&name, ttl)).await
    }

    async fn many(&self, keys: &[String]) -> laravel::Result<Vec<Option<String>>> {
        // Every name is built before the backend is asked for any.
        let owner = scope::owner()?;
        let names = keys
            .iter()
            .map(|key| self.name(&owner, Kind::Value, key))
            .collect::<laravel::Result<Vec<_>>>()?;

        Kept::new(owner, self.inner.many(&names)).await
    }

    async fn put_many(&self, values: Vec<(String, String)>, ttl: Duration) -> laravel::Result<()> {
        // Every name is built before any value is written.
        let owner = scope::owner()?;
        let named = values
            .into_iter()
            .map(|(key, value)| Ok((self.name(&owner, Kind::Value, &key)?, value)))
            .collect::<laravel::Result<Vec<_>>>()?;

        Kept::new(owner, self.inner.put_many(named, ttl)).await
    }

    /// Removes expired values and locks, central's and every tenant's. Only one of the package's
    /// stores, from clean central work, can.
    /// Removes expired entries, from clean central work only. A store you wrap isn't pruned,
    /// since its backend may hold more than this store's entries.
    async fn prune(&self) -> laravel::Result<bool> {
        Self::clean_central("prune")?;
        if matches!(self.naming, Naming::Wrapped) {
            return Ok(false);
        }

        Kept::new(Owner::Central, self.inner.prune()).await
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        let (who, name) = self.named(Kind::Lock, name)?;

        Kept::new(who, self.inner.acquire_lock(&name, owner, ttl)).await
    }

    async fn release_lock(&self, name: &str, owner: &str) -> laravel::Result<bool> {
        let (who, name) = self.named(Kind::Lock, name)?;

        Kept::new(who, self.inner.release_lock(&name, owner)).await
    }

    async fn force_release_lock(&self, name: &str) -> laravel::Result<()> {
        let (who, name) = self.named(Kind::Lock, name)?;

        Kept::new(who, self.inner.force_release_lock(&name)).await
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        let (who, name) = self.named(Kind::Lock, name)?;

        Kept::new(who, self.inner.refresh_lock(&name, owner, ttl)).await
    }

    async fn lock_owner(&self, name: &str) -> laravel::Result<Option<String>> {
        let (who, name) = self.named(Kind::Lock, name)?;

        Kept::new(who, self.inner.lock_owner(&name)).await
    }
}

/// A store operation polled only by work with the owner it was started for. A future moved to
/// other work partway through returns an error there rather than finish with the first owner's
/// names.
struct Kept<F> {
    owner: Owner,
    inner: Pin<Box<F>>,
}

impl<F> Kept<F> {
    fn new(owner: Owner, inner: F) -> Self {
        Self {
            owner,
            inner: Box::pin(inner),
        }
    }
}

impl<T, F: Future<Output = laravel::Result<T>>> Future for Kept<F> {
    type Output = laravel::Result<T>;

    fn poll(mut self: Pin<&mut Self>, task: &mut Task<'_>) -> Poll<Self::Output> {
        match scope::owner() {
            Ok(owner) if owner == self.owner => self.inner.as_mut().poll(task),
            Ok(_) => Poll::Ready(Err(laravel::Error::msg(
                "this cache operation started in another tenant's work, or in central work: \
                 await it in the work that started it",
            ))),
            Err(error) => Poll::Ready(Err(error)),
        }
    }
}

/// The start of every name one of the package's stores, named `store`, gives its backend: the
/// installation's cache prefix and the store's name, each escaped.
pub(crate) fn head(prefix: &str, store: &str) -> String {
    format!("{}:{}:", escape(prefix), escape(store))
}

/// `text` with `%` and `:` escaped, so a prefix or store name can't run into the owner after it.
fn escape(text: &str) -> String {
    text.replace('%', "%25").replace(':', "%3A")
}

#[test]
fn cache_names_match_the_lean_model() {
    use laravel::cache::MemoryStore;

    let wrapped = TenantStore::new(MemoryStore::default());
    let packaged = TenantStore::packaged(MemoryStore::default(), "app:", "tenant-memory");
    for line in include_str!("../../proofs/cache-names.tsv").lines() {
        let [key, id, kind, logical, expected] =
            line.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let owner = if key.is_empty() {
            Owner::Central
        } else {
            assert!(crate::tenancy::is_key(key) && scope::nameable(id));
            Owner::Tenant {
                key: key.to_owned(),
                id: scope::name_id(id),
            }
        };
        let kind = match kind {
            "value" => Kind::Value,
            "lock" => Kind::Lock,
            _ => panic!("unknown cache namespace"),
        };
        assert_eq!(wrapped.name(&owner, kind, logical).unwrap(), expected);
        assert_eq!(
            packaged
                .name(&owner, kind, &format!("app:{logical}"))
                .unwrap(),
            format!("app%3A:tenant-memory:{expected}")
        );
    }

    // These delimiters are exactly the assumptions made by CacheNames.Valid.
    for byte in 0..=u8::MAX {
        let text = char::from(byte).to_string();
        if crate::tenancy::is_key(&text) {
            assert_ne!(byte, b':');
        }
        if scope::nameable(&text) {
            assert!(!matches!(byte, b':' | b'='));
        }
    }
}

#[test]
fn store_prefixes_match_the_lean_model() {
    for line in include_str!("../../proofs/stores.tsv").lines() {
        let [prefix, store, expected] = line.split('\t').collect::<Vec<_>>().try_into().unwrap();
        assert_eq!(head(prefix, store), expected);
    }
}

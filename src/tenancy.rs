use std::collections::HashSet;
use std::sync::{Mutex, PoisonError};

use laravel::Result;
use laravel::config::database::{ConnectionConfig, Source};
use laravel::container::Inject;
use laravel::db::{self, Migrations};

use crate::config::TenancyConfig;
use crate::scope::Bound;
use crate::tenant::{Catalog, Entry};

/// The package's service: the application's tenants, and the database connection of each.
pub struct Tenancy {
    pub(crate) config: TenancyConfig,
    pub(crate) catalog: Catalog,
    pub(crate) migrations: Migrations,
    /// The central connection's name and settings, which each tenant's connection starts from.
    pub(crate) central: (String, ConnectionConfig),
    connected: Mutex<HashSet<String>>,
    /// In tests, the prefix whose leftover test databases are dropped before the first is created.
    pub(crate) sweep: Mutex<Option<String>>,
}

impl std::fmt::Debug for Tenancy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Tenancy")
            .field("tenants", &self.catalog.model)
            .field("central", &self.central.0)
            .finish_non_exhaustive()
    }
}

impl Tenancy {
    pub(crate) fn new(
        config: TenancyConfig,
        catalog: Catalog,
        migrations: Migrations,
        central: (String, ConnectionConfig),
        sweep: Option<String>,
    ) -> Self {
        Self {
            config,
            catalog,
            migrations,
            central,
            connected: Mutex::default(),
            sweep: Mutex::new(sweep),
        }
    }

    /// # Panics
    ///
    /// Panics when the application doesn't register the package's provider.
    pub(crate) async fn resolve() -> Inject<Self> {
        match laravel::resolve::<Self>().await {
            Ok(tenancy) => tenancy,
            Err(_) => panic!(
                "tenancy isn't installed: add `tenancy::TenancyServiceProvider` to `with_providers` in `src/app.rs`"
            ),
        }
    }

    pub(crate) fn central_domains(&self) -> Vec<String> {
        central_domains(&self.config)
    }

    /// The tenant key `host` names: its first label, when the rest is a central domain.
    pub(crate) fn subdomain(&self, host: &str) -> Option<String> {
        let host = host.to_ascii_lowercase();

        self.central_domains().iter().find_map(|central| {
            let key = host.strip_suffix(central.as_str())?.strip_suffix('.')?;

            Some(key.to_owned())
        })
    }

    /// The name of the tenant's database.
    pub(crate) fn database(&self, key: &str, database: Option<&str>) -> String {
        database.map_or_else(
            || format!("{}{key}", self.config.database_prefix),
            str::to_owned,
        )
    }

    /// The settings of the tenant's connection: the central connection's, pointed at the tenant's
    /// database, with a pool of the tenant's own.
    pub(crate) fn connection_config(&self, database: &str) -> Result<ConnectionConfig> {
        let Source::Url(url) = &self.central.1.source else {
            return Err(laravel::abort_with(
                500,
                format!(
                    "the `{}` connection must be configured with a URL for tenants to connect",
                    self.central.0
                ),
            ));
        };
        let mut config = self.central.1.clone();
        config.source = Source::Url(tenant_url(url, database)?);
        config.max_connections = self.config.max_connections;
        // A tenant has one database, so the central connection's read replicas don't apply to it.
        config.read = None;
        config.write = None;

        Ok(config)
    }

    /// The tenant's binding, with its connection registered. The connection opens on its first
    /// query, and closes again once it's idle.
    ///
    /// # Panics
    ///
    /// Panics when `key` can't name a database, and when the central connection has no URL to
    /// derive the tenant's from, which the provider checks when the application boots.
    pub(crate) fn bind(&self, key: &str, database: Option<&str>) -> Bound {
        assert!(
            is_key(key),
            "`{key}` can't be a tenant key: a key is made of letters, digits, `-`, and `_`"
        );
        let key = &key.to_ascii_lowercase();
        let connection = format!("tenant_{key}");
        let mut connected = self
            .connected
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !connected.contains(&connection) {
            let config = self
                .connection_config(&self.database(key, database))
                .unwrap_or_else(|error| panic!("{error}"));
            db::manager().add_connection(&connection, config);
            connected.insert(connection.clone());
        }

        Bound {
            key: key.to_owned(),
            connection,
        }
    }

    pub(crate) fn bind_entry(&self, entry: &Entry) -> Bound {
        self.bind(&entry.key, entry.database.as_deref())
    }

    /// Forgets the tenant's connection and closes its pool, as after its database is dropped.
    pub(crate) fn disconnect(&self, key: &str) {
        let connection = format!("tenant_{key}");
        if self
            .connected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&connection)
        {
            db::manager().remove_connection(&connection);
        }
    }
}

/// The hosts that serve the central application.
pub(crate) fn central_domains(config: &TenancyConfig) -> Vec<String> {
    if config.central_domains.is_empty() {
        return vec![host_of(&laravel::config().app.url).to_ascii_lowercase()];
    }

    config
        .central_domains
        .iter()
        .map(|domain| domain.trim().to_ascii_lowercase())
        .collect()
}

/// The host of a URL such as `https://example.com:8000/path`.
fn host_of(url: &str) -> &str {
    let authority = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);

    host.rsplit_once(':')
        .filter(|(_, port)| port.bytes().all(|byte| byte.is_ascii_digit()))
        .map_or(host, |(host, _)| host)
}

/// The port of a URL such as `http://localhost:8000`, when it names one.
pub(crate) fn port_of(url: &str) -> Option<&str> {
    let authority = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();

    authority
        .rsplit_once(':')
        .map(|(_, port)| port)
        .filter(|port| !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()))
}

pub(crate) fn is_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 48
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// The central connection's URL, pointed at the database `database` instead.
///
/// A SQLite tenant's file sits beside the central database's file.
pub(crate) fn tenant_url(url: &str, database: &str) -> Result<String> {
    let (location, query) = match url.split_once('?') {
        Some((location, query)) => (location, Some(query)),
        None => (url, None),
    };
    let location = if let Some(path) = location.strip_prefix("sqlite:") {
        let path = path.strip_prefix("//").unwrap_or(path);
        if path.is_empty() || path == ":memory:" {
            return Err(laravel::abort_with(
                500,
                "tenants can't live beside an in-memory SQLite database: point `DATABASE_URL` at a file",
            ));
        }
        let directory = path.rsplit_once('/').map_or("", |(directory, _)| directory);
        if directory.is_empty() {
            format!("sqlite://{database}.sqlite")
        } else {
            format!("sqlite://{directory}/{database}.sqlite")
        }
    } else {
        let Some((scheme, rest)) = location.split_once("://") else {
            return Err(laravel::abort_with(
                500,
                "the central database URL has no scheme",
            ));
        };
        let authority = rest
            .split_once('/')
            .map_or(rest, |(authority, _)| authority);

        format!("{scheme}://{authority}/{database}")
    };

    Ok(match query {
        Some(query) => format!("{location}?{query}"),
        None => location,
    })
}

#[cfg(test)]
mod tests {
    use super::{is_key, tenant_url};

    #[test]
    fn a_tenant_url_points_at_the_tenants_database() {
        let url = |url| tenant_url(url, "tenant_acme").unwrap();

        assert_eq!(
            url("postgres://app:secret@db.internal:5432/laravel"),
            "postgres://app:secret@db.internal:5432/tenant_acme"
        );
        assert_eq!(
            url("postgres://postgres@127.0.0.1/laravel?sslmode=require"),
            "postgres://postgres@127.0.0.1/tenant_acme?sslmode=require"
        );
        assert_eq!(
            url("mysql://root@127.0.0.1"),
            "mysql://root@127.0.0.1/tenant_acme"
        );
        assert_eq!(
            url("sqlite://storage/app/database.sqlite?mode=rwc"),
            "sqlite://storage/app/tenant_acme.sqlite?mode=rwc"
        );
        assert_eq!(
            url("sqlite:///var/data/central.sqlite"),
            "sqlite:///var/data/tenant_acme.sqlite"
        );
        assert_eq!(
            url("sqlite://database.sqlite"),
            "sqlite://tenant_acme.sqlite"
        );
    }

    #[test]
    fn an_in_memory_database_cant_hold_tenants() {
        assert!(tenant_url("sqlite::memory:", "tenant_acme").is_err());
    }

    #[test]
    fn keys_are_safe_to_use_in_database_names() {
        assert!(is_key("acme"));
        assert!(is_key("acme-eu_2"));
        assert!(!is_key(""));
        assert!(!is_key("acme.example"));
        assert!(!is_key("acme\"; DROP DATABASE central; --"));
        assert!(!is_key("../acme"));
    }
}

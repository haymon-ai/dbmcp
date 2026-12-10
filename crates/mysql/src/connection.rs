//! `MySQL`/`MariaDB` connection: pool cache, pool initialization, and [`Connection`] impl.
//!
//! Owns a moka cache of lazily-created per-database pools (including the default).
//! Hides every pool concern from [`MysqlBackend`](crate::MysqlBackend),
//! which composes one [`MysqlConnection`] as a field.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dbmcp_sql::Connection;
use dbmcp_sql::support::{self, Variant};
use dbmcp_types::database;
use moka::future::Cache;
use secrecy::ExposeSecret;
use sqlx::ConnectOptions;
use sqlx::mysql::{MySqlConnectOptions, MySqlDatabaseError, MySqlPool, MySqlSslMode};
use tracing::{debug, info, warn};

use crate::flavour::{self, BackendMismatch};
use crate::lexical;
use crate::queries;

/// Maximum number of cached per-database connection pools.
pub(crate) const POOL_CACHE_CAPACITY: u64 = 16;

/// Longest a released connection's default database check may take.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(2);

/// Owns every `MySqlPool` the backend uses and the logic that builds them.
#[derive(Clone)]
pub(crate) struct MysqlConnection {
    config: database::Config,
    pools: Cache<String, MySqlPool>,
    /// Set once a connection read the server version, shared by every pool.
    checked: Arc<AtomicBool>,
    /// Whether `privacy.rules` exist, for the version tier warning.
    rules: bool,
}

impl std::fmt::Debug for MysqlConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MysqlConnection")
            .field("default_db", &self.default_database_name())
            .finish_non_exhaustive()
    }
}

impl MysqlConnection {
    /// Builds the connection with an empty pool cache.
    ///
    /// Does **not** establish a database connection. All pools — including
    /// the default — are created lazily on first request via [`pool`](Self::pool).
    pub(crate) fn new(config: &database::Config, rules: bool) -> Self {
        info!(
            "MySQL lazy connection pool created (max size: {})",
            config.max_pool_size
        );

        let pools = Cache::new(POOL_CACHE_CAPACITY);

        Self {
            config: config.clone(),
            pools,
            checked: Arc::new(AtomicBool::new(false)),
            rules,
        }
    }

    /// Returns the configured default database name, or `""` if none.
    pub(crate) fn default_database_name(&self) -> &str {
        self.config.name.as_deref().filter(|n| !n.is_empty()).unwrap_or("")
    }

    /// Evicts the cached pool for `name`; it closes when its last handle drops.
    ///
    /// Idempotent — does nothing if the pool was not cached.
    pub(crate) async fn invalidate(&self, name: &str) {
        self.pools.invalidate(name).await;
    }

    /// Closes every cached pool, awaiting each clean shutdown.
    ///
    /// Idempotent — `MySqlPool::close` is safe to call more than once.
    pub(crate) async fn shutdown(&self) {
        for (_, pool) in &self.pools {
            pool.close().await;
        }
    }

    /// Creates a lazy `MySQL` pool for `database`.
    ///
    /// Combines pool lifecycle options with backend-specific connect
    /// options into a single lazy pool that establishes connections on
    /// first use. In read-only mode every new connection runs
    /// `SET SESSION TRANSACTION READ ONLY`, so the server rejects writes
    /// through any [`Connection`] method. Until `checked` is set, a new
    /// connection also reads the server version: it warns on a
    /// [`BackendMismatch`], else when the server is outside the Supported
    /// tier. That check never fails the connection.
    ///
    /// Unless read-only, a connection whose default database is no longer
    /// `database` when it returns to the pool is closed, so a `USE` the
    /// validator missed never reaches a later call.
    fn lazy_pool(&self, database: &str) -> MySqlPool {
        let config = &self.config;
        let checked = Arc::clone(&self.checked);
        let mut conn_ops = MySqlConnectOptions::new()
            .host(&config.host)
            .port(config.port)
            .username(&config.user)
            .disable_statement_logging();

        if let Some(ref password) = config.password {
            conn_ops = conn_ops.password(password.expose_secret());
        }
        if !database.is_empty() {
            conn_ops = conn_ops.database(database);
        }
        if let Some(ref charset) = config.charset {
            conn_ops = conn_ops.charset(charset);
        }

        if config.ssl {
            conn_ops = if config.ssl_verify_cert {
                conn_ops.ssl_mode(MySqlSslMode::VerifyCa)
            } else {
                conn_ops.ssl_mode(MySqlSslMode::Required)
            };
            if let Some(ref ca) = config.ssl_ca {
                conn_ops = conn_ops.ssl_ca(ca);
            }
            if let Some(ref cert) = config.ssl_cert {
                conn_ops = conn_ops.ssl_client_cert(cert);
            }
            if let Some(ref key) = config.ssl_key {
                conn_ops = conn_ops.ssl_client_key(key);
            }
        }

        let mut pool_ops = sqlx::pool::PoolOptions::new()
            .max_connections(config.max_pool_size)
            .min_connections(database::Config::DEFAULT_MIN_CONNECTIONS)
            .idle_timeout(Duration::from_secs(database::Config::DEFAULT_IDLE_TIMEOUT_SECS))
            .max_lifetime(Duration::from_secs(database::Config::DEFAULT_MAX_LIFETIME_SECS));

        if let Some(timeout) = config.connection_timeout {
            pool_ops = pool_ops.acquire_timeout(Duration::from_secs(timeout));
        }
        let read_only = config.read_only;
        let backend = config.backend;
        let rules = self.rules;
        pool_ops = pool_ops.after_connect(move |conn, _meta| {
            let checked = Arc::clone(&checked);
            Box::pin(async move {
                if read_only {
                    queries::session::read_only(&mut *conn).await?;
                }
                check_version(conn, &checked, backend, rules).await;
                Ok(())
            })
        });
        if !read_only {
            let expected: Arc<str> = database.into();
            pool_ops = pool_ops.after_release(move |conn, _meta| {
                let expected = Arc::clone(&expected);
                Box::pin(async move {
                    match tokio::time::timeout(RELEASE_TIMEOUT, queries::session::database(conn)).await {
                        Ok(Ok((found, lower_case))) => Ok(same_database(found.as_deref(), &expected, lower_case)),
                        // sqlx logs this error: keep it free of a drained statement's error text.
                        _ => Err(sqlx::Error::Protocol("default database check failed".into())),
                    }
                })
            });
        }

        pool_ops.connect_lazy_with(conn_ops)
    }
}

/// Tells whether the default database `found` is the pool's `expected` one (`""` = none).
///
/// Under `lower_case_table_names` 1 or 2 the server compares names lowercased.
fn same_database(found: Option<&[u8]>, expected: &str, lower_case: i64) -> bool {
    let found = String::from_utf8_lossy(found.unwrap_or_default());
    if lower_case == 0 {
        found == expected
    } else {
        found
            .chars()
            .flat_map(char::to_lowercase)
            .eq(expected.chars().flat_map(char::to_lowercase))
    }
}

/// Warns once per process on a [`BackendMismatch`] or a server outside Supported.
///
/// Sets `checked` only once every read succeeded, so a failed read or probe
/// leaves the check to the next connection.
async fn check_version(
    conn: &mut sqlx::MySqlConnection,
    checked: &AtomicBool,
    backend: database::Backend,
    rules: bool,
) {
    if checked.load(Ordering::Acquire) {
        return;
    }
    let Ok(version) = queries::session::version(&mut *conn).await else {
        debug!("could not read the server version; checking again on the next connection");
        return;
    };
    let server = flavour::of(&version);
    let message = if server != backend {
        Some(
            BackendMismatch {
                configured: backend,
                server,
            }
            .to_string(),
        )
    } else if let Some(line) = flavour::line(&version, server) {
        let variant = match flavour::variant(&version) {
            Some(variant) => Some(variant),
            None if backend == database::Backend::Mysql => match queries::session::aurora_version(&mut *conn).await {
                Ok(aurora) => aurora.then_some(Variant::AuroraMysql),
                Err(error) => {
                    debug!("could not probe for Aurora ({error}); checking again on the next connection");
                    return;
                }
            },
            None => None,
        };
        let tier = support::classify(backend, line, variant, false);
        support::observe(backend, line, &tier);
        tier.warning(rules)
    } else {
        debug!("could not parse the server version; skipping the version tier check");
        None
    };
    if !checked.swap(true, Ordering::AcqRel)
        && let Some(message) = message
    {
        warn!("{message}");
    }
}

impl Connection for MysqlConnection {
    type DB = sqlx::MySql;

    /// sqlx cannot send `COM_RESET_CONNECTION`; closing ends the session on the server.
    const CLOSE_AFTER_WRITE: bool = true;

    async fn pool(&self, target: Option<&str>) -> sqlx::Pool<Self::DB> {
        let database = match target {
            Some(name) if !name.is_empty() => name,
            _ => self.default_database_name(),
        };

        self.pools
            .get_with_by_ref(database, async { self.lazy_pool(database) })
            .await
    }

    fn query_timeout(&self) -> u64 {
        self.config.query_timeout
    }

    fn read_only(&self) -> bool {
        self.config.read_only
    }

    fn is_timeout(error: &sqlx::Error) -> bool {
        // 3024: MySQL `max_execution_time`; 1969: MariaDB `max_statement_time`.
        error
            .as_database_error()
            .and_then(|e| e.try_downcast_ref::<MySqlDatabaseError>())
            .is_some_and(|e| matches!(e.number(), 3024 | 1969))
    }

    async fn session_id(&self, conn: &mut sqlx::MySqlConnection) -> Result<Option<u64>, sqlx::Error> {
        let id = queries::session::id(conn).await?;
        Ok(Some(id))
    }

    async fn set_timeout(&self, conn: &mut sqlx::MySqlConnection, limit: Duration) -> Result<(), sqlx::Error> {
        queries::session::set_timeout(conn, self.config.backend, limit).await
    }

    async fn kill(conn: &mut sqlx::MySqlConnection, id: u64) -> Result<(), sqlx::Error> {
        queries::session::kill(conn, id).await
    }

    /// Checks the session's `sql_mode` and client charset, see [`lexical`].
    async fn lexing_mismatch(&self, conn: &mut sqlx::MySqlConnection) -> Result<Option<String>, sqlx::Error> {
        let (sql_mode, charset) = queries::session::lexing(conn).await?;
        Ok(lexical::mismatch(&sql_mode, &charset))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_config() -> database::Config {
        database::Config {
            backend: database::Backend::Mysql,
            host: "db.example.com".into(),
            port: 3307,
            user: "admin".into(),
            password: Some("s3cret".into()),
            name: Some("mydb".into()),
            ..database::Config::default()
        }
    }

    #[test]
    fn same_database_compares_as_the_server_names_databases() {
        assert!(same_database(Some(b"App"), "App", 0));
        assert!(!same_database(Some(b"app"), "App", 0));
        assert!(same_database(Some(b"app"), "App", 1));
        assert!(same_database(Some("café".as_bytes()), "CAFÉ", 2));
        assert!(!same_database(Some(b"other"), "app", 1));
        assert!(same_database(None, "", 0));
        assert!(!same_database(Some(b"app"), "", 0));
        assert!(!same_database(None, "app", 0));
    }

    #[tokio::test]
    async fn pool_is_idle_until_first_use() {
        let pool = MysqlConnection::new(&base_config(), false).pool(Some("mydb")).await;
        assert_eq!(pool.size(), 0, "pool should be lazy (no connections yet)");
    }

    #[tokio::test]
    async fn default_db_derived_from_config() {
        let connection = MysqlConnection::new(&base_config(), false);
        assert_eq!(connection.default_database_name(), "mydb");
    }

    #[tokio::test]
    async fn defaults_db_to_empty_when_name_missing() {
        let connection = MysqlConnection::new(
            &database::Config {
                name: None,
                ..base_config()
            },
            false,
        );
        assert_eq!(connection.default_database_name(), "");
    }

    #[tokio::test]
    async fn shutdown_is_noop_and_idempotent_on_lazy_pools() {
        let connection = MysqlConnection::new(&base_config(), false);
        connection.pool(Some("a")).await;
        connection.pool(Some("b")).await;
        connection.shutdown().await;
        connection.shutdown().await;
    }

    #[tokio::test]
    async fn repeated_lookup_reuses_the_cached_pool() {
        let connection = MysqlConnection::new(&base_config(), false);
        let first = connection.pool(Some("a")).await;
        let second = connection.pool(Some("a")).await;
        connection.pools.run_pending_tasks().await;

        assert_eq!(connection.pools.entry_count(), 1);
        first.close().await;
        assert!(second.is_closed(), "second lookup should return the same pool");
    }

    #[tokio::test]
    async fn new_database_pool_stays_open_when_the_cache_is_full_of_hot_pools() {
        let connection = MysqlConnection::new(&base_config(), false);
        for _ in 0..5 {
            for i in 0..POOL_CACHE_CAPACITY {
                connection.pool(Some(&format!("hot_{i}"))).await;
            }
            connection.pools.run_pending_tasks().await;
        }

        let pool = connection.pool(Some("new")).await;
        connection.pools.run_pending_tasks().await;
        tokio::task::yield_now().await;

        assert!(!pool.is_closed(), "a pool just handed out must not be closed");
    }

    #[tokio::test]
    async fn pool_cache_respects_capacity_const() {
        let connection = MysqlConnection::new(&base_config(), false);

        for i in 0..=POOL_CACHE_CAPACITY {
            let name = format!("db_{i}");
            connection.pool(Some(&name)).await;
        }
        connection.pools.run_pending_tasks().await;

        assert!(
            connection.pools.entry_count() <= POOL_CACHE_CAPACITY,
            "cached pools exceeded cap: {} > {POOL_CACHE_CAPACITY}",
            connection.pools.entry_count()
        );
    }
}

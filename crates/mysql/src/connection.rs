//! `MySQL`/`MariaDB` connection: per-database pool cache, pool initialization, and [`Connection`] impl.

use std::sync::Arc;
use std::time::Duration;

use dbmcp_sql::support::{Check, Report, Variant};
use dbmcp_sql::validation::returning_writes;
use dbmcp_sql::{Connection, Dialect};
use dbmcp_types::database;
use moka::future::Cache;
use secrecy::ExposeSecret;
use sqlx::ConnectOptions;
use sqlx::mysql::{MySqlConnectOptions, MySqlDatabaseError, MySqlPool, MySqlQueryResult, MySqlSslMode};
use tracing::{debug, info, warn};

use crate::flavour::{self, BackendMismatch};
use crate::lexical;
use crate::queries;

/// Maximum number of cached per-database connection pools.
pub(crate) const POOL_CACHE_CAPACITY: u64 = 16;

/// Owns every `MySqlPool` the source uses and the logic that builds them.
#[derive(Clone)]
pub(crate) struct MysqlConnection {
    config: database::Config,
    pub(crate) grace: Duration,
    pools: Cache<String, MySqlPool>,
    check: Arc<Check>,
}

impl std::fmt::Debug for MysqlConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MysqlConnection")
            .field("default_db", &self.default_database_name())
            .finish_non_exhaustive()
    }
}

impl MysqlConnection {
    /// Opens nothing: every pool, the default included, is created on the
    /// first [`pool`](Self::pool) call for its database.
    pub(crate) fn new(config: &database::Config, check: Arc<Check>) -> Self {
        info!(
            "MySQL lazy connection pool created (max size: {})",
            config.max_pool_size
        );

        let pools = Cache::new(POOL_CACHE_CAPACITY);

        Self {
            config: config.clone(),
            grace: dbmcp_sql::GRACE,
            pools,
            check,
        }
    }

    /// The server's fork; also `None` until the version check settles.
    pub(crate) fn variant(&self) -> Option<Variant> {
        self.check.observed().and_then(|observed| observed.variant)
    }

    pub(crate) fn default_database_name(&self) -> &str {
        self.config.name.as_deref().filter(|n| !n.is_empty()).unwrap_or("")
    }

    /// Evicts the cached pool for `name`; it closes when its last handle drops.
    pub(crate) async fn invalidate(&self, name: &str) {
        self.pools.invalidate(name).await;
    }

    /// Closes every cached pool and waits for each; safe to call more than once.
    pub(crate) async fn shutdown(&self) {
        for (_, pool) in &self.pools {
            pool.close().await;
        }
    }

    /// Creates a lazy `MySQL` pool for `database`.
    ///
    /// In read-only mode every new connection runs
    /// `SET SESSION TRANSACTION READ ONLY`, so the server rejects writes
    /// through any [`Connection`] method. A new connection also raises the
    /// `GROUP_CONCAT` limit and runs [`check_version`], which never fails it.
    fn lazy_pool(&self, database: &str) -> MySqlPool {
        let config = &self.config;
        let mut conn_ops = MySqlConnectOptions::new()
            .host(&config.host)
            .port(config.port)
            .username(&config.user)
            .disable_statement_logging();

        if let Some(tunnel) = config.tunnel {
            conn_ops = conn_ops
                .host(&tunnel.ip().to_string())
                .port(tunnel.port())
                .tls_sni_servername(config.host.trim_matches(['[', ']']));
        }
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
            conn_ops = conn_ops.ssl_mode(match (config.ssl_verify_cert, config.ssl_verify_identity) {
                (true, true) => MySqlSslMode::VerifyIdentity,
                (true, false) => MySqlSslMode::VerifyCa,
                (false, _) => MySqlSslMode::Required,
            });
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
        let readonly = config.readonly;
        let backend = config.backend;
        let check = Arc::clone(&self.check);
        pool_ops = pool_ops.after_connect(move |conn, _meta| {
            let check = Arc::clone(&check);
            Box::pin(async move {
                if readonly {
                    queries::session::readonly(&mut *conn).await?;
                }
                if let Err(error) = queries::session::raise_group_concat_limit(&mut *conn).await {
                    warn!("could not raise group_concat_max_len ({error}); detailed listings may be cut short");
                }
                check_version(conn, backend, &check).await;
                Ok(())
            })
        });

        pool_ops.connect_lazy_with(conn_ops)
    }
}

/// Reads the server version for [`Check::report`].
async fn check_version(conn: &mut sqlx::MySqlConnection, backend: database::Backend, check: &Check) {
    if check.settled() {
        return;
    }
    let Ok(version) = queries::session::version(&mut *conn).await else {
        debug!("could not read the server version; checking again on the next connection");
        return;
    };
    let server = flavour::of(&version);
    let report = if server != backend {
        Report::Mismatch(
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
        Report::Classified {
            line,
            variant,
            pre_release: false,
        }
    } else {
        Report::Unparsed
    };
    check.report(backend, report);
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

    fn grace(&self) -> Duration {
        self.grace
    }

    fn readonly(&self) -> bool {
        self.config.readonly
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

    /// `MariaDB` reports no affected rows for `… RETURNING`: count the returned
    /// rows instead, so a `REPLACE` that replaced a row counts 1, not 2.
    /// Results that do not pair one to one with statements keep the server's counts.
    fn counts(sql: &str, results: &[(MySqlQueryResult, u64)]) -> (u64, Option<u64>) {
        let returned = |(result, rows): &(MySqlQueryResult, u64)| *rows > 0 && result.rows_affected() == 0;
        let returning = results
            .iter()
            .any(returned)
            .then(|| returning_writes(sql, Dialect::Mariadb))
            .flatten()
            .filter(|statements| statements.len() == results.len())
            .unwrap_or_else(|| vec![false; results.len()]);
        let rows_affected = results
            .iter()
            .zip(returning)
            .map(|(pair, returning)| {
                if returning && returned(pair) {
                    pair.1
                } else {
                    pair.0.rows_affected()
                }
            })
            .sum();
        let last_insert_id = results
            .iter()
            .rev()
            .find_map(|(result, _)| Some(result.last_insert_id()).filter(|id| *id != 0));
        (rows_affected, last_insert_id)
    }

    /// Checks the session's `sql_mode` and client charset, see [`lexical`].
    async fn lexing_mismatch(&self, conn: &mut sqlx::MySqlConnection) -> Result<Option<String>, sqlx::Error> {
        let (sql_mode, charset) = queries::session::lexing(conn).await?;
        Ok(lexical::mismatch(&sql_mode, &charset))
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::io::{Read as _, Write as _};

    use dbmcp_testing::tools;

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

    #[tokio::test]
    async fn pool_is_idle_until_first_use() {
        let pool = MysqlConnection::new(&base_config(), Arc::default())
            .pool(Some("mydb"))
            .await;
        assert_eq!(pool.size(), 0, "pool should be lazy (no connections yet)");
    }

    #[tokio::test]
    async fn default_db_derived_from_config() {
        let connection = MysqlConnection::new(&base_config(), Arc::default());
        assert_eq!(connection.default_database_name(), "mydb");
    }

    #[tokio::test]
    async fn defaults_db_to_empty_when_name_missing() {
        let connection = MysqlConnection::new(
            &database::Config {
                name: None,
                ..base_config()
            },
            Arc::default(),
        );
        assert_eq!(connection.default_database_name(), "");
    }

    #[tokio::test]
    async fn shutdown_is_noop_and_idempotent_on_lazy_pools() {
        let connection = MysqlConnection::new(&base_config(), Arc::default());
        connection.pool(Some("a")).await;
        connection.pool(Some("b")).await;
        connection.shutdown().await;
        connection.shutdown().await;
    }

    #[tokio::test]
    async fn repeated_lookup_reuses_the_cached_pool() {
        let connection = MysqlConnection::new(&base_config(), Arc::default());
        let first = connection.pool(Some("a")).await;
        let second = connection.pool(Some("a")).await;
        connection.pools.run_pending_tasks().await;

        assert_eq!(connection.pools.entry_count(), 1);
        first.close().await;
        assert!(second.is_closed(), "second lookup should return the same pool");
    }

    #[tokio::test]
    async fn new_database_pool_stays_open_when_the_cache_is_full_of_hot_pools() {
        let connection = MysqlConnection::new(&base_config(), Arc::default());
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
        let connection = MysqlConnection::new(&base_config(), Arc::default());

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

    fn agree(stream: &mut std::net::TcpStream) -> std::io::Result<()> {
        // Protocol 10, version, connection id and salt, then the PROTOCOL_41 and SSL capabilities.
        let greeting = b"\x0a8.4.0\0\0\0\0\0saltsalt\0\x01\x0a\x2d\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        let length = u8::try_from(greeting.len()).expect("a short greeting");
        stream.write_all(&[length, 0, 0, 0])?;
        stream.write_all(greeting)?;
        let mut request = [0; 36];
        stream.read_exact(&mut request)
    }

    /// The first TLS record a source on `host` sends through a tunnel.
    async fn client_hello(host: &str) -> Vec<u8> {
        let host = host.to_owned();
        tools::client_hello(agree, |address| async move {
            let config = database::Config {
                host,
                tunnel: Some(address),
                ssl: true,
                ..base_config()
            };
            MysqlConnection::new(&config, Arc::default())
                .pool(None)
                .await
                .acquire()
                .await
                .ok();
        })
        .await
    }

    #[tokio::test]
    async fn verified_certificate_must_name_the_host_unless_turned_off() {
        let mode = async |ssl_verify_cert, ssl_verify_identity| {
            let config = database::Config {
                ssl: true,
                ssl_verify_cert,
                ssl_verify_identity,
                ..base_config()
            };
            MysqlConnection::new(&config, Arc::default())
                .pool(None)
                .await
                .connect_options()
                .get_ssl_mode()
        };
        assert_matches!(mode(true, true).await, MySqlSslMode::VerifyIdentity);
        assert_matches!(mode(true, false).await, MySqlSslMode::VerifyCa);
        assert_matches!(mode(false, true).await, MySqlSslMode::Required);
    }

    #[tokio::test]
    async fn tls_through_a_tunnel_names_the_configured_host() {
        let hello = client_hello("db.example.com").await;
        assert!(hello.windows(14).any(|name| name == b"db.example.com"), "{hello:?}");
    }

    #[tokio::test]
    async fn a_bracketed_ipv6_host_works_through_a_tunnel() {
        client_hello("[fd00::1]").await;
    }
}

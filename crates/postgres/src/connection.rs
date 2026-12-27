//! `PostgreSQL` connection: per-database pool cache, pool initialization, session reset on release, and [`Connection`] impl.
//!
//! Every pool resets the session of a connection in its `after_release` hook
//! ([`queries::session::reset`]), so no tool call sees the session state that
//! `DISCARD ALL` clears. The reset may take [`RESET_TIMEOUT`] (2 s). After a
//! failed or late reset sqlx closes the connection, see [`bounded_reset`].

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use dbmcp_sql::Connection;
use dbmcp_sql::support::{Check, Line, Report, Variant};
use dbmcp_types::database;
use moka::future::Cache;
use secrecy::ExposeSecret;
use sqlx::ConnectOptions;
use sqlx::postgres::{PgConnectOptions, PgPool, PgSslMode};
use tracing::{debug, info, warn};

use crate::{queries, version};

/// Why the server reads `\'` in `'…'` unlike the parser, while `standard_conforming_strings` is off.
pub(crate) const NONCONFORMING: &str = "standard_conforming_strings is off";

/// Maximum number of cached per-database connection pools.
pub(crate) const POOL_CACHE_CAPACITY: u64 = 16;

/// Time a session reset may take before the pool closes the connection.
///
/// Stays below the 3 s budget that shutdown gives the pools to close, because
/// `PgPool::close` waits for connections still in the reset.
const RESET_TIMEOUT: Duration = Duration::from_secs(2);

/// Owns every `PgPool` the source uses and the logic that builds them.
#[derive(Clone)]
pub(crate) struct PostgresConnection {
    config: database::Config,
    pools: Cache<String, PgPool>,
    check: Arc<Check>,
}

impl std::fmt::Debug for PostgresConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresConnection")
            .field("default_database_name", &self.default_database_name())
            .finish_non_exhaustive()
    }
}

impl PostgresConnection {
    /// Opens nothing: every pool, the default included, is created on the
    /// first [`pool`](Self::pool) call for its database.
    pub(crate) fn new(config: &database::Config, check: Arc<Check>) -> Self {
        info!(
            "PostgreSQL lazy connection pool created (max size: {})",
            config.max_pool_size
        );

        let pools = Cache::new(POOL_CACHE_CAPACITY);

        Self {
            config: config.clone(),
            pools,
            check,
        }
    }

    pub(crate) fn default_database_name(&self) -> &str {
        self.config
            .name
            .as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or(&self.config.user)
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
}

impl Connection for PostgresConnection {
    type DB = sqlx::Postgres;

    async fn pool(&self, target: Option<&str>) -> sqlx::Pool<Self::DB> {
        let database = match target {
            Some(name) if !name.is_empty() => name,
            _ => self.default_database_name(),
        };

        self.pools
            .get_with_by_ref(database, async {
                create_lazy_pool(&self.config, database, Arc::clone(&self.check))
            })
            .await
    }

    fn query_timeout(&self) -> u64 {
        self.config.query_timeout
    }

    fn readonly(&self) -> bool {
        self.config.readonly
    }

    fn is_timeout(error: &sqlx::Error) -> bool {
        // 57014 is shared with other cancels; only `statement_timeout` counts.
        error
            .as_database_error()
            .is_some_and(|e| e.code().as_deref() == Some("57014") && e.message().contains("statement timeout"))
    }

    async fn session_id(&self, conn: &mut sqlx::PgConnection) -> Result<Option<u64>, sqlx::Error> {
        let pid = queries::session::id(conn).await?;
        let pid = u64::try_from(pid).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
        Ok(Some(pid))
    }

    async fn set_timeout(&self, conn: &mut sqlx::PgConnection, limit: Duration) -> Result<(), sqlx::Error> {
        queries::session::set_timeout(conn, limit).await
    }

    async fn kill(conn: &mut sqlx::PgConnection, id: u64) -> Result<(), sqlx::Error> {
        let pid = i32::try_from(id).map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
        queries::session::kill(conn, pid).await
    }

    /// Checks `standard_conforming_strings`: while off, the server reads `\'` in `'…'` as an escape.
    async fn lexing_mismatch(&self, conn: &mut sqlx::PgConnection) -> Result<Option<String>, sqlx::Error> {
        let conforming = queries::session::conforming(conn).await?;
        Ok((!conforming).then(|| NONCONFORMING.into()))
    }
}
/// Creates a lazy `PostgreSQL` pool for `database`.
///
/// Never reads a `.pgpass` file, but sqlx still takes what is not set here
/// from `PG*` variables, such as `PGAPPNAME`. It prefers `PGHOSTADDR` over the
/// host and cannot clear it (0.9.1), so an IP host is set as the address too;
/// `dbmcp-config` refuses a host name. In read-only mode every connection
/// starts with `default_transaction_read_only = on` and sets it again
/// after connect, because a pooler such as `PgBouncer` can drop the
/// startup option; so the server rejects writes through any
/// [`Connection`] method. A new connection also runs [`check_version`],
/// which never fails it.
fn create_lazy_pool(config: &database::Config, database: &str, check: Arc<Check>) -> PgPool {
    let mut conn_ops = PgConnectOptions::new_without_pgpass()
        .host(&config.host)
        .port(config.port)
        .username(&config.user)
        // Always set: sqlx would send `PGPASSWORD` for an unset password.
        .password(config.password.as_ref().map_or("", |password| password.expose_secret()))
        .disable_statement_logging();

    if let Ok(address) = config.host.trim_matches(['[', ']']).parse::<IpAddr>() {
        conn_ops = conn_ops.hostaddr(address);
    }
    if let Some(tunnel) = config.tunnel {
        conn_ops = conn_ops.hostaddr(tunnel.ip()).port(tunnel.port());
        // sqlx would open a local socket for a directory and bypass the tunnel.
        if config.host.starts_with('/') {
            conn_ops = conn_ops.host(&tunnel.ip().to_string());
        }
    }
    if !database.is_empty() {
        conn_ops = conn_ops.database(database);
    }

    if config.ssl {
        conn_ops = conn_ops.ssl_mode(match (config.ssl_verify_cert, config.ssl_verify_identity) {
            (true, true) => PgSslMode::VerifyFull,
            (true, false) => PgSslMode::VerifyCa,
            (false, _) => PgSslMode::Require,
        });
        if let Some(ref ca) = config.ssl_ca {
            conn_ops = conn_ops.ssl_root_cert(ca);
        }
        if let Some(ref cert) = config.ssl_cert {
            conn_ops = conn_ops.ssl_client_cert(cert);
        }
        if let Some(ref key) = config.ssl_key {
            conn_ops = conn_ops.ssl_client_key(key);
        }
    }
    if config.readonly {
        conn_ops = conn_ops.options([("default_transaction_read_only", "on")]);
    }

    let mut pool_ops = sqlx::pool::PoolOptions::new()
        .max_connections(config.max_pool_size)
        .min_connections(database::Config::DEFAULT_MIN_CONNECTIONS)
        .idle_timeout(Duration::from_secs(database::Config::DEFAULT_IDLE_TIMEOUT_SECS))
        .max_lifetime(Duration::from_secs(database::Config::DEFAULT_MAX_LIFETIME_SECS));

    if let Some(timeout) = config.connection_timeout {
        pool_ops = pool_ops.acquire_timeout(Duration::from_secs(timeout));
    }
    let backend = config.backend;
    let readonly = config.readonly;
    pool_ops = pool_ops.after_connect(move |conn: &mut sqlx::PgConnection, _meta| {
        let check = Arc::clone(&check);
        Box::pin(async move {
            if readonly {
                queries::session::readonly(&mut *conn).await?;
            }
            check_version(conn, backend, &check).await;
            Ok(())
        })
    });
    let startup = Arc::new(queries::session::Startup {
        readonly,
        application_name: conn_ops.get_application_name().map(str::to_owned),
    });
    pool_ops = pool_ops.after_release(move |conn: &mut sqlx::PgConnection, _meta| {
        let startup = Arc::clone(&startup);
        Box::pin(async move { bounded_reset(queries::session::reset(conn, &startup)).await })
    });

    pool_ops.connect_lazy_with(conn_ops)
}

/// Reads the server version for [`Check::report`].
async fn check_version(conn: &mut sqlx::PgConnection, backend: database::Backend, check: &Check) {
    if check.settled() {
        return;
    }
    let Some(num) = conn.server_version_num() else {
        debug!("could not read the server version; checking again on the next connection");
        return;
    };
    let Ok(text) = queries::session::version(&mut *conn).await else {
        debug!("could not read the server version text; checking again on the next connection");
        return;
    };
    let variant = match version::variant(&text) {
        Some(variant) => Some(variant),
        None => match queries::session::aurora_version(&mut *conn).await {
            Ok(aurora) => aurora.then_some(Variant::AuroraPostgres),
            Err(error) => {
                debug!("could not probe for Aurora ({error}); checking again on the next connection");
                return;
            }
        },
    };
    let report = Report::Classified {
        line: Line::from_version_num(num),
        variant,
        pre_release: version::pre_release(&text),
    };
    check.report(backend, report);
}

/// Runs `reset` for at most [`RESET_TIMEOUT`]; tells sqlx how to treat the connection.
///
/// `Ok(true)` keeps the connection. A failed or late reset logs a value-free
/// warning, so no later tool call gets its session. After a database error
/// the connection still works, so `Ok(false)` closes it gracefully. After a
/// timeout or any other error the connection can hold a half-sent message,
/// so a value-free `Err` makes sqlx close it hard, as sqlx does for a broken
/// connection; sqlx logs that error's text.
async fn bounded_reset(reset: impl Future<Output = Result<(), sqlx::Error>>) -> Result<bool, sqlx::Error> {
    match tokio::time::timeout(RESET_TIMEOUT, reset).await {
        Ok(Ok(())) => Ok(true),
        Ok(Err(error)) => match ResetFailure::of(&error) {
            ResetFailure::Code(code) => {
                warn!(code = %code, "session reset failed; closing the connection");
                Ok(false)
            }
            ResetFailure::Kind(kind) => {
                warn!(kind = %kind, "session reset failed; closing the connection");
                Err(sqlx::Error::Protocol("session reset failed".into()))
            }
        },
        Err(_) => {
            warn!("session reset did not finish within 2s; closing the connection");
            Err(sqlx::Error::Protocol("session reset timed out".into()))
        }
    }
}

/// The value-free part of an error from a failed session reset.
///
/// A database error can quote user values, so a warning names only its
/// SQLSTATE; any other error, only its class.
#[derive(Debug, PartialEq, Eq)]
enum ResetFailure {
    /// The SQLSTATE of a database error, such as `25001`.
    Code(String),
    /// The class of any other error: `io`, `tls`, `protocol`, or `other`.
    Kind(&'static str),
}

impl ResetFailure {
    fn of(error: &sqlx::Error) -> Self {
        match error {
            sqlx::Error::Database(e) => match e.code() {
                Some(code) => Self::Code(code.into_owned()),
                None => Self::Kind("other"),
            },
            sqlx::Error::Io(_) => Self::Kind("io"),
            sqlx::Error::Tls(_) => Self::Kind("tls"),
            sqlx::Error::Protocol(_) => Self::Kind("protocol"),
            _ => Self::Kind("other"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::io::{Read as _, Write as _};

    use dbmcp_backend::testing::tls_server;

    use super::*;

    /// A database error that quotes a value, as a constraint error can.
    #[derive(Debug, thiserror::Error)]
    #[error("Key (email)=(alice@example.com) already exists.")]
    struct QuotingError;

    impl sqlx::error::DatabaseError for QuotingError {
        fn message(&self) -> &'static str {
            "Key (email)=(alice@example.com) already exists."
        }

        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            Some("23505".into())
        }

        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::UniqueViolation
        }
    }

    #[derive(Clone, Default)]
    struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("capture lock").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Capture {
        /// Sends this thread's log output to the capture until the guard drops.
        fn install(&self) -> tracing::subscriber::DefaultGuard {
            let writer = self.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(move || writer.clone())
                .with_ansi(false)
                .finish();
            tracing::subscriber::set_default(subscriber)
        }

        fn logs(&self) -> String {
            String::from_utf8(self.0.lock().expect("capture lock").clone()).expect("utf8")
        }
    }

    #[tokio::test(start_paused = true)]
    async fn reset_that_never_finishes_closes_the_connection_hard_after_2s() {
        let capture = Capture::default();
        let _guard = capture.install();

        let error = bounded_reset(std::future::pending())
            .await
            .expect_err("a hung reset must close the connection hard");

        assert_eq!(
            error.to_string(),
            "encountered unexpected or invalid data: session reset timed out"
        );
        let logs = capture.logs();
        assert!(logs.contains("WARN"), "{logs}");
        assert!(
            logs.contains("session reset did not finish within 2s; closing the connection"),
            "{logs}"
        );
    }

    #[tokio::test]
    async fn reset_that_breaks_the_connection_closes_it_hard_without_the_error_text() {
        let capture = Capture::default();
        let _guard = capture.install();

        let error = bounded_reset(async { Err(sqlx::Error::Io(std::io::Error::other("alice@example.com"))) })
            .await
            .expect_err("a broken connection must close hard");

        assert!(!error.to_string().contains("alice@example.com"), "{error}");
        let logs = capture.logs();
        assert!(logs.contains("kind=io"), "{logs}");
        assert!(!logs.contains("alice@example.com"), "{logs}");
    }

    #[tokio::test]
    async fn failed_reset_closes_the_connection_and_logs_only_the_sqlstate() {
        let capture = Capture::default();
        let _guard = capture.install();

        let reuse = bounded_reset(async { Err(sqlx::Error::Database(Box::new(QuotingError))) })
            .await
            .expect("a database error closes the connection gracefully");

        assert!(!reuse, "a failed reset must close the connection");
        let logs = capture.logs();
        assert!(logs.contains("WARN"), "{logs}");
        assert!(logs.contains("code=23505"), "{logs}");
        assert!(!logs.contains("alice@example.com"), "{logs}");
    }

    #[tokio::test]
    async fn reset_that_succeeds_keeps_the_connection() {
        assert!(bounded_reset(async { Ok(()) }).await.expect("reset succeeds"));
    }

    #[test]
    fn reset_failure_names_the_sqlstate_of_a_database_error() {
        let error = sqlx::Error::Database(Box::new(QuotingError));
        assert_eq!(ResetFailure::of(&error), ResetFailure::Code("23505".into()));
    }

    #[test]
    fn reset_failure_names_the_class_of_other_errors() {
        let cases = [
            (sqlx::Error::Io(std::io::Error::other("alice@example.com")), "io"),
            (sqlx::Error::Tls("alice@example.com".into()), "tls"),
            (sqlx::Error::Protocol("alice@example.com".into()), "protocol"),
            (sqlx::Error::PoolTimedOut, "other"),
        ];
        for (error, kind) in cases {
            assert_eq!(ResetFailure::of(&error), ResetFailure::Kind(kind), "{error}");
        }
    }

    fn base_config() -> database::Config {
        database::Config {
            backend: database::Backend::Postgres,
            host: "pg.example.com".into(),
            port: 5433,
            user: "pgadmin".into(),
            password: Some("pgpass".into()),
            name: Some("mydb".into()),
            ..database::Config::default()
        }
    }

    #[tokio::test]
    async fn create_lazy_pool_returns_idle_pool() {
        let pool = create_lazy_pool(&base_config(), "mydb", Arc::default());
        assert_eq!(pool.size(), 0, "pool should be lazy (no connections yet)");
    }

    #[tokio::test]
    async fn default_database_name_derived_from_config() {
        let connection = PostgresConnection::new(&base_config(), Arc::default());
        assert_eq!(connection.default_database_name(), "mydb");
    }

    #[tokio::test]
    async fn defaults_db_to_username_when_name_missing() {
        let connection = PostgresConnection::new(
            &database::Config {
                name: None,
                ..base_config()
            },
            Arc::default(),
        );
        assert_eq!(connection.default_database_name(), "pgadmin");
    }

    #[tokio::test]
    async fn shutdown_is_noop_and_idempotent_on_lazy_pools() {
        let connection = PostgresConnection::new(&base_config(), Arc::default());
        connection.pool(Some("a")).await;
        connection.pool(Some("b")).await;
        connection.shutdown().await;
        connection.shutdown().await;
    }

    #[tokio::test]
    async fn repeated_lookup_reuses_the_cached_pool() {
        let connection = PostgresConnection::new(&base_config(), Arc::default());
        let first = connection.pool(Some("a")).await;
        let second = connection.pool(Some("a")).await;
        connection.pools.run_pending_tasks().await;

        assert_eq!(connection.pools.entry_count(), 1);
        first.close().await;
        assert!(second.is_closed(), "second lookup should return the same pool");
    }

    #[tokio::test]
    async fn new_database_pool_stays_open_when_the_cache_is_full_of_hot_pools() {
        let connection = PostgresConnection::new(&base_config(), Arc::default());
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
        let connection = PostgresConnection::new(&base_config(), Arc::default());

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
        let mut request = [0; 8];
        stream.read_exact(&mut request)?;
        stream.write_all(b"S")
    }

    /// The first TLS record a source on `host` sends through a tunnel.
    async fn client_hello(host: &str) -> Vec<u8> {
        let (address, hello) = tls_server(agree);
        let config = database::Config {
            host: host.into(),
            tunnel: Some(address),
            ssl: true,
            ..base_config()
        };
        let pool = create_lazy_pool(&config, "mydb", Arc::default());
        let connect = tokio::spawn(async move { pool.acquire().await.map(drop) });
        let record = tokio::task::spawn_blocking(move || hello.recv_timeout(Duration::from_secs(5)))
            .await
            .expect("receiver task");
        connect.abort();
        record.expect("the driver connects to the tunnel address and starts TLS")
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
            create_lazy_pool(&config, "mydb", Arc::default())
                .connect_options()
                .get_ssl_mode()
        };
        assert_matches!(mode(true, true).await, PgSslMode::VerifyFull);
        assert_matches!(mode(true, false).await, PgSslMode::VerifyCa);
        assert_matches!(mode(false, true).await, PgSslMode::Require);
    }

    #[tokio::test]
    async fn tls_through_a_tunnel_names_the_configured_host() {
        let hello = client_hello("pg.example.com").await;
        assert!(hello.windows(14).any(|name| name == b"pg.example.com"), "{hello:?}");
    }

    #[tokio::test]
    async fn a_socket_directory_does_not_bypass_the_tunnel() {
        client_hello("/run/postgresql").await;
    }
}

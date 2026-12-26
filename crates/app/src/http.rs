//! HTTP transport.
//!
//! Runs the MCP server over Streamable HTTP with CORS support and
//! optional bearer-token authentication, beside the unauthenticated
//! [`probe`] routes. Requests share the source's connection pools.

use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use dbmcp_mcp::Server;
use dbmcp_types::http;
use rmcp::ServerHandler;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};
use std::future::IntoFuture as _;
use std::sync::Arc;
use subtle::ConstantTimeEq;
use tokio_util::sync::CancellationToken;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tracing::{info, warn};

use crate::error::ErrorKind;
use crate::extension::Plugged;
use crate::lifecycle::DRAIN_TIMEOUT;
use crate::probe;

/// Serves MCP over Streamable HTTP on the configured host and port.
///
/// Requests share `server`'s connection pools. Once `signal` resolves it
/// stops accepting, cancels running tool calls, and returns once open
/// connections close or [`DRAIN_TIMEOUT`] later; connections still open
/// then die with the runtime.
///
/// # Errors
///
/// Returns an error if TCP bind fails (port in use, permission denied)
/// or the HTTP service fails to serve.
pub(crate) async fn serve(
    server: &Server,
    config: &http::Config,
    extensions: &[Box<dyn Plugged>],
    signal: impl Future<Output = ()> + Send + 'static,
) -> Result<(), ErrorKind> {
    let cancel_token = CancellationToken::new();
    let router = build_http_router(config, server, extensions, &cancel_token);

    let bind_addr = format!("{}:{}", config.host, config.port);
    info!("Starting MCP server via HTTP transport on {bind_addr}...");

    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .map_err(ErrorKind::Bind)?;
    info!("Listening on http://{bind_addr}/mcp");
    info!("Health probes on http://{bind_addr}/healthz and /readyz");
    let authenticators = authenticators(extensions);
    if !authenticators.is_empty() {
        info!("Requests are authenticated by {}", authenticators.join(", "));
        if config.auth_token.is_some() {
            warn!("http.auth_token is ignored: an extension authenticates requests instead");
        }
    } else if config.auth_token.is_some() {
        info!("Bearer token authentication enabled");
    } else if config.is_loopback() {
        info!("Bearer token authentication disabled (loopback bind)");
    } else {
        warn!(
            "Bearer token authentication DISABLED on non-loopback bind {bind_addr}; \
             anyone who can reach this port can access the database"
        );
    }

    let cancelled = cancel_token.clone();
    let serving = axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            signal.await;
            cancel_token.cancel();
        })
        .into_future();
    tokio::select! {
        result = serving => result?,
        () = async {
            cancelled.cancelled().await;
            tokio::time::sleep(DRAIN_TIMEOUT).await;
        } => warn!("connections still open {DRAIN_TIMEOUT:?} after the shutdown signal; closing them"),
    }
    Ok(())
}

/// The type names of the extensions that authenticate requests.
fn authenticators(extensions: &[Box<dyn Plugged>]) -> Vec<&'static str> {
    extensions
        .iter()
        .filter_map(|extension| extension.authenticator())
        .collect()
}

/// Builds the axum router that serves MCP over Streamable HTTP.
///
/// Wires the configured allowed-origins list into BOTH the rmcp
/// server-side Origin validator and the tower-http CORS preflight layer,
/// which match entries with the same rules via [`dbmcp_types::http::AllowedOrigins`]. An
/// empty list disables rmcp's validator but grants no CORS access, so
/// browsers stay blocked. When an auth token is configured, every request
/// must pass [`require_bearer`] before it reaches the MCP service, unless an
/// extension authenticates requests in its place. The
/// [`probe`] routes sit beside the MCP service, outside bearer auth and
/// rmcp's Host/Origin validation, so probes need no credentials. CORS
/// stays outermost so browser preflights, which never carry credentials,
/// are answered without authentication.
fn build_http_router(
    http_config: &http::Config,
    server: &Server,
    extensions: &[Box<dyn Plugged>],
    cancel_token: &CancellationToken,
) -> axum::Router {
    let pinged = server.clone();
    let probes = probe::router(
        move || -> probe::PingFuture {
            let server = pinged.clone();
            Box::pin(async move { server.ping().await })
        },
        cancel_token.clone(),
    );
    let mcp_server = server.clone();
    let mut mcp = router(move || mcp_server.clone(), http_config, cancel_token);
    if let Some(token) = &http_config.auth_token
        && authenticators(extensions).is_empty()
    {
        mcp = mcp.layer(axum::middleware::from_fn_with_state(
            BearerAuth::new(token.expose_secret()),
            require_bearer,
        ));
    }
    for extension in extensions {
        mcp = extension.route(mcp);
    }
    probes.merge(mcp).layer(build_cors_layer(http_config))
}

/// The stateless `/mcp` route; rmcp checks Origin and Host.
pub(crate) fn router<H: ServerHandler>(
    server: impl Fn() -> H + Send + Sync + 'static,
    http_config: &http::Config,
    cancel_token: &CancellationToken,
) -> axum::Router {
    let service = StreamableHttpService::new(
        move || Ok(server()),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_cancellation_token(cancel_token.child_token())
            .with_allowed_hosts(http_config.allowed_hosts.clone())
            .with_allowed_origins(http_config.allowed_origins.clone()),
    );
    axum::Router::new().nest_service("/mcp", service)
}

/// SHA-256 digest of the expected bearer token.
///
/// Comparing fixed-length digests in constant time hides both the token
/// contents and its length from timing side channels.
#[derive(Clone)]
struct BearerAuth(Arc<[u8]>);

impl BearerAuth {
    fn new(token: &str) -> Self {
        Self(Sha256::digest(token.trim().as_bytes()).to_vec().into())
    }

    fn matches(&self, presented: &str) -> bool {
        Sha256::digest(presented.as_bytes()).as_slice().ct_eq(&self.0).into()
    }
}

/// Rejects requests lacking a valid `Authorization: Bearer <token>` header.
async fn require_bearer(State(auth): State<BearerAuth>, request: Request, next: Next) -> Response {
    let presented = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token.trim());

    if presented.is_some_and(|token| auth.matches(token)) {
        next.run(request).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, r#"Bearer realm="dbmcp""#)],
            "Unauthorized",
        )
            .into_response()
    }
}

/// Builds a CORS layer from the configured allowed origins.
///
/// Uses the same `(scheme, host, port)` matching as rmcp, including the
/// `:*` port wildcard, instead of tower-http's exact string matching.
fn build_cors_layer(http_config: &http::Config) -> CorsLayer {
    let origins = http::AllowedOrigins::new(&http_config.allowed_origins);

    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, _| origins.allows(origin)))
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::OPTIONS,
        ])
        .allow_headers([header::CONTENT_TYPE, header::ACCEPT, header::AUTHORIZATION])
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Mutex;

    use axum::body::{Body, to_bytes};
    use axum::http::{HeaderValue, Method, Request, request::Builder};
    use dbmcp_mcp::{CallObserver, CallRecord};
    use dbmcp_policy::Process;
    use dbmcp_types::{Source, database};
    use rmcp::model::Implementation;
    use secrecy::SecretString;
    use tower::ServiceExt;

    use crate::Extension;
    use crate::extension::plug;
    use crate::metrics::Metrics;
    use crate::observers::Observers;

    fn sqlite_memory_db_config() -> database::Config {
        database::Config {
            backend: database::Backend::Sqlite,
            name: Some(":memory:".into()),
            ..database::Config::default()
        }
    }

    const TEST_TOKEN: &str = "test-token-123";

    async fn router_with_origins(origins: Vec<String>) -> axum::Router {
        router_with(origins, None, &[], Metrics::new([])).await
    }

    /// A router with the default origins and [`TEST_TOKEN`].
    async fn router_with_token(extensions: &[Box<dyn Plugged>]) -> axum::Router {
        router_with(
            http::Config::default_allowed_origins(),
            Some(TEST_TOKEN.into()),
            extensions,
            Metrics::new([]),
        )
        .await
    }

    async fn router_with(
        origins: Vec<String>,
        auth_token: Option<String>,
        extensions: &[Box<dyn Plugged>],
        observer: impl CallObserver,
    ) -> axum::Router {
        let http_config = http::Config {
            host: http::Config::DEFAULT_HOST.into(),
            port: http::Config::DEFAULT_PORT,
            allowed_origins: origins,
            allowed_hosts: http::Config::default_allowed_hosts(),
            auth_token: auth_token.map(SecretString::from),
            allow_unauthenticated: false,
        };
        let source = Source {
            id: Source::DEFAULT_ID.to_owned(),
            database: sqlite_memory_db_config(),
            privacy: None,
            ssh: None,
        };
        let process = Process::new([]).expect("process builds");
        let (mounts, _, _) =
            crate::sources::split(crate::sources::build(&process, &[source]).await.expect("source builds"));
        let server = Server::new(Implementation::new("test", "0"), observer, mounts);
        let cancel = CancellationToken::new();
        build_http_router(&http_config, &server, extensions, &cancel)
    }

    async fn send(router: axum::Router, request: Request<Body>) -> (StatusCode, String) {
        let response = router.oneshot(request).await.expect("oneshot");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.expect("body bytes");
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    fn mcp_post(uri: &str) -> Builder {
        Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(header::HOST, "localhost")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
    }

    #[tokio::test]
    async fn disallowed_origin_returns_403() {
        let router = router_with_origins(http::Config::default_allowed_origins()).await;
        let request = mcp_post("/mcp/")
            .header(header::ORIGIN, "https://evil.example")
            .body(Body::from(INITIALIZE))
            .expect("build request");
        let (status, body) = send(router, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "body={body}");
        assert_eq!(body, "Forbidden: Origin header is not allowed");
    }

    #[tokio::test]
    async fn disallowed_host_returns_403() {
        let router = router_with_origins(http::Config::default_allowed_origins()).await;
        let request = Request::builder()
            .method(Method::POST)
            .uri("/mcp/")
            .header(header::HOST, "evil.example")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(Body::from(INITIALIZE))
            .expect("build request");
        let (status, body) = send(router, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "body={body}");
        assert_eq!(body, "Forbidden: Host header is not allowed");
    }

    #[tokio::test]
    async fn malformed_origin_non_utf8_returns_403() {
        let router = router_with_origins(http::Config::default_allowed_origins()).await;
        let mut request = mcp_post("/mcp/").body(Body::from(INITIALIZE)).expect("build request");
        request.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_bytes(&[0xFF, 0xFE]).expect("non-utf8 header value"),
        );
        let (status, body) = send(router, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "body={body}");
        assert_eq!(body, "Forbidden: Invalid Origin header encoding");
    }

    #[tokio::test]
    async fn malformed_origin_unparseable_returns_403() {
        let router = router_with_origins(http::Config::default_allowed_origins()).await;
        let request = mcp_post("/mcp/")
            .header(header::ORIGIN, "not a url")
            .body(Body::from(INITIALIZE))
            .expect("build request");
        let (status, body) = send(router, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "body={body}");
        assert_eq!(body, "Forbidden: Invalid Origin header");
    }

    fn preflight(origin: &str) -> Request<Body> {
        Request::builder()
            .method(Method::OPTIONS)
            .uri("/mcp/")
            .header(header::HOST, "localhost")
            .header(header::ORIGIN, origin)
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "authorization, content-type")
            .body(Body::empty())
            .expect("build request")
    }

    const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}"#;

    /// Asserts the CORS layer and rmcp's validator both accept or both reject `origin`.
    async fn assert_origin(origins: &[impl AsRef<str>], origin: &str, allowed: bool) {
        let origins: Vec<String> = origins.iter().map(|o| o.as_ref().to_owned()).collect();
        let context = format!("origins={origins:?} origin={origin}");
        let router = router_with_origins(origins).await;

        let response = router.clone().oneshot(preflight(origin)).await.expect("oneshot");
        let allow_origin = response.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN);
        let post = mcp_post("/mcp/")
            .header(header::ORIGIN, origin)
            .body(Body::from(INITIALIZE))
            .expect("build request");
        let (status, body) = send(router, post).await;

        if allowed {
            assert_eq!(
                allow_origin.and_then(|v| v.to_str().ok()),
                Some(origin),
                "preflight {context}"
            );
            assert_eq!(status, StatusCode::OK, "POST {context} body={body}");
        } else {
            assert_eq!(allow_origin, None, "preflight {context}");
            assert_eq!(status, StatusCode::FORBIDDEN, "POST {context} body={body}");
            assert_eq!(body, "Forbidden: Origin header is not allowed", "POST {context}");
        }
    }

    /// Pins [`dbmcp_types::http::AllowedOrigins`] to rmcp's private matcher.
    ///
    /// Every case runs through both the CORS preflight and rmcp's
    /// validator, so an rmcp upgrade that changes Origin semantics fails
    /// here instead of silently splitting the two layers.
    #[tokio::test]
    async fn cors_and_rmcp_agree_on_origin_matching() {
        let cases: &[(&[&str], &str, bool)] = &[
            (&["http://app.example:*"], "http://app.example", true),
            (&["http://app.example:*"], "http://app.example:5173", true),
            (&["http://app.example:8080"], "http://app.example:8080", true),
            (&["http://app.example:8080"], "http://app.example:9090", false),
            (&["http://app.example:8080"], "http://app.example", false),
            (&["https://app.example:443"], "https://app.example", true),
            (&["https://app.example:443"], "http://app.example", false),
            (&["http://app.example"], "http://app.example", true),
            (&["http://app.example"], "http://app.example:5173", true),
            (&["HTTP://App.Example:*"], "http://APP.example:3000", true),
            (&["http://[::1]:*"], "http://[::1]:8080", true),
            (&["http://[::1]:*"], "http://[::2]:8080", false),
            (&["null"], "null", true),
            (&["http://app.example:*"], "null", false),
            (&["http://app.example:*"], "https://app.example", false),
            (&["http://app.example:*"], "http://evil.example", false),
            (&["not a url", "http://app.example:*"], "http://app.example", true),
        ];
        for (origins, origin, allowed) in cases {
            assert_origin(origins, origin, *allowed).await;
        }
    }

    #[tokio::test]
    async fn default_origins_allow_any_local_port() {
        for (origin, allowed) in [
            ("http://localhost", true),
            ("http://localhost:5173", true),
            ("http://127.0.0.1:3000", true),
            ("https://localhost:8443", true),
            ("https://127.0.0.1", true),
            ("http://[::1]:5173", true),
            ("http://evil.example:5173", false),
        ] {
            assert_origin(&http::Config::default_allowed_origins(), origin, allowed).await;
        }
    }

    #[tokio::test]
    async fn missing_origin_passes_validator() {
        let router = router_with_origins(http::Config::default_allowed_origins()).await;
        let request = mcp_post("/mcp/").body(Body::from(INITIALIZE)).expect("build request");
        let (status, body) = send(router, request).await;
        assert_eq!(status, StatusCode::OK, "body={body}");
    }

    #[tokio::test]
    async fn empty_allowlist_skips_origin_check() {
        let router = router_with_origins(vec![]).await;
        let request = mcp_post("/mcp/")
            .header(header::ORIGIN, "https://evil.example")
            .body(Body::from(INITIALIZE))
            .expect("build request");
        let (status, body) = send(router, request).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "empty allowlist must not reject Origin: body={body}"
        );
    }

    async fn assert_unauthorized(request: Request<Body>) {
        let response = router_with_token(&[]).await.oneshot(request).await.expect("oneshot");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::WWW_AUTHENTICATE),
            Some(&HeaderValue::from_static(r#"Bearer realm="dbmcp""#))
        );
    }

    #[tokio::test]
    async fn token_missing_header_returns_401() {
        assert_unauthorized(mcp_post("/mcp/").body(Body::from(INITIALIZE)).expect("build request")).await;
    }

    #[tokio::test]
    async fn token_wrong_value_returns_401() {
        let request = mcp_post("/mcp/")
            .header(header::AUTHORIZATION, "Bearer garbage")
            .body(Body::from(INITIALIZE))
            .expect("build request");
        assert_unauthorized(request).await;
    }

    #[tokio::test]
    async fn token_wrong_scheme_returns_401() {
        let request = mcp_post("/mcp/")
            .header(header::AUTHORIZATION, format!("Basic {TEST_TOKEN}"))
            .body(Body::from(INITIALIZE))
            .expect("build request");
        assert_unauthorized(request).await;
    }

    #[tokio::test]
    async fn token_prefix_of_expected_returns_401() {
        let request = mcp_post("/mcp/")
            .header(header::AUTHORIZATION, "Bearer test-token")
            .body(Body::from(INITIALIZE))
            .expect("build request");
        assert_unauthorized(request).await;
    }

    #[tokio::test]
    async fn token_valid_passes_auth() {
        for scheme in ["Bearer", "bearer"] {
            let request = mcp_post("/mcp/")
                .header(header::AUTHORIZATION, format!("{scheme} {TEST_TOKEN}"))
                .body(Body::from(INITIALIZE))
                .expect("build request");
            let (status, body) = send(router_with_token(&[]).await, request).await;
            assert_eq!(status, StatusCode::OK, "scheme={scheme} body={body}");
        }
    }

    #[tokio::test]
    async fn token_valid_still_enforces_host_allowlist() {
        let request = Request::builder()
            .method(Method::POST)
            .uri("/mcp/")
            .header(header::HOST, "evil.example")
            .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(Body::from(INITIALIZE))
            .expect("build request");
        let (status, body) = send(router_with_token(&[]).await, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "body={body}");
        assert_eq!(body, "Forbidden: Host header is not allowed");
    }

    #[tokio::test]
    async fn token_cors_preflight_skips_auth() {
        let response = router_with_token(&[])
            .await
            .oneshot(preflight("http://localhost"))
            .await
            .expect("oneshot");
        assert!(response.status().is_success(), "status={}", response.status());
    }

    fn probe(uri: &str, host: &str) -> Request<Body> {
        Request::builder()
            .method(Method::GET)
            .uri(uri)
            .header(header::HOST, host)
            .body(Body::empty())
            .expect("build request")
    }

    #[tokio::test]
    async fn healthz_returns_200_without_token() {
        let (status, body) = send(router_with_token(&[]).await, probe("/healthz", "localhost")).await;
        assert_eq!(status, StatusCode::OK, "body={body}");
        assert_eq!(body, "ok");
    }

    #[tokio::test]
    async fn probes_skip_host_validation() {
        for uri in ["/healthz", "/readyz"] {
            let (status, body) = send(router_with_token(&[]).await, probe(uri, "evil.example")).await;
            assert_eq!(status, StatusCode::OK, "uri={uri} body={body}");
        }
    }

    #[derive(Debug)]
    struct Metadata;

    impl Extension for Metadata {
        type Config = ();

        fn route(&self, router: axum::Router) -> axum::Router {
            router.route("/metadata", axum::routing::get(|| async { "metadata" }))
        }
    }

    #[tokio::test]
    async fn an_extension_route_skips_the_bearer_check() {
        let router = router_with_token(&[plug(Metadata)]).await;

        let (status, body) = send(router, probe("/metadata", "localhost")).await;

        assert_eq!((status, body.as_str()), (StatusCode::OK, "metadata"));
    }

    /// Authenticates `/mcp` by its own bearer token when `on`.
    #[derive(Debug)]
    struct Doorman {
        on: bool,
    }

    impl Extension for Doorman {
        type Config = ();

        fn authenticates(&self) -> bool {
            self.on
        }

        fn route(&self, router: axum::Router) -> axum::Router {
            if !self.on {
                return router;
            }
            router.layer(axum::middleware::from_fn_with_state(
                BearerAuth::new("own"),
                require_bearer,
            ))
        }
    }

    /// The status and body of an `initialize` presenting `token` to `doorman` beside [`TEST_TOKEN`].
    async fn knock(doorman: Doorman, token: &str) -> (StatusCode, String) {
        let mut extension = plug(doorman);
        extension
            .check(&dbmcp_config::Sections::default())
            .expect("no sections");
        let live = tokio::sync::watch::Sender::new(Arc::new(dbmcp_types::Config {
            transport: dbmcp_types::Transport::Http,
            sources: Vec::new(),
            http: None,
            telemetry: Err(dbmcp_types::telemetry::Off::Mode),
            hotreload: false,
        }));
        let reloads = tokio::sync::watch::Sender::new(None);
        extension
            .init(live.subscribe(), reloads.subscribe())
            .expect("initialises");
        let request = mcp_post("/mcp/")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::from(INITIALIZE))
            .expect("build request");
        send(router_with_token(&[extension]).await, request).await
    }

    #[tokio::test]
    async fn an_extension_that_authenticates_replaces_the_bearer_check() {
        let (status, body) = knock(Doorman { on: true }, "own").await;
        assert_eq!(status, StatusCode::OK, "body={body}");

        let (status, body) = knock(Doorman { on: true }, TEST_TOKEN).await;
        assert_eq!((status, body.as_str()), (StatusCode::UNAUTHORIZED, "Unauthorized"));
    }

    #[tokio::test]
    async fn an_extension_that_does_not_authenticate_keeps_the_bearer_check() {
        let (status, body) = knock(Doorman { on: false }, "own").await;
        assert_eq!((status, body.as_str()), (StatusCode::UNAUTHORIZED, "Unauthorized"));

        let (status, body) = knock(Doorman { on: false }, TEST_TOKEN).await;
        assert_eq!(status, StatusCode::OK, "body={body}");
    }

    #[derive(Debug)]
    struct Tag(&'static str);

    impl Extension for Tag {
        type Config = ();

        fn route(&self, router: axum::Router) -> axum::Router {
            let name = HeaderValue::from_static(self.0);
            router.layer(axum::middleware::from_fn(move |request: Request<Body>, next: Next| {
                let name = name.clone();
                async move {
                    let mut response = next.run(request).await;
                    response.headers_mut().append("x-order", name);
                    response
                }
            }))
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Identity(&'static str);

    #[derive(Debug)]
    struct SignedIn;

    impl Extension for SignedIn {
        type Config = ();

        fn route(&self, router: axum::Router) -> axum::Router {
            router.layer(axum::Extension(Identity("jane")))
        }
    }

    #[derive(Clone, Debug, Default)]
    struct Callers(Arc<Mutex<Vec<Option<Identity>>>>);

    impl CallObserver for Callers {
        fn on_call(&self, record: &CallRecord<'_>) {
            let caller = record.caller.get::<Identity>().cloned();
            self.0.lock().expect("callers lock").push(caller);
        }
    }

    const OBJECTS: &str =
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"objects","arguments":{}}}"#;

    #[tokio::test]
    async fn the_call_observer_sees_the_caller_an_extension_inserted() {
        let callers = Callers::default();
        let router = router_with(
            http::Config::default_allowed_origins(),
            Some(TEST_TOKEN.into()),
            &[plug(SignedIn)],
            callers.clone(),
        )
        .await;
        let request = mcp_post("/mcp/")
            .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
            .body(Body::from(OBJECTS))
            .expect("build request");

        let (status, body) = send(router, request).await;

        assert_eq!(status, StatusCode::OK, "body={body}");
        assert_eq!(*callers.0.lock().expect("callers lock"), [Some(Identity("jane"))]);
    }

    /// Observes with `callers`, or panics on every call when `None`.
    #[derive(Debug)]
    struct Watching(Option<Callers>);

    impl Extension for Watching {
        type Config = ();

        fn observer(&self) -> Option<Arc<dyn CallObserver>> {
            Some(match &self.0 {
                Some(callers) => Arc::new(callers.clone()),
                None => Arc::new(Panicking),
            })
        }
    }

    struct Panicking;

    impl CallObserver for Panicking {
        fn on_call(&self, record: &CallRecord<'_>) {
            panic!("{}", record.tool);
        }
    }

    #[tokio::test]
    async fn an_extension_observes_each_call_past_a_panicking_one() {
        let callers = Callers::default();
        let extensions = [
            plug(Watching(None)),
            plug(SignedIn),
            plug(Watching(Some(callers.clone()))),
        ];
        let router = router_with(
            http::Config::default_allowed_origins(),
            Some(TEST_TOKEN.into()),
            &extensions,
            Observers::new(Metrics::new([]), &extensions),
        )
        .await;
        let request = mcp_post("/mcp/")
            .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
            .body(Body::from(OBJECTS))
            .expect("build request");

        let (status, body) = send(router, request).await;

        assert_eq!(status, StatusCode::OK, "body={body}");
        assert!(!body.contains(r#""error""#), "the call keeps its result: {body}");
        assert_eq!(*callers.0.lock().expect("callers lock"), [Some(Identity("jane"))]);
    }

    #[tokio::test]
    async fn extensions_wrap_the_bearer_check_last_plugged_outermost() {
        let router = router_with_token(&[plug(Tag("first")), plug(Tag("second"))]).await;

        let request = mcp_post("/mcp/").body(Body::from(INITIALIZE)).expect("build request");
        let response = router.clone().oneshot(request).await.expect("oneshot");
        let order: Vec<_> = response.headers().get_all("x-order").iter().collect();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(order, ["first", "second"]);

        let preflight = router.oneshot(preflight("http://localhost")).await.expect("oneshot");

        assert!(preflight.status().is_success(), "status={}", preflight.status());
        assert!(
            preflight.headers().get("x-order").is_none(),
            "CORS answers preflights first"
        );
    }
}

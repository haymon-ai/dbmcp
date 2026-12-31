//! HTTP transport.
//!
//! Serves MCP over Streamable HTTP with CORS support and optional bearer-token
//! authentication, beside the unauthenticated [`probe`] routes.

use axum::extract::{Request, State};
use axum::http::uri::Authority;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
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
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tracing::{info, warn};

use crate::contributions::Contributions;
use crate::error::ErrorKind;
use crate::follower::Followed;
use crate::lifecycle::DRAIN_TIMEOUT;
use crate::phase::Status;
use crate::probe;

/// Serves MCP over Streamable HTTP on the configured host and port.
///
/// Requests share `server`'s connection pools; `/readyz` answers from `status`,
/// then from `catalog` if set, else from a ping.
/// `listening` runs once the port is bound. Once `signal` resolves it stops accepting, cancels running tool
/// calls, and returns once open connections close or [`DRAIN_TIMEOUT`] later;
/// connections still open then die with the runtime.
pub(crate) async fn serve(
    server: &Server,
    config: &http::Config,
    contributions: &Contributions,
    listening: impl FnOnce(),
    signal: impl Future<Output = ()> + Send + 'static,
    status: watch::Receiver<Status>,
    catalog: Option<watch::Receiver<Followed>>,
) -> Result<(), ErrorKind> {
    let cancel_token = CancellationToken::new();
    let router = build_http_router(config, server, contributions, &cancel_token, status, catalog);

    let bind_addr = format!("{}:{}", config.host, config.port);
    info!("Starting MCP server via HTTP transport on {bind_addr}...");

    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .map_err(ErrorKind::Bind)?;
    listening();
    info!("Listening on http://{bind_addr}/mcp");
    info!("Health probes on http://{bind_addr}/healthz and /readyz");
    let authenticators = contributions.authenticators();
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

/// Builds the axum router that serves MCP over Streamable HTTP.
///
/// Wires the configured allowed-origins list into BOTH the rmcp
/// server-side Origin validator and the tower-http CORS preflight layer,
/// which match entries with the same rules via [`dbmcp_types::http::AllowedOrigins`]. An
/// empty list disables rmcp's validator but grants no CORS access, so
/// browsers stay blocked. When an auth token is configured, every request
/// must pass [`require_bearer`] before it reaches the MCP service, unless an
/// extension authenticates requests in its place. [`require_allowed_host`]
/// gives the routes extensions add the Host/Origin check rmcp gives only
/// `/mcp`. The [`probe`] routes sit outside both checks. CORS stays outermost
/// so browser preflights, which never carry credentials, are answered without
/// authentication.
fn build_http_router(
    http_config: &http::Config,
    server: &Server,
    contributions: &Contributions,
    cancel_token: &CancellationToken,
    status: watch::Receiver<Status>,
    catalog: Option<watch::Receiver<Followed>>,
) -> axum::Router {
    let pinged = server.clone();
    let probes = probe::router(
        move || -> probe::PingFuture {
            if let Some(catalog) = &catalog {
                return Box::pin(std::future::ready(!catalog.borrow().unreadable));
            }
            let server = pinged.clone();
            Box::pin(async move { server.ping().await })
        },
        status,
    );
    let mcp_server = server.clone();
    let mut mcp = router(move || mcp_server.clone(), http_config, cancel_token);
    if let Some(token) = &http_config.auth_token
        && !contributions.authenticated()
    {
        mcp = mcp.layer(axum::middleware::from_fn_with_state(
            BearerAuth::new(token.expose_secret()),
            require_bearer,
        ));
    }
    let mut mcp = contributions.mount(mcp);
    if contributions.any() {
        mcp = mcp.layer(axum::middleware::from_fn_with_state(
            Arc::new(RebindingGuard::new(http_config)),
            require_allowed_host,
        ));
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

/// The configured `Host` and `Origin` allowlists, for routes rmcp does not serve.
struct RebindingGuard {
    hosts: http::AllowedHosts,
    /// `None` when `http.allowed_origins` is empty, which turns the check off.
    origins: Option<http::AllowedOrigins>,
}

impl RebindingGuard {
    fn new(http_config: &http::Config) -> Self {
        let origins = &http_config.allowed_origins;
        Self {
            hosts: http::AllowedHosts::new(&http_config.allowed_hosts),
            origins: (!origins.is_empty()).then(|| http::AllowedOrigins::new(origins)),
        }
    }

    /// Checks a request the way rmcp does, but also accepts the server's own origin.
    ///
    /// So a page an extension serves can post back without being listed.
    fn check(&self, uri: &Uri, headers: &HeaderMap) -> Result<(), (StatusCode, &'static str)> {
        let host = match headers.get(header::HOST) {
            Some(host) => Authority::try_from(host.as_bytes()).ok(),
            // HTTP/2 carries the host in `:authority`.
            None => uri.authority().cloned(),
        };
        let Some(host) = host else {
            return Err((StatusCode::BAD_REQUEST, "Bad Request: missing or invalid Host header"));
        };
        if !self.hosts.allows(&host) {
            return Err((StatusCode::FORBIDDEN, "Forbidden: Host header is not allowed"));
        }
        if let Some(origins) = &self.origins
            && let Some(origin) = headers.get(header::ORIGIN)
            && !origins.allows(origin)
            && !is_own_origin(origin, &host, headers)
        {
            return Err((StatusCode::FORBIDDEN, "Forbidden: Origin header is not allowed"));
        }
        Ok(())
    }
}

/// Whether `origin` names the request's own `host`; a missing port is the scheme's default.
///
/// Behind a TLS proxy the server cannot see its own scheme, so `Sec-Fetch-Site`
/// tells `http://` from `https://` pages; without it both pass.
fn is_own_origin(origin: &HeaderValue, host: &Authority, headers: &HeaderMap) -> bool {
    let Ok(origin) = Uri::try_from(origin.as_bytes()) else {
        return false;
    };
    let default_port = match origin.scheme_str() {
        Some("http") => 80,
        Some("https") => 443,
        _ => return false,
    };
    origin.authority().is_some_and(|own| {
        own.host().eq_ignore_ascii_case(host.host())
            && own.port_u16().unwrap_or(default_port) == host.port_u16().unwrap_or(default_port)
    }) && headers.get("sec-fetch-site").is_none_or(|site| site == "same-origin")
}

/// Rejects requests for a foreign `Host` or from a foreign `Origin` (DNS rebinding).
async fn require_allowed_host(State(guard): State<Arc<RebindingGuard>>, request: Request, next: Next) -> Response {
    match guard.check(request.uri(), request.headers()) {
        Ok(()) => next.run(request).await,
        Err((status, reason)) => {
            warn!(
                host = ?request.headers().get(header::HOST),
                origin = ?request.headers().get(header::ORIGIN),
                "rejected request: {reason}"
            );
            (status, reason).into_response()
        }
    }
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
    use axum::http::{HeaderName, Method, Request, request::Builder};
    use dbmcp_mcp::{CallObserver, CallRecord};
    use dbmcp_policy::Process;
    use dbmcp_types::Source;
    use rmcp::model::Implementation;
    use secrecy::SecretString;
    use tower::ServiceExt;

    use crate::Extension;
    use crate::contributions::{Contribution, Contributor, contribution};
    use crate::metrics::Metrics;
    use crate::phase::{self, Phase};
    use crate::sources::Sources;
    use crate::sources::tests::{http_config, sqlite};

    const TEST_TOKEN: &str = "test-token-123";

    async fn router_with_origins(origins: Vec<String>) -> axum::Router {
        let hosts = http::Config::default_allowed_hosts();
        router_with(hosts, origins, None, Vec::new(), Metrics::default()).await
    }

    async fn router_with_token(contributions: Vec<Contribution>) -> axum::Router {
        router_with(
            http::Config::default_allowed_hosts(),
            http::Config::default_allowed_origins(),
            Some(TEST_TOKEN.into()),
            contributions,
            Metrics::default(),
        )
        .await
    }

    async fn router_with(
        hosts: Vec<String>,
        origins: Vec<String>,
        auth_token: Option<String>,
        contributions: Vec<Contribution>,
        observer: impl CallObserver,
    ) -> axum::Router {
        let http_config = http::Config {
            allowed_origins: origins,
            allowed_hosts: hosts,
            auth_token: auth_token.map(SecretString::from),
            ..http_config(http::Config::DEFAULT_PORT)
        };
        let server = server(observer).await;
        let cancel = CancellationToken::new();
        let status = watch::Sender::new(Status::STARTING);
        phase::enter(&status, Phase::Serving);
        build_http_router(
            &http_config,
            &server,
            &contributions.into_iter().collect(),
            &cancel,
            status.subscribe(),
            None,
        )
    }

    async fn server(observer: impl CallObserver) -> Server {
        let source = sqlite(Source::DEFAULT_ID);
        let process = Arc::new(Process::new([]).expect("process builds"));
        let server = Server::new(Implementation::new("test", "0"), observer, Vec::new());
        Sources::configured(&[source], Vec::new(), process, server.clone(), Metrics::default())
            .await
            .expect("the source is set up");
        server
    }

    #[tokio::test]
    async fn a_failed_bind_never_reports_listening() {
        let taken = std::net::TcpListener::bind((http::Config::DEFAULT_HOST, 0)).expect("binds");
        let http_config = http::Config {
            allow_unauthenticated: true,
            ..http_config(taken.local_addr().expect("bound").port())
        };
        let server = server(Metrics::default()).await;
        let mut listening = false;

        let ended = serve(
            &server,
            &http_config,
            &Contributions::default(),
            || listening = true,
            std::future::pending(),
            watch::Sender::new(Status::STARTING).subscribe(),
            None,
        )
        .await;

        assert!(matches!(ended, Err(ErrorKind::Bind(_))), "{ended:?}");
        assert!(!listening);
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
        let response = router_with_token(Vec::new())
            .await
            .oneshot(request)
            .await
            .expect("oneshot");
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
            let (status, body) = send(router_with_token(Vec::new()).await, request).await;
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
        let (status, body) = send(router_with_token(Vec::new()).await, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "body={body}");
        assert_eq!(body, "Forbidden: Host header is not allowed");
    }

    #[tokio::test]
    async fn token_cors_preflight_skips_auth() {
        let response = router_with_token(Vec::new())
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
        let (status, body) = send(router_with_token(Vec::new()).await, probe("/healthz", "localhost")).await;
        assert_eq!(status, StatusCode::OK, "body={body}");
        assert_eq!(body, "ok");
    }

    #[tokio::test]
    async fn probes_skip_host_validation() {
        for uri in ["/healthz", "/readyz"] {
            let (status, body) = send(router_with_token(Vec::new()).await, probe(uri, "evil.example")).await;
            assert_eq!(status, StatusCode::OK, "uri={uri} body={body}");
        }
    }

    #[derive(Debug)]
    struct Metadata;

    impl Extension for Metadata {
        type Config = ();

        fn routes(&self) -> Option<axum::Router> {
            Some(axum::Router::new().route("/metadata", axum::routing::get(|| async { "metadata" })))
        }
    }

    #[tokio::test]
    async fn an_extension_route_skips_the_bearer_check() {
        let router = router_with_token(vec![contribution(Metadata)]).await;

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

    impl Doorman {
        fn contribution(self) -> Contribution {
            let on = self.on;
            Contributor::new(Arc::new(self), on).read()
        }
    }

    /// The status and body of an `initialize` presenting `token` to `doorman` beside [`TEST_TOKEN`].
    async fn knock(doorman: Doorman, token: &str) -> (StatusCode, String) {
        let request = mcp_post("/mcp/")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::from(INITIALIZE))
            .expect("build request");
        send(router_with_token(vec![doorman.contribution()]).await, request).await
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

    /// [`Metadata`] plugged in before and after a tagging layer and a bearer check.
    fn either_order() -> [Vec<Contribution>; 2] {
        let doorman = || Doorman { on: true }.contribution();
        [
            vec![contribution(Metadata), contribution(Tag("layer")), doorman()],
            vec![contribution(Tag("layer")), doorman(), contribution(Metadata)],
        ]
    }

    #[tokio::test]
    async fn an_extension_page_skips_every_mcp_layer_in_either_order() {
        for (order, contributions) in either_order().into_iter().enumerate() {
            let router = router_with_token(contributions).await;

            let response = router
                .clone()
                .oneshot(probe("/metadata", "localhost"))
                .await
                .expect("oneshot");

            assert_eq!(response.status(), StatusCode::OK, "order={order}");
            assert!(response.headers().get("x-order").is_none(), "order={order}");

            let request = mcp_post("/mcp/").body(Body::from(INITIALIZE)).expect("build request");
            let (status, body) = send(router, request).await;

            assert_eq!(status, StatusCode::UNAUTHORIZED, "order={order} body={body}");
        }
    }

    #[tokio::test]
    async fn an_unknown_path_stays_inside_every_mcp_layer_beside_a_page() {
        for (order, contributions) in either_order().into_iter().enumerate() {
            let router = router_with_token(contributions).await;

            let (status, body) = send(router, probe("/nowhere", "localhost")).await;

            assert_eq!(status, StatusCode::UNAUTHORIZED, "order={order} body={body}");
        }
    }

    #[tokio::test]
    async fn an_extension_page_keeps_the_host_and_origin_check_in_either_order() {
        for (order, contributions) in either_order().into_iter().enumerate() {
            let router = router_with_token(contributions).await;
            let mut foreign = probe("/metadata", "localhost");
            foreign
                .headers_mut()
                .insert(header::ORIGIN, HeaderValue::from_static("https://evil.example"));

            for request in [probe("/metadata", "evil.example"), foreign] {
                let (status, body) = send(router.clone(), request).await;

                assert_eq!(status, StatusCode::FORBIDDEN, "order={order} body={body}");
            }
        }
    }

    /// The status of `/mcp` as rmcp alone checks it, and of an extension's route.
    async fn both_checks(hosts: &[&str], origins: &[String], headers: &[(HeaderName, &[u8])]) -> [StatusCode; 2] {
        let hosts: Vec<String> = hosts.iter().map(ToString::to_string).collect();
        let plain = router_with(hosts.clone(), origins.to_vec(), None, Vec::new(), Metrics::default()).await;
        let extended = router_with(
            hosts,
            origins.to_vec(),
            None,
            vec![contribution(Metadata)],
            Metrics::default(),
        )
        .await;

        let mut mcp = mcp_post("/mcp/").body(Body::from(INITIALIZE)).expect("build request");
        let mut metadata = probe("/metadata", "localhost");
        for request in [&mut mcp, &mut metadata] {
            request.headers_mut().remove(header::HOST);
            for (name, value) in headers {
                let value = HeaderValue::from_bytes(value).expect("valid header value");
                request.headers_mut().insert(name, value);
            }
        }
        [send(plain, mcp).await.0, send(extended, metadata).await.0]
    }

    /// Pins the extension routes' `Host` check to rmcp's private one.
    #[tokio::test]
    async fn extension_routes_and_rmcp_agree_on_hosts() {
        let ok = StatusCode::OK;
        let forbidden = StatusCode::FORBIDDEN;
        let bad = StatusCode::BAD_REQUEST;
        let cases: &[(&str, Option<&[u8]>, StatusCode)] = &[
            ("localhost", Some(b"localhost"), ok),
            ("localhost", Some(b"LOCALHOST:9001"), ok),
            ("localhost", Some(b"evil.example"), forbidden),
            ("localhost", Some(b"localhost.evil.example"), forbidden),
            ("App.Example:8080", Some(b"app.example:8080"), ok),
            ("app.example:8080", Some(b"app.example:9090"), forbidden),
            ("app.example:8080", Some(b"app.example"), forbidden),
            ("::1", Some(b"[::1]:9001"), ok),
            ("[::1]", Some(b"[::1]"), ok),
            ("::1", Some(b"[::2]"), forbidden),
            ("localhost", Some(b"localhost[]"), forbidden),
            ("localhost", Some(b"localhost[]:9001"), forbidden),
            (" app.example ", Some(b"app.example"), ok),
            ("*.example", Some(b"app.example"), forbidden),
            ("localhost", Some(b"not a host"), bad),
            ("localhost", Some(b"\xFF\xFE"), bad),
            ("localhost", None, bad),
        ];
        for (allowed, host, expected) in cases {
            let headers: Vec<_> = host.iter().map(|host| (header::HOST, *host)).collect();
            let [mcp, extension] = both_checks(&[*allowed], &[], &headers).await;

            assert_eq!(extension, *expected, "allowed={allowed} host={host:?}");
            assert_eq!(mcp, *expected, "rmcp: allowed={allowed} host={host:?}");
        }
    }

    #[tokio::test]
    async fn extension_routes_and_rmcp_agree_on_foreign_origins() {
        let ok = StatusCode::OK;
        let forbidden = StatusCode::FORBIDDEN;
        let listed = http::Config::default_allowed_origins();
        let cases: &[(&[String], &[u8], StatusCode)] = &[
            (&listed, b"http://localhost:5173", ok),
            (&listed, b"https://evil.example", forbidden),
            (&listed, b"null", forbidden),
            (&listed, b"not a url", forbidden),
            (&listed, b"\xFF\xFE", forbidden),
            (&[], b"https://evil.example", ok),
        ];
        for (origins, origin, expected) in cases {
            let headers = [(header::HOST, b"localhost".as_slice()), (header::ORIGIN, origin)];
            let [mcp, extension] = both_checks(&["localhost"], origins, &headers).await;

            assert_eq!(extension, *expected, "origins={origins:?} origin={origin:?}");
            assert_eq!(mcp, *expected, "rmcp: origins={origins:?} origin={origin:?}");
        }
    }

    #[tokio::test]
    async fn an_extension_route_accepts_its_own_origin() {
        let ok = StatusCode::OK;
        let forbidden = StatusCode::FORBIDDEN;
        let origins = http::Config::default_allowed_origins();
        let router = router_with(
            vec!["app.example".into()],
            origins,
            None,
            vec![contribution(Metadata)],
            Metrics::default(),
        )
        .await;
        for (host, origin, site, expected) in [
            ("app.example", "https://app.example", None, ok),
            ("app.example", "https://app.example", Some("same-origin"), ok),
            ("app.example:443", "https://app.example", None, ok),
            ("app.example:8443", "https://App.Example:8443", None, ok),
            ("app.example:8443", "https://app.example:9443", None, forbidden),
            ("app.example:443", "http://app.example", None, forbidden),
            // Accepted gap: without `Sec-Fetch-Site` the scheme is unknown.
            ("app.example", "http://app.example", None, ok),
            ("app.example", "http://app.example", Some("cross-site"), forbidden),
            ("app.example", "app.example", None, forbidden),
            ("evil.example", "https://evil.example", None, forbidden),
        ] {
            let mut request = probe("/metadata", host);
            let headers = request.headers_mut();
            headers.insert(header::ORIGIN, HeaderValue::from_static(origin));
            if let Some(site) = site {
                headers.insert("sec-fetch-site", HeaderValue::from_static(site));
            }
            let (status, _) = send(router.clone(), request).await;

            assert_eq!(status, expected, "host={host} origin={origin} site={site:?}");
        }
    }

    #[tokio::test]
    async fn an_extension_route_reads_the_authority_without_a_host_header() {
        let router = router_with_token(vec![contribution(Metadata)]).await;
        for (uri, expected) in [
            ("http://localhost/metadata", StatusCode::OK),
            ("http://evil.example/metadata", StatusCode::FORBIDDEN),
        ] {
            let request = Request::builder().uri(uri).body(Body::empty()).expect("build request");

            let (status, body) = send(router.clone(), request).await;

            assert_eq!(status, expected, "uri={uri} body={body}");
        }
    }

    #[derive(Debug)]
    struct Fallback;

    impl Extension for Fallback {
        type Config = ();

        fn routes(&self) -> Option<axum::Router> {
            Some(axum::Router::new().fallback(|| async { "page" }))
        }
    }

    #[tokio::test]
    async fn the_host_check_covers_an_extension_fallback_but_no_probe() {
        let router = router_with_token(vec![contribution(Fallback)]).await;

        for (uri, host, expected) in [
            ("/any", "localhost", StatusCode::OK),
            ("/any", "evil.example", StatusCode::FORBIDDEN),
            ("/healthz", "evil.example", StatusCode::OK),
        ] {
            let (status, body) = send(router.clone(), probe(uri, host)).await;
            assert_eq!(status, expected, "uri={uri} host={host} body={body}");
        }
    }

    #[tokio::test]
    async fn the_host_check_runs_before_an_extension_layer() {
        let router = router_with_token(vec![contribution(Tag("first"))]).await;

        let response = router.oneshot(probe("/mcp/", "evil.example")).await.expect("oneshot");

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(response.headers().get("x-order").is_none());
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

    #[derive(Clone, Default)]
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
            http::Config::default_allowed_hosts(),
            http::Config::default_allowed_origins(),
            Some(TEST_TOKEN.into()),
            vec![contribution(SignedIn)],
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

    #[tokio::test]
    async fn extensions_wrap_the_bearer_check_last_plugged_outermost() {
        let router = router_with_token(vec![contribution(Tag("first")), contribution(Tag("second"))]).await;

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

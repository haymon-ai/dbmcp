//! `otlp` mode client: rebuilds each request from its body over ureq, since
//! the exporter merges `OTEL_EXPORTER_OTLP[_METRICS]_HEADERS` into it.
//!
//! The agent chains SOCKS, then CONNECT, then [`ureq_eyeballs::Eyeballs`]
//! as the TCP step, then rustls.

use std::io::Read as _;

use async_trait::async_trait;
use bytes::Bytes;
use dbmcp_types::telemetry::{CLIENT_HEADERS, Destination};
use http::header::{CONTENT_ENCODING, CONTENT_TYPE, RETRY_AFTER, USER_AGENT};
use http::{HeaderMap, HeaderName, HeaderValue, Request, Response, Uri};
use opentelemetry_http::{HttpClient, HttpError};
use secrecy::ExposeSecret as _;
use ureq::Proxy;
use ureq::tls::{Certificate, PemItem, RootCerts, TlsConfig};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{ConnectProxyConnector, Connector as _, RustlsConnector, SocksConnector};
use ureq_eyeballs::Eyeballs;

use crate::telemetry::{EXPORT_TIMEOUT, IDLE_AGE};

pub(crate) const MAX_RESPONSE: u64 = 16 * 1024;

/// Content type of every request (`Protocol::HttpBinary`).
const PROTOBUF: &str = "application/x-protobuf";

const AGENT: &str = concat!("dbmcp/", env!("CARGO_PKG_VERSION"));

/// Framing and hop-by-hop names the transport owns, beside [`CLIENT_HEADERS`].
///
/// The loader rejects [`CLIENT_HEADERS`]; these are dropped here so a
/// request is never malformed.
const TRANSPORT_HEADERS: [&str; 5] = ["transfer-encoding", "connection", "te", "expect", "upgrade"];

/// Why a client could not be built; never carries a setting's value.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ClientError {
    #[error("the telemetry endpoint is not a valid URI")]
    Uri,
    #[error("a telemetry.headers entry is not a valid HTTP header")]
    Header,
    #[error("telemetry.ssl_ca could not be read")]
    CaRead(#[source] std::io::Error),
    #[error("telemetry.ssl_ca holds no readable PEM certificate")]
    CaEmpty,
}

/// Sends each export to one pinned URI.
#[derive(Debug)]
pub(crate) struct Client {
    agent: ureq::Agent,
    uri: Uri,
    /// Applied last on every request; empty unless the user set `telemetry.headers`.
    headers: HeaderMap,
}

impl Client {
    /// An own collector's CA joins the `WebPKI` roots for `https` (ignored
    /// for `http`); its header values are marked sensitive. The default
    /// collector gets neither.
    pub(crate) fn new(destination: &Destination, proxy: Option<Proxy>) -> Result<Self, ClientError> {
        let uri: Uri = destination.endpoint().parse().map_err(|_| ClientError::Uri)?;
        let roots = match destination {
            Destination::Own { ssl_ca: Some(path), .. } if uri.scheme_str() == Some("https") => {
                roots_with(&std::fs::read(path).map_err(ClientError::CaRead)?)?
            }
            _ => RootCerts::WebPki,
        };
        let mut map = HeaderMap::new();
        if let Destination::Own { headers, .. } = destination {
            for (name, value) in headers {
                let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| ClientError::Header)?;
                if CLIENT_HEADERS.contains(&name.as_str()) || TRANSPORT_HEADERS.contains(&name.as_str()) {
                    continue;
                }
                let mut value = HeaderValue::from_str(value.expose_secret()).map_err(|_| ClientError::Header)?;
                value.set_sensitive(true);
                map.append(name, value);
            }
        }
        Ok(Self {
            agent: agent(roots, proxy, matches!(destination, Destination::Default)),
            uri,
            headers: map,
        })
    }
}

#[async_trait]
impl HttpClient for Client {
    async fn send_bytes(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
        // The exporter's compression, if a feature ever enables it, labels
        // the body; dropping the label would send it unreadable.
        let encoding = request.headers().get(CONTENT_ENCODING).cloned();
        let mut rebuilt = Request::post(self.uri.clone())
            .header(CONTENT_TYPE, PROTOBUF)
            .header(USER_AGENT, AGENT)
            .body(request.into_body().to_vec())?;
        if let Some(encoding) = encoding {
            rebuilt.headers_mut().insert(CONTENT_ENCODING, encoding);
        }
        for (name, value) in &self.headers {
            rebuilt.headers_mut().append(name.clone(), value.clone());
        }
        let mut response = self.agent.run(rebuilt).inspect_err(|error| {
            tracing::debug!(error = failure(error), "telemetry: export request failed");
        })?;
        let mut read = Vec::new();
        // The status decides the outcome: an error here would read as a
        // network failure, which the exporter retries even after a `2xx` or
        // a `400`. The exporter only logs the body.
        let _ = response
            .body_mut()
            .as_reader()
            .take(MAX_RESPONSE)
            .read_to_end(&mut read);
        let mut answer = Response::builder().status(response.status());
        if let Some(retry_after) = response.headers().get(RETRY_AFTER) {
            answer = answer.header(RETRY_AFTER, retry_after.clone());
        }
        Ok(answer.body(Bytes::from(read))?)
    }
}

/// Builds the agent; `default` keeps idle connections [`IDLE_AGE`], else ureq's default.
fn agent(roots: RootCerts, proxy: Option<Proxy>, default: bool) -> ureq::Agent {
    let mut config = ureq::Agent::config_builder();
    if default {
        config = config.max_idle_age(IDLE_AGE);
    }
    let config = config
        .timeout_global(Some(EXPORT_TIMEOUT))
        .max_redirects(0)
        .http_status_as_error(false)
        .proxy(proxy)
        .tls_config(TlsConfig::builder().root_certs(roots).build())
        .build();
    // ureq's default chain for our features, with Happy Eyeballs as its TCP
    // step; `WarnOnMissingTlsProvider` is left out, rustls is always built in.
    let connector =
        ().chain(SocksConnector::default())
            .chain(ConnectProxyConnector::default())
            .chain(Eyeballs)
            .chain(RustlsConnector::default());
    ureq::Agent::with_parts(config, connector, DefaultResolver::default())
}

/// A value-free label for a failed request: never the error's own text,
/// which may carry the URI (`BadUri`) or a certificate name (`Rustls`).
fn failure(error: &ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(timeout) => format!("timeout ({timeout})"),
        ureq::Error::Io(io) => format!("io ({})", io.kind()),
        ureq::Error::HostNotFound => "host not found".to_owned(),
        ureq::Error::ConnectionFailed => "connection failed".to_owned(),
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) | ureq::Error::TlsRequired => "tls".to_owned(),
        ureq::Error::Protocol(_) => "protocol".to_owned(),
        _ => "other".to_owned(),
    }
}

/// The `WebPKI` roots plus every certificate in the PEM text `pem`.
fn roots_with(pem: &[u8]) -> Result<RootCerts, ClientError> {
    let extra: Vec<Certificate<'static>> = ureq::tls::parse_pem(pem)
        .filter_map(|item| match item {
            Ok(PemItem::Certificate(cert)) => Some(cert),
            _ => None,
        })
        .collect();
    if extra.is_empty() {
        return Err(ClientError::CaEmpty);
    }
    Ok(webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .map(|cert| Certificate::from_der(cert.as_ref()))
        .chain(extra)
        .into())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::collector::{Answer, Collector, own_with};

    fn request(body: Vec<u8>) -> Request<Bytes> {
        Request::post("http://exporter.invalid/v1/metrics")
            .header("authorization", "Bearer from-otel-env")
            .body(Bytes::from(body))
            .expect("request builds")
    }

    fn own(collector: &Collector, headers: &[(&str, &str)]) -> Client {
        Client::new(&own_with(&collector.url(), headers, None), None).expect("client builds")
    }

    #[tokio::test]
    async fn content_encoding_is_kept_with_the_body() {
        let collector = Collector::start(Answer::status(200));
        let client = own(&collector, &[]);
        let mut gzipped = request(vec![1]);
        gzipped
            .headers_mut()
            .insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));

        client.send_bytes(gzipped).await.expect("sent");

        assert_eq!(collector.seen()[0].header("content-encoding"), Some("gzip"));
    }

    #[tokio::test]
    async fn broken_error_body_still_returns_the_status() {
        let collector = Collector::start(Answer::Truncated { status: 400 });
        let client = own(&collector, &[]);

        let response = client.send_bytes(request(vec![1])).await.expect("answered");

        assert_eq!(response.status(), 400);
    }

    #[tokio::test]
    async fn large_response_is_read_at_most_to_the_cap() {
        let collector = Collector::start(Answer::Status {
            status: 200,
            body: 1024 * 1024,
            headers: Vec::new(),
        });
        let client = own(&collector, &[]);

        let response = client.send_bytes(request(vec![1])).await.expect("sent");

        assert_eq!(response.status(), 200);
        assert_eq!(response.body().len() as u64, MAX_RESPONSE);
    }

    #[tokio::test]
    async fn request_keeps_only_the_body_and_pins_the_uri() {
        let collector = Collector::start(Answer::status(200));
        let client = own(&collector, &[]);

        client.send_bytes(request(vec![7, 7])).await.expect("sent");

        let seen = &collector.seen()[0];
        assert_eq!(seen.line, "POST /v1/metrics HTTP/1.1");
        assert_eq!(seen.body, [7, 7]);
        assert_eq!(seen.header("authorization"), None);
        assert_eq!(seen.header("content-type"), Some("application/x-protobuf"));
        assert_eq!(seen.header("user-agent"), Some(AGENT));
    }

    #[tokio::test]
    async fn own_headers_reach_the_wire() {
        let collector = Collector::start(Answer::status(200));
        let client = own(&collector, &[("authorization", "Bearer mine"), ("x-tenant", "acme")]);

        client.send_bytes(request(vec![1])).await.expect("sent");

        let seen = &collector.seen()[0];
        assert_eq!(seen.header("authorization"), Some("Bearer mine"));
        assert_eq!(seen.header("x-tenant"), Some("acme"));
    }

    #[tokio::test]
    async fn client_owned_headers_stay_the_clients() {
        let collector = Collector::start(Answer::status(200));
        let client = own(
            &collector,
            &[
                ("Content-Type", "text/plain"),
                ("user-agent", "spoof"),
                ("host", "elsewhere"),
                ("transfer-encoding", "chunked"),
            ],
        );

        client.send_bytes(request(vec![1])).await.expect("sent");

        let seen = &collector.seen()[0];
        assert_eq!(seen.header("content-type"), Some("application/x-protobuf"));
        assert_eq!(seen.header("user-agent"), Some(AGENT));
        assert_eq!(
            seen.header("host"),
            Some(format!("127.0.0.1:{}", collector.port()).as_str())
        );
        assert_eq!(seen.header("transfer-encoding"), None);
    }

    #[tokio::test]
    async fn back_to_back_exports_share_one_connection() {
        let collector = Collector::start(Answer::KeepAlive);
        let client = own(&collector, &[]);

        client.send_bytes(request(vec![1])).await.expect("first sent");
        client.send_bytes(request(vec![2])).await.expect("second sent");

        assert_eq!(collector.seen().len(), 2);
        assert_eq!(collector.accepted(), 1);
    }

    #[tokio::test]
    async fn redirect_is_returned_not_followed() {
        let target = Collector::start(Answer::status(200));
        let collector = Collector::start(Answer::Status {
            status: 307,
            body: 0,
            headers: vec![("location", target.url())],
        });
        let client = own(&collector, &[]);

        let response = client.send_bytes(request(vec![1])).await.expect("answered");

        assert_eq!(response.status(), 307);
        assert_eq!(collector.seen().len(), 1);
        assert!(target.seen().is_empty());
    }

    #[test]
    fn ssl_ca_without_a_certificate_is_an_error() {
        let file = tempfile::NamedTempFile::new().expect("temp file");
        std::fs::write(file.path(), "not a certificate").expect("write");

        let result = Client::new(
            &own_with("https://127.0.0.1:1/v1/metrics", &[], Some(file.path().to_owned())),
            None,
        );

        assert!(matches!(result, Err(ClientError::CaEmpty)));
    }

    #[test]
    fn ssl_ca_is_ignored_for_an_http_endpoint() {
        let missing = PathBuf::from("/nonexistent/ca.pem");

        let result = Client::new(&own_with("http://127.0.0.1:1/v1/metrics", &[], Some(missing)), None);

        assert!(result.is_ok());
    }
}

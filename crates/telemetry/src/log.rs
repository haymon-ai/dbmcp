//! `log` mode client: prints each request to stderr instead of sending it.

use std::fmt::Write as _;
use std::io::Write as _;

use async_trait::async_trait;
use bytes::Bytes;
use http::{Request, Response};
use opentelemetry_http::{HttpClient, HttpError};
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use prost::Message as _;
use sha2::{Digest as _, Sha256};

#[derive(Debug)]
pub(crate) struct Log {
    /// The previewed endpoint's origin.
    url: String,
    hex: bool,
}

impl Log {
    pub(crate) const fn new(url: String, hex: bool) -> Self {
        Self { url, hex }
    }
}

#[async_trait]
impl HttpClient for Log {
    async fn send_bytes(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
        let text = render(&self.url, request.body(), self.hex)?;
        std::io::stderr().lock().write_all(text.as_bytes())?;
        Ok(Response::builder().status(200).body(Bytes::new())?)
    }
}

/// Renders `POST <url> (<n> bytes, sha256 <hex>)`, an optional hex dump, then
/// a JSON view decoded from those exact bytes (not canonical OTLP/JSON).
pub(crate) fn render(url: &str, body: &[u8], hex: bool) -> Result<String, HttpError> {
    let view = serde_json::to_string_pretty(&ExportMetricsServiceRequest::decode(body)?)?;
    let mut text = format!(
        "telemetry: POST {url} ({} bytes, sha256 {})\n",
        body.len(),
        to_hex(&Sha256::digest(body))
    );
    if hex {
        for chunk in body.chunks(HEX_LINE_BYTES) {
            text.push_str(&to_hex(chunk));
            text.push('\n');
        }
    }
    text.push_str(&view);
    text.push('\n');
    Ok(text)
}

const HEX_LINE_BYTES: usize = 32;

fn to_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use opentelemetry::metrics::MeterProvider as _;
    use opentelemetry_sdk::Resource;

    use super::*;
    use crate::collector::Capture;
    use crate::telemetry::meter_provider;

    fn exported_body() -> Vec<u8> {
        let capture = Capture::default();
        let resource = Resource::builder_empty().with_service_name("dbmcp").build();
        let provider = meter_provider(
            capture.clone(),
            "http://127.0.0.1:9/v1/metrics",
            resource,
            Duration::from_hours(1),
            opentelemetry_otlp::RetryPolicy::disabled(),
        )
        .expect("provider builds");
        provider
            .meter("dbmcp")
            .u64_counter("dbmcp.process.starts")
            .build()
            .add(1, &[]);
        provider.force_flush().expect("flush succeeds");
        let bodies = capture.0.lock().expect("capture lock").clone();
        bodies.into_iter().next().expect("one export")
    }

    fn header(text: &str) -> &str {
        text.lines().next().expect("header line")
    }

    #[test]
    fn body_decodes_and_reencodes_to_identical_bytes() {
        let body = exported_body();
        let request = ExportMetricsServiceRequest::decode(body.as_slice()).expect("body decodes");

        assert_eq!(request.encode_to_vec(), body);
    }

    #[test]
    fn header_states_the_url_and_the_body_length_and_digest() {
        let body = exported_body();
        let text = render("https://collector.example/v1/metrics", &body, false).expect("renders");

        let digest = to_hex(&Sha256::digest(&body));
        assert_eq!(
            header(&text),
            format!(
                "telemetry: POST https://collector.example/v1/metrics ({} bytes, sha256 {digest})",
                body.len()
            )
        );
    }

    #[test]
    fn json_view_is_decoded_from_the_body() {
        let body = exported_body();
        let text = render("https://collector.example/v1/metrics", &body, false).expect("renders");

        let json: serde_json::Value =
            serde_json::from_str(text.split_once('\n').expect("json follows").1).expect("rest is one JSON document");
        let metric = &json["resourceMetrics"][0]["scopeMetrics"][0]["metrics"][0];
        assert_eq!(metric["name"], "dbmcp.process.starts");
        assert_eq!(metric["sum"]["dataPoints"][0]["asInt"], "1");
    }

    #[test]
    fn hex_dump_appears_only_when_asked() {
        let body = [0x0a, 0x00];
        let plain = render("http://x/v1/metrics", &body, false).expect("renders");
        let dumped = render("http://x/v1/metrics", &body, true).expect("renders");

        assert!(!plain.contains("0a00"));
        assert!(dumped.lines().any(|line| line == "0a00"));
    }

    #[test]
    fn a_body_that_is_not_a_metrics_request_is_an_error() {
        assert!(render("http://x/v1/metrics", &[0xff, 0xff, 0xff], false).is_err());
    }
}

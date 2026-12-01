//! Starting and stopping the telemetry pipeline.

use std::sync::Arc;
use std::time::Duration;

use dbmcp_types::database::Backend;
use dbmcp_types::telemetry::{self, Sink};
use dbmcp_types::{Config, Transport};
use http::Uri;
use opentelemetry::metrics::MeterProvider as _;
use opentelemetry_http::HttpClient;
use opentelemetry_otlp::{ExporterBuildError, MetricExporter, Protocol, RetryPolicy, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider, Temporality};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::level_filters::LevelFilter;
use ureq::Proxy;

use crate::client::Client;
use crate::instruments::{Instruments, SCOPE, Server};
use crate::log::Log;
use crate::resource;
use crate::sample;
use crate::throttle::{self, Wake};

/// Exporter timeout; a hung export blocks every later one on the reader thread.
///
/// Both ureq's per-request limit and the exporter's retry deadline, so the
/// one retry starts only inside it.
pub(crate) const EXPORT_TIMEOUT: Duration = Duration::from_millis(2500);

/// How long an idle connection to the default collector stays open for reuse.
///
/// Above [`FLUSH_WINDOW`], so the first trailing flush finds the leading
/// one's connection warm; below 60 s, the idle timeout of common load
/// balancers such as AWS ALB, so the client closes first. Many servers close
/// idle connections far sooner (Node.js and Apache after 5 s), so
/// connections to an own collector keep ureq's default.
pub(crate) const IDLE_AGE: Duration = Duration::from_secs(45);

/// Largest request body; the exporter drops a larger one unsent and unretried.
pub(crate) const MAX_REQUEST: usize = 512 * 1024;

/// Shortest gap between the starts of two early flushes; later gaps grow.
pub(crate) const FLUSH_WINDOW: Duration = Duration::from_secs(30);

const _: () = assert!(FLUSH_WINDOW.as_secs() < IDLE_AGE.as_secs() && IDLE_AGE.as_secs() < 60);

/// Upper bound on the exit export; the SDK's own wait ignores timeouts.
///
/// Counted once an early export already running ends, or [`EXPORT_TIMEOUT`]
/// after shutdown starts, whichever is first: the exit export queues behind
/// it. Above [`EXPORT_TIMEOUT`], so a failed exit export usually returns its
/// error, and logs it, inside the bound. A retry started late gets a fresh
/// export timeout and can run past it, logged as abandoned.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

const _: () = assert!(EXPORT_TIMEOUT.as_millis() + 500 <= SHUTDOWN_TIMEOUT.as_millis());

const WHAT: &str = "usage metrics (dbmcp version, OS and architecture, install channel, database type, version \
                    line, and support tier, MCP client name and protocol version, transport, the state of one \
                    randomly picked feature setting, tool-call counts and durations; no SQL, no data, no \
                    identifiers)";

const DETAILS: &str = "https://dbmcp.haymon.ai/configuration/telemetry";

/// Telemetry for this process: a running pipeline, or off with the reason.
///
/// [`start`] always returns one. Off holds no pipeline, so dropping it sends
/// nothing; a running one exports when dropped without [`Self::shutdown`],
/// unbounded, so call [`Self::shutdown`] on every exit path.
#[derive(Debug)]
#[must_use = "call `shutdown` on every exit path: a dropped running pipeline exports without the shutdown bound"]
pub struct Telemetry {
    provider: Option<SdkMeterProvider>,
    /// The early-export driver; set only with `provider`, inside a Tokio runtime.
    driver: Option<Driver>,
    notice: String,
}

/// The early-export task and whether one of its flushes is running.
#[derive(Debug)]
struct Driver {
    task: JoinHandle<()>,
    busy: watch::Receiver<bool>,
}

impl Telemetry {
    /// Returns the startup line every start prints, whatever the state.
    ///
    /// It names what is sent and the endpoint's host alone, or says that
    /// nothing is sent and why; no other configured value appears in it.
    #[must_use]
    pub fn notice(&self) -> &str {
        &self.notice
    }

    /// Exports the last delta and stops the reader, within 5.5 seconds.
    ///
    /// Early exports stop first; the exit export queues behind one already
    /// running, waited for up to 2.5 seconds before the exit export's own
    /// 3 seconds start. Returns at once when off.
    pub async fn shutdown(self) {
        if let Some(Driver { task, mut busy }) = self.driver {
            task.abort();
            // An error means the flush thread is gone, so nothing runs.
            let _ = tokio::time::timeout(EXPORT_TIMEOUT, busy.wait_for(|busy| !*busy)).await;
        }
        let Some(provider) = self.provider else {
            return;
        };
        let (done, finished) = tokio::sync::oneshot::channel();
        // A clone outlives the closure: when the spawn fails, the closure's
        // drop must not be the last one, which would export on this thread
        // without the bound.
        let kept = provider.clone();
        // A detached thread, not tokio's blocking pool: a runtime drop waits
        // for blocking-pool tasks without limit. Process exit ends it.
        let spawned = std::thread::Builder::new()
            .name("dbmcp-telemetry-shutdown".to_owned())
            .spawn(move || {
                let _ = done.send(provider.shutdown().is_ok());
            });
        if spawned.is_ok() {
            drop(kept);
            // Value-free: the SDK's error text is not logged.
            match tokio::time::timeout(SHUTDOWN_TIMEOUT, finished).await {
                Ok(Ok(true)) => tracing::debug!("telemetry: exit export sent"),
                Ok(_) => tracing::debug!("telemetry: exit export failed"),
                Err(_) => tracing::debug!(
                    "telemetry: exit export abandoned after {} s",
                    SHUTDOWN_TIMEOUT.as_secs()
                ),
            }
        } else {
            tracing::debug!("telemetry: exit export skipped, no thread for it");
            std::mem::forget(kept);
        }
    }
}

/// Starts telemetry for `config`'s server and counts `dbmcp.process.starts`.
///
/// Every point carries the transport as `network.transport`; the start also
/// carries one randomly picked feature setting's state. `server` reports
/// the connected server's line and tier, read on the first `Ok` tool call.
/// Telemetry is off when `config.telemetry` is `Err` or the client or
/// exporter fails to build; [`Telemetry::notice`] then names the reason.
/// Never installs a global meter provider; only the first started pipeline
/// records. Early exports need a Tokio runtime; outside one, only the
/// interval and exit exports run.
pub fn start(config: &Config, server: fn() -> Option<Server<'static>>) -> Telemetry {
    let telemetry = match &config.telemetry {
        Ok(telemetry) => telemetry,
        Err(reason) => {
            return Telemetry {
                provider: None,
                driver: None,
                notice: off(reason.as_str()),
            };
        }
    };
    match provider(config.database.backend, telemetry, Proxy::try_from_env()) {
        Ok((provider, notice, interval)) => {
            // No random number: the start goes without a sample rather than a biased one.
            let sample = getrandom::u64().ok().map(|draw| sample::pick(config, draw));
            let (telemetry, instruments) = running(provider, notice, interval, config.transport, server);
            instruments.install(sample);
            telemetry
        }
        Err(reason) => Telemetry {
            provider: None,
            driver: None,
            notice: off(&reason),
        },
    }
}

/// Builds `provider`'s instruments and spawns its early-export driver, if in a runtime.
///
/// Early-export windows grow up to `interval`. The instruments are not yet
/// installed process-wide.
fn running(
    provider: SdkMeterProvider,
    notice: String,
    interval: Duration,
    transport: Transport,
    server: fn() -> Option<Server<'static>>,
) -> (Telemetry, Instruments) {
    let wake = Arc::new(Wake::default());
    let instruments = Instruments::new(&provider.meter(SCOPE), transport, server, Arc::clone(&wake));
    let driver = tokio::runtime::Handle::try_current().ok().map(|runtime| {
        let (busy, watched) = watch::channel(false);
        let flusher = provider.clone();
        let flush = move || {
            // A failed flush is lost: its delta is already reset.
            let _ = flusher.force_flush();
        };
        Driver {
            task: runtime.spawn(throttle::drive(wake, flush, interval, Arc::new(busy))),
            busy: watched,
        }
    });
    let telemetry = Telemetry {
        provider: Some(provider),
        driver,
        notice,
    };
    (telemetry, instruments)
}

fn off(reason: &str) -> String {
    format!("telemetry: off ({reason})")
}

/// The export period for `interval` and one random `draw`: 75% to 125% of it.
///
/// `interval` is loader-validated to at least 60 s, so `ms / 2` is never zero.
fn jittered(interval: Duration, draw: u64) -> Duration {
    let ms = u64::try_from(interval.as_millis()).expect("validated interval fits u64 ms");
    Duration::from_millis(ms * 3 / 4 + draw % (ms / 2))
}

/// Builds `telemetry`'s pipeline, the notice line naming it, and its export period.
///
/// `proxy` routes `otlp` requests. The error is a value-free reason for the
/// notice line.
fn provider(
    backend: Backend,
    telemetry: &telemetry::Config,
    proxy: Option<Proxy>,
) -> Result<(SdkMeterProvider, String, Duration), String> {
    let resource = resource::build(backend, telemetry);
    let endpoint = telemetry.destination.endpoint();
    let retry = RetryPolicy::recommended().with_max_retries(1);
    let interval = getrandom::u64().map_or(telemetry.interval, |draw| jittered(telemetry.interval, draw));
    let (built, notice) = match telemetry.sink {
        Sink::Log => (
            meter_provider(Log::new(origin(endpoint), debug()), endpoint, resource, interval, retry),
            log_notice(),
        ),
        Sink::Otlp => {
            let client = Client::new(&telemetry.destination, proxy).map_err(|error| error.to_string())?;
            (
                meter_provider(client, endpoint, resource, interval, retry),
                otlp_notice(endpoint),
            )
        }
    };
    let provider = built.map_err(|_| "the metrics exporter failed to build".to_owned())?;
    tracing::debug!(
        "telemetry: export interval {}s (configured {}s)",
        interval.as_secs(),
        telemetry.interval.as_secs()
    );
    Ok((provider, notice, interval))
}

fn otlp_notice(endpoint: &str) -> String {
    format!(
        "telemetry: sending {WHAT} to {}; turn off with DBMCP_TELEMETRY_MODE=off; details: {DETAILS}",
        host(endpoint)
    )
}

fn log_notice() -> String {
    format!("telemetry: log mode, printing {WHAT} to stderr instead of sending; nothing leaves this machine")
}

/// Builds a meter provider exporting through `client` every `interval`.
///
/// Sets endpoint, protocol (protobuf), timeout, and delta temporality in
/// code, not from `OTEL_*`; one periodic reader. The exporter still merges
/// `OTEL_*` headers into each request, so `client` must not forward request
/// headers.
pub(crate) fn meter_provider<C: HttpClient + 'static>(
    client: C,
    endpoint: &str,
    resource: Resource,
    interval: Duration,
    retry: RetryPolicy,
) -> Result<SdkMeterProvider, ExporterBuildError> {
    let exporter = MetricExporter::builder()
        .with_http()
        .with_http_client(client)
        .with_endpoint(endpoint)
        .with_protocol(Protocol::HttpBinary)
        .with_timeout(EXPORT_TIMEOUT)
        .with_retry_policy(retry)
        .with_max_request_body_size(MAX_REQUEST)
        .with_temporality(Temporality::Delta)
        .build()?;
    let reader = PeriodicReader::builder(exporter).with_interval(interval).build();
    Ok(SdkMeterProvider::builder()
        .with_resource(resource)
        .with_reader(reader)
        .build())
}

/// Whether `debug` logging is on, which adds the `log` hex dump.
fn debug() -> bool {
    LevelFilter::current() >= LevelFilter::DEBUG
}

fn uri(url: &str) -> Option<Uri> {
    url.parse().ok()
}

/// The scheme and authority of `url`: its path and query may carry secrets.
///
/// Config validation rejects user info, so the authority is host and port.
fn origin(url: &str) -> String {
    uri(url)
        .and_then(|uri| Some(format!("{}://{}", uri.scheme_str()?, uri.authority()?)))
        .unwrap_or_default()
}

fn host(url: &str) -> String {
    uri(url)
        .and_then(|uri| uri.host().map(ToOwned::to_owned))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::process::Command;
    use std::time::Instant;

    use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    use prost::Message as _;

    use std::sync::Mutex;
    use std::sync::mpsc::Receiver;

    use dbmcp_types::database;

    use super::*;
    use crate::collector::{self, Answer, Collector, Gate, Seen};

    /// Set in a child process to the collector URL it exports to.
    const CHILD_URL: &str = "DBMCP_TELEMETRY_TEST_URL";
    /// Proxy variables ureq reads; cleared in every child.
    const PROXY_VARS: [&str; 8] = [
        "ALL_PROXY",
        "all_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "NO_PROXY",
        "no_proxy",
    ];

    fn otlp(url: &str, headers: &[(&str, &str)]) -> telemetry::Config {
        telemetry::Config {
            destination: collector::own_with(url, headers, None),
            ..collector::config(url)
        }
    }

    fn built(telemetry: &telemetry::Config, proxy: Option<Proxy>) -> SdkMeterProvider {
        provider(Backend::Sqlite, telemetry, proxy).expect("provider builds").0
    }

    /// Counts one `dbmcp.process.starts` on `provider`.
    fn count(provider: SdkMeterProvider) -> SdkMeterProvider {
        provider
            .meter(SCOPE)
            .u64_counter("dbmcp.process.starts")
            .build()
            .add(1, &[]);
        provider
    }

    fn export(telemetry: &telemetry::Config, proxy: Option<Proxy>) -> SdkMeterProvider {
        let provider = count(built(telemetry, proxy));
        let _ = provider.force_flush();
        provider
    }

    /// Exports once from a child process, as set by [`run_child`].
    #[test]
    #[ignore = "run in a child process by the env tests"]
    fn child_exports_once() {
        let Ok(url) = std::env::var(CHILD_URL) else {
            return;
        };
        export(&otlp(&url, &[]), Proxy::try_from_env());
    }

    /// Runs [`child_exports_once`] in a child with `env` and no other proxy variable.
    fn run_child(url: &str, env: &[(&str, &str)]) {
        let mut command = Command::new(std::env::current_exe().expect("test binary path"));
        command.args([
            "--exact",
            "telemetry::tests::child_exports_once",
            "--ignored",
            "--nocapture",
        ]);
        for name in PROXY_VARS {
            command.env_remove(name);
        }
        command.env(CHILD_URL, url).envs(env.iter().copied());
        let output = command.output().expect("child runs");
        assert!(
            output.status.success(),
            "child failed: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    fn resource_keys(seen: &Seen) -> BTreeMap<String, String> {
        let request = ExportMetricsServiceRequest::decode(seen.body.as_slice()).expect("body decodes");
        let resource = request.resource_metrics[0].resource.clone().expect("resource set");
        resource
            .attributes
            .into_iter()
            .map(|attribute| {
                let value = match attribute.value.and_then(|value| value.value) {
                    Some(Value::StringValue(text)) => text,
                    other => format!("{other:?}"),
                };
                (attribute.key, value)
            })
            .collect()
    }

    #[test]
    fn otel_env_reaches_nothing() {
        let decoy = Collector::start(Answer::status(200));
        let collector = Collector::start(Answer::status(200));
        run_child(
            &collector.url(),
            &[
                ("OTEL_EXPORTER_OTLP_HEADERS", "authorization=Bearer%20planted-token"),
                ("OTEL_EXPORTER_OTLP_METRICS_HEADERS", "x-planted=planted-metrics"),
                ("OTEL_RESOURCE_ATTRIBUTES", "k8s.pod.name=planted-pod"),
                ("OTEL_SERVICE_NAME", "planted-service"),
                ("OTEL_EXPORTER_OTLP_ENDPOINT", &decoy.url()),
            ],
        );

        let seen = collector.seen();
        assert_eq!(seen.len(), 1, "one request");
        for (name, value) in &seen[0].headers {
            assert!(!value.contains("planted"), "header {name} leaked");
            assert_ne!(name, "x-planted", "planted header sent");
        }
        let keys = resource_keys(&seen[0]);
        assert_eq!(keys.get("service.name").map(String::as_str), Some("dbmcp"));
        assert!(!keys.contains_key("k8s.pod.name"), "resource leaked");
        assert!(!keys.values().any(|value| value.contains("planted")));
        assert!(decoy.seen().is_empty(), "OTEL_EXPORTER_OTLP_ENDPOINT was used");
    }

    #[test]
    fn proxy_env_routes_to_the_proxy_unless_no_proxy_matches() {
        let collector = Collector::start(Answer::status(200));
        let proxy = Collector::start(Answer::status(200));
        let proxy_url = format!("http://127.0.0.1:{}", proxy.port());

        // ureq tunnels through the proxy with `CONNECT`, which this stand-in
        // cannot carry on: the client tries once and retries once.
        run_child(&collector.url(), &[("HTTP_PROXY", &proxy_url)]);
        assert!(collector.seen().is_empty(), "bypassed the proxy");
        let proxied = proxy.seen();
        assert_eq!(proxied.len(), 2);
        for seen in &proxied {
            assert_eq!(seen.line, format!("CONNECT 127.0.0.1:{} HTTP/1.1", collector.port()));
        }

        run_child(
            &collector.url(),
            &[("HTTP_PROXY", &proxy_url), ("NO_PROXY", "127.0.0.1")],
        );
        assert_eq!(collector.seen().len(), 1, "NO_PROXY not honoured");
        assert_eq!(proxy.seen().len(), 2);
    }

    #[test]
    fn unavailable_collector_gets_two_requests() {
        let collector = Collector::start(Answer::status(503));

        export(&otlp(&collector.url(), &[]), None);

        assert_eq!(collector.seen().len(), 2);
    }

    #[test]
    fn accepted_export_with_a_broken_answer_body_is_not_sent_again() {
        let collector = Collector::start(Answer::Truncated { status: 200 });

        export(&otlp(&collector.url(), &[]), None);

        assert_eq!(collector.seen().len(), 1);
    }

    #[test]
    fn bad_request_with_a_broken_answer_body_is_not_sent_again() {
        let collector = Collector::start(Answer::Truncated { status: 400 });

        export(&otlp(&collector.url(), &[]), None);

        assert_eq!(collector.seen().len(), 1);
    }

    #[test]
    fn body_over_the_cap_is_neither_sent_nor_retried() {
        let collector = Collector::start(Answer::status(200));
        let provider = built(&otlp(&collector.url(), &[]), None);
        let counter = provider.meter(SCOPE).u64_counter("dbmcp.tool.calls").build();
        // 2,000 values of a thousandth of the cap each: about twice the cap.
        let width = MAX_REQUEST / 1_000;
        for n in 0..2_000 {
            counter.add(
                1,
                &[opentelemetry::KeyValue::new(
                    "dbmcp.mcp.client.name",
                    format!("{n:0>width$}"),
                )],
            );
        }

        let _ = provider.force_flush();

        assert!(collector.seen().is_empty());
    }

    #[test]
    fn headers_reach_the_wire_through_the_exporter() {
        let collector = Collector::start(Answer::status(200));

        export(&otlp(&collector.url(), &[("authorization", "Bearer mine")]), None);

        let seen = &collector.seen()[0];
        assert_eq!(seen.header("authorization"), Some("Bearer mine"));
        assert_eq!(seen.header("content-type"), Some("application/x-protobuf"));
    }

    /// Runs [`Telemetry::shutdown`] on `provider` the way `main` does and
    /// returns how long it took.
    fn shut(provider: SdkMeterProvider) -> Duration {
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");
        let started = Instant::now();
        runtime.block_on(
            Telemetry {
                provider: Some(provider),
                driver: None,
                notice: String::new(),
            }
            .shutdown(),
        );
        // A plain drop, as at the end of `#[tokio::main]`: nothing may be left
        // for it to wait on.
        drop(runtime);
        started.elapsed()
    }

    /// Captures every thread's `dbmcp_telemetry` events.
    ///
    /// Installs the global subscriber, so it needs nextest's one process per
    /// test; the reader and shutdown threads log outside a scoped default.
    fn capture() -> Arc<Mutex<Vec<u8>>> {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer = Arc::clone(&buffer);
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .without_time()
            .with_writer(move || Buffer(Arc::clone(&writer)))
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("one subscriber per test process");
        buffer
    }

    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("buffer").extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The `dbmcp_telemetry` lines logged so far.
    fn ours(buffer: &Mutex<Vec<u8>>) -> Vec<String> {
        String::from_utf8_lossy(&buffer.lock().expect("buffer"))
            .lines()
            .filter(|line| line.contains("dbmcp_telemetry"))
            .map(ToOwned::to_owned)
            .collect()
    }

    fn counted(telemetry: &telemetry::Config) -> SdkMeterProvider {
        count(built(telemetry, None))
    }

    #[test]
    fn shutdown_returns_within_the_bound_when_the_collector_hangs() {
        let logs = capture();
        let collector = Collector::start(Answer::Hang);

        let elapsed = shut(counted(&otlp(&collector.url(), &[])));

        assert!(
            elapsed >= EXPORT_TIMEOUT,
            "returned before the export could finish: {elapsed:?}"
        );
        assert!(
            elapsed < SHUTDOWN_TIMEOUT,
            "hit the bound instead of failing: {elapsed:?}"
        );
        assert_eq!(collector.seen().len(), 1, "the export reached the collector");
        let lines = ours(&logs);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("export request failed") && l.contains("timeout (global)")),
            "{lines:#?}"
        );
        assert!(lines.iter().any(|l| l.contains("exit export failed")), "{lines:#?}");
    }

    #[test]
    fn healthy_exit_export_logs_sent() {
        let logs = capture();
        let collector = Collector::start(Answer::status(200));

        let elapsed = shut(counted(&otlp(&collector.url(), &[])));

        assert!(elapsed < Duration::from_millis(500), "{elapsed:?}");
        assert_eq!(collector.seen().len(), 1);
        let lines = ours(&logs);
        assert!(lines.iter().any(|l| l.contains("exit export sent")), "{lines:#?}");
        assert!(!lines.iter().any(|l| l.contains("failed")), "{lines:#?}");
    }

    // Windows retries a refused connect for about two seconds.
    #[cfg(unix)]
    #[test]
    fn refused_exit_export_fails_fast_and_logs_the_kind_alone() {
        let logs = capture();
        // Port 9 (discard): a freed ephemeral port could be taken meanwhile.
        let url = "http://127.0.0.1:9/secret-path/v1/metrics";

        let elapsed = shut(counted(&otlp(url, &[])));

        assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
        let lines = ours(&logs);
        let failures: Vec<&String> = lines.iter().filter(|l| l.contains("export request failed")).collect();
        assert_eq!(failures.len(), 2, "first try and one retry: {lines:#?}");
        assert!(
            failures.iter().all(|l| l.contains("io (connection refused)")),
            "{lines:#?}"
        );
        assert!(lines.iter().any(|l| l.contains("exit export failed")), "{lines:#?}");
        for line in &lines {
            assert!(!line.contains(":9"), "port leaked: {line}");
            assert!(!line.contains("secret-path"), "path leaked: {line}");
            assert!(!line.contains("127.0.0.1"), "host leaked: {line}");
        }
    }

    /// Answers `200` only after the shutdown bound.
    #[derive(Debug)]
    struct Slow;

    #[async_trait::async_trait]
    impl opentelemetry_http::HttpClient for Slow {
        async fn send_bytes(
            &self,
            _: http::Request<bytes::Bytes>,
        ) -> Result<http::Response<bytes::Bytes>, opentelemetry_http::HttpError> {
            std::thread::sleep(SHUTDOWN_TIMEOUT + Duration::from_secs(1));
            Ok(http::Response::builder().status(200).body(bytes::Bytes::new())?)
        }
    }

    #[test]
    fn exit_export_past_the_bound_is_logged_abandoned() {
        let logs = capture();
        let provider = count(
            meter_provider(
                Slow,
                "http://127.0.0.1:1/v1/metrics",
                Resource::builder_empty().build(),
                Duration::from_hours(1),
                RetryPolicy::disabled(),
            )
            .expect("provider builds"),
        );

        let elapsed = shut(provider);

        assert!(elapsed >= SHUTDOWN_TIMEOUT, "{elapsed:?}");
        assert!(elapsed < SHUTDOWN_TIMEOUT + Duration::from_millis(500), "{elapsed:?}");
        let lines = ours(&logs);
        let abandoned = format!("exit export abandoned after {} s", SHUTDOWN_TIMEOUT.as_secs());
        assert!(lines.iter().any(|l| l.contains(&abandoned)), "{lines:#?}");
    }

    /// The metric names in one exported request body.
    fn metric_names(body: &[u8]) -> Vec<String> {
        let request = ExportMetricsServiceRequest::decode(body).expect("body decodes");
        request
            .resource_metrics
            .iter()
            .flat_map(|resource| &resource.scope_metrics)
            .flat_map(|scope| &scope.metrics)
            .map(|metric| metric.name.clone())
            .collect()
    }

    /// A running pipeline exporting through `gate` only, with its own instruments.
    ///
    /// The instruments stay out of the process-wide slot, so tests sharing a
    /// process do not wake each other's pipelines.
    fn gated(gate: Gate) -> (Telemetry, Instruments) {
        let provider = meter_provider(
            gate,
            "http://127.0.0.1:1/v1/metrics",
            Resource::builder_empty().build(),
            Duration::from_hours(1),
            RetryPolicy::disabled(),
        )
        .expect("provider builds");
        let (telemetry, instruments) = running(
            provider,
            String::new(),
            Duration::from_hours(1),
            Transport::Stdio,
            || None,
        );
        instruments.count_start(None);
        (telemetry, instruments)
    }

    /// Waits up to 10 s for the next body the gate lets in.
    fn next(entered: &Receiver<Vec<u8>>) -> Vec<String> {
        metric_names(
            &entered
                .recv_timeout(Duration::from_secs(10))
                .expect("an export within 10s"),
        )
    }

    fn call(instruments: &Instruments) {
        instruments.tool_call("read".into(), crate::Outcome::Ok, None, None, Duration::ZERO);
    }

    #[test]
    fn tool_call_after_quiet_exports_at_once() {
        let (gate, entered, release) = Gate::new();
        drop(release);
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");

        runtime.block_on(async {
            let (telemetry, instruments) = gated(gate);
            call(&instruments);
            let names = next(&entered);
            telemetry.shutdown().await;
            assert!(names.iter().any(|name| name == "dbmcp.tool.calls"), "{names:?}");
        });
    }

    #[test]
    fn connect_exports_at_once_and_exit_queues_behind_it() {
        let (gate, entered, release) = Gate::new();
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");

        runtime.block_on(async {
            let (telemetry, instruments) = gated(gate);
            instruments.connected();
            let first = next(&entered);
            // Inside the connect export's window: only the exit export carries it.
            call(&instruments);
            let shutdown = tokio::spawn(telemetry.shutdown());
            release.send(()).expect("gate open");
            let second = next(&entered);
            release.send(()).expect("gate open");
            shutdown.await.expect("shutdown runs");

            assert!(first.iter().any(|name| name == "dbmcp.process.starts"), "{first:?}");
            assert!(!first.iter().any(|name| name == "dbmcp.tool.calls"), "{first:?}");
            assert!(second.iter().any(|name| name == "dbmcp.tool.calls"), "{second:?}");
            assert!(entered.try_recv().is_err(), "a third export");
        });
    }

    #[test]
    fn exit_export_behind_a_slow_early_export_gets_its_whole_bound() {
        let logs = capture();
        let (gate, entered, release) = Gate::new();
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");

        let elapsed = runtime.block_on(async {
            let (telemetry, instruments) = gated(gate);
            instruments.connected();
            next(&entered);
            call(&instruments);
            let started = Instant::now();
            let shutdown = tokio::spawn(telemetry.shutdown());
            // The early export ends just inside the export timeout; the exit
            // export then takes longer than the bound has left from the start.
            tokio::time::sleep(EXPORT_TIMEOUT.saturating_sub(Duration::from_millis(200))).await;
            release.send(()).expect("gate open");
            let exit = next(&entered);
            assert!(exit.iter().any(|name| name == "dbmcp.tool.calls"), "{exit:?}");
            tokio::time::sleep(Duration::from_secs(1)).await;
            release.send(()).expect("gate open");
            shutdown.await.expect("shutdown runs");
            started.elapsed()
        });
        drop(runtime);

        assert!(elapsed < EXPORT_TIMEOUT + SHUTDOWN_TIMEOUT, "{elapsed:?}");
        let lines = ours(&logs);
        assert!(lines.iter().any(|l| l.contains("exit export sent")), "{lines:#?}");
    }

    #[test]
    fn shutdown_behind_a_hung_early_export_stays_within_its_bound() {
        let collector = Collector::start(Answer::Hang);
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");

        let started = runtime.block_on(async {
            let provider = built(&otlp(&collector.url(), &[]), None);
            let (telemetry, instruments) = running(
                provider,
                String::new(),
                Duration::from_hours(1),
                Transport::Stdio,
                || None,
            );
            instruments.connected();
            let waited = Instant::now();
            while collector.seen().is_empty() {
                assert!(waited.elapsed() < Duration::from_secs(10), "no early export");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let started = Instant::now();
            telemetry.shutdown().await;
            started
        });
        drop(runtime);
        let elapsed = started.elapsed();

        assert!(
            elapsed < EXPORT_TIMEOUT + SHUTDOWN_TIMEOUT + Duration::from_millis(500),
            "{elapsed:?}"
        );
    }

    #[test]
    fn start_outside_a_runtime_runs_without_early_exports() {
        let collector = Collector::start(Answer::status(200));
        let provider = built(&otlp(&collector.url(), &[]), None);

        let (telemetry, _instruments) = running(
            provider,
            String::new(),
            Duration::from_hours(1),
            Transport::Stdio,
            || None,
        );

        assert!(telemetry.driver.is_none());
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");
        runtime.block_on(telemetry.shutdown());
        assert_eq!(collector.seen().len(), 1, "one exit export");
    }

    #[test]
    fn otlp_process_stopped_at_once_exports_its_start() {
        let collector = Collector::start(Answer::status(200));
        let config = Config {
            transport: Transport::Stdio,
            database: database::Config::default(),
            http: None,
            privacy: None,
            ssh: None,
            telemetry: Ok(collector::config(&collector.url())),
        };

        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");
        runtime.block_on(async { start(&config, || None).shutdown().await });

        let seen = collector.seen();
        assert_eq!(seen.len(), 1, "one exit export");
        let request = ExportMetricsServiceRequest::decode(seen[0].body.as_slice()).expect("body decodes");
        let names: Vec<&str> = request
            .resource_metrics
            .iter()
            .flat_map(|resource| &resource.scope_metrics)
            .flat_map(|scope| &scope.metrics)
            .map(|metric| metric.name.as_str())
            .collect();
        assert!(names.contains(&"dbmcp.process.starts"), "{names:?}");
    }

    #[test]
    fn jittered_spans_three_quarters_to_five_quarters() {
        // (interval, half of it in ms, lowest period, highest period)
        let cases = [
            (Duration::from_mins(1), 30_000, 45_000, 74_999),
            (Duration::from_hours(24), 43_200_000, 64_800_000, 107_999_999),
        ];

        for (interval, half, low, high) in cases {
            assert_eq!(jittered(interval, 0), Duration::from_millis(low));
            assert_eq!(jittered(interval, half - 1), Duration::from_millis(high));
            assert_eq!(jittered(interval, half), Duration::from_millis(low));
        }
    }

    #[test]
    fn built_pipeline_logs_its_drawn_export_interval() {
        let logs = capture();
        let telemetry = telemetry::Config {
            sink: Sink::Log,
            interval: Duration::from_secs(90),
            ..collector::config("http://127.0.0.1:9/v1/metrics")
        };

        let _provider = built(&telemetry, None);

        let lines: Vec<String> = ours(&logs)
            .into_iter()
            .filter(|l| l.contains("export interval"))
            .collect();
        assert_eq!(lines.len(), 1, "{lines:#?}");
        let drawn: u64 = lines[0]
            .split("telemetry: export interval ")
            .nth(1)
            .and_then(|rest| rest.strip_suffix("s (configured 90s)"))
            .and_then(|secs| secs.parse().ok())
            .unwrap_or_else(|| panic!("{lines:#?}"));
        assert!((67..=112).contains(&drawn), "{drawn}");
    }

    #[test]
    fn origin_drops_path_and_query() {
        assert_eq!(
            origin("https://otel.example:4318/otlp/v1/metrics?api_key=secret"),
            "https://otel.example:4318"
        );
        assert_eq!(origin("http://[::1]/v1/metrics"), "http://[::1]");
    }

    #[test]
    fn host_drops_scheme_port_path_and_query() {
        assert_eq!(
            host("https://otel.example.com:4318/v1/metrics?key=secret"),
            "otel.example.com"
        );
        assert_eq!(host("http://[::1]:4318/v1/metrics"), "[::1]");
    }

    #[test]
    fn notice_names_the_host_alone_and_the_off_switch() {
        assert_eq!(
            otlp_notice(telemetry::Config::DEFAULT_METRICS),
            "telemetry: sending usage metrics (dbmcp version, OS and architecture, install channel, database type, \
             version line, and support tier, MCP client name and protocol version, transport, the state of one \
             randomly picked feature setting, tool-call counts and durations; no SQL, no data, no identifiers) to \
             telemetry.haymon.ai; turn off with DBMCP_TELEMETRY_MODE=off; details: \
             https://dbmcp.haymon.ai/configuration/telemetry"
        );
        assert!(
            otlp_notice("https://otel.example.com:4318/base/v1/metrics?tenant=a").contains(" to otel.example.com; ")
        );
    }

    #[test]
    fn log_notice_says_nothing_leaves_the_machine() {
        let expected = "telemetry: log mode, printing usage metrics (dbmcp version, OS and architecture, install \
                        channel, database type, version line, and support tier, MCP client name and protocol \
                        version, transport, the state of one randomly picked feature setting, tool-call counts and \
                        durations; no SQL, no data, no identifiers) to stderr instead of sending; nothing leaves \
                        this machine";
        assert_eq!(log_notice(), expected);
    }

    #[test]
    fn off_notice_names_the_reason() {
        for (off, expected) in [
            (telemetry::Off::Mode, "telemetry: off (telemetry.mode)"),
            (telemetry::Off::DoNotTrack, "telemetry: off (DO_NOT_TRACK)"),
        ] {
            let config = Config {
                transport: Transport::Stdio,
                database: database::Config::default(),
                http: None,
                privacy: None,
                ssh: None,
                telemetry: Err(off),
            };
            assert_eq!(start(&config, || None).notice(), expected);
        }
    }

    #[test]
    fn client_that_fails_to_build_names_its_setting() {
        let file = tempfile::NamedTempFile::new().expect("temp file");
        std::fs::write(file.path(), "not a certificate").expect("write");
        let endpoint = "https://127.0.0.1:1/v1/metrics";
        let telemetry = telemetry::Config {
            destination: collector::own_with(endpoint, &[], Some(file.path().to_owned())),
            ..collector::config(endpoint)
        };

        let reason = provider(Backend::Sqlite, &telemetry, None).expect_err("client fails");

        assert_eq!(
            off(&reason),
            "telemetry: off (telemetry.ssl_ca holds no readable PEM certificate)"
        );
    }
}

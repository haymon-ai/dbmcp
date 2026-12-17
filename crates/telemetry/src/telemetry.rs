//! Starting and stopping the telemetry pipeline.

use std::sync::Arc;
use std::time::Duration;

use dbmcp_types::source::Backend;
use dbmcp_types::telemetry::{self, Sink};
use dbmcp_types::{Config, Transport};
use http::Uri;
use opentelemetry::metrics::MeterProvider as _;
use opentelemetry_http::HttpClient;
use opentelemetry_otlp::{ExporterBuildError, MetricExporter, Protocol, RetryPolicy, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider, Temporality};
use tokio::task::JoinHandle;
use tracing::level_filters::LevelFilter;
use ureq::Proxy;

use crate::client::Client;
use crate::export::{Lane, SHUTDOWN_TIMEOUT};
use crate::instruments::{ExitReason, Exits, Instruments, SCOPE, Server};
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
/// Above [`FLUSH_WINDOW`], so a trailing flush reuses the leading one's
/// connection; below the 60 s idle timeout of common load balancers. Own
/// collectors keep ureq's default.
pub(crate) const IDLE_AGE: Duration = Duration::from_secs(45);

/// Largest request body; the exporter drops a larger one unsent and unretried.
pub(crate) const MAX_REQUEST: usize = 512 * 1024;

/// Shortest gap between the starts of two early flushes; later gaps grow.
pub(crate) const FLUSH_WINDOW: Duration = Duration::from_secs(30);

/// Average period of the interval export; each process jitters it 75% to 125%.
const EXPORT_PERIOD: Duration = Duration::from_hours(1);

const _: () = assert!(FLUSH_WINDOW.as_secs() < IDLE_AGE.as_secs() && IDLE_AGE.as_secs() < 60);

const WHAT: &str = "usage metrics (dbmcp version, OS and architecture, install channel, database type, version \
                    line, and support tier, MCP client name and protocol version, transport, the state of one \
                    randomly picked feature setting, tool-call counts, durations, and output sizes, catalog reads \
                    per column-rule check, which column-rule check refused a statement, why the process exited; no \
                    SQL, no data, no identifiers)";

const DETAILS: &str = "https://dbmcp.haymon.ai/configuration/telemetry";

/// Telemetry for this process: a running pipeline, or off with the reason.
///
/// [`start`] always returns one; off holds no pipeline.
#[derive(Debug, Default)]
#[must_use = "call `shutdown` on every exit path: a dropped running pipeline exports without the shutdown bound"]
pub struct Telemetry {
    lane: Option<(Lane, Exits)>,
    /// The early-export driver; only inside a Tokio runtime.
    driver: Option<JoinHandle<()>>,
    notice: Option<String>,
}

impl Telemetry {
    /// Longest [`Self::shutdown`] can take: a running early export, then the exit export.
    pub const SHUTDOWN_BOUND: Duration = EXPORT_TIMEOUT.saturating_add(SHUTDOWN_TIMEOUT);

    /// Returns the startup line to print, or `None` under `telemetry.mode: off`.
    ///
    /// It names what is sent and the endpoint's host alone, or says that
    /// nothing is sent and why; no other configured value appears in it.
    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Stops early exports, counts the exit under `reason`, then exports the last delta.
    ///
    /// Ends within [`Self::SHUTDOWN_BOUND`]; returns at once when off.
    pub async fn shutdown(self, reason: ExitReason) {
        if let Some(driver) = self.driver {
            driver.abort();
        }
        if let Some((lane, exits)) = self.lane {
            lane.close(|| exits.count(reason)).await;
        }
    }
}

/// Starts telemetry for `config`'s server and counts `dbmcp.process.starts`.
///
/// Every point carries the transport as `network.transport`; the start also
/// carries one randomly picked feature setting's state. `server` reports
/// the connected server's line and tier, read on the first `Ok` tool call.
/// The first source supplies `db.system.name` and the sampled source,
/// privacy and SSH settings. Telemetry is off when `config` has no source,
/// when `config.telemetry` is `Err`, or when the client or exporter fails to
/// build; [`Telemetry::notice`] then names the reason.
/// Never installs a global meter provider; only the first started pipeline
/// records. Early exports need a Tokio runtime; outside one, only the
/// interval and exit exports run.
pub fn start(config: &Config, server: fn() -> Option<Server<'static>>) -> Telemetry {
    let telemetry = match &config.telemetry {
        Ok(telemetry) => telemetry,
        Err(telemetry::Off::Mode) => return Telemetry::default(),
        Err(telemetry::Off::DoNotTrack) => return off("DO_NOT_TRACK"),
    };
    let Some(first) = config.sources.first() else {
        return Telemetry::default();
    };
    match provider(first.source.backend, telemetry, Proxy::try_from_env()) {
        Ok((provider, notice, interval)) => {
            // No random number: the start goes without a sample rather than a biased one.
            let sample = getrandom::u64().ok().map(|draw| sample::pick(config, first, draw));
            let (telemetry, instruments) = running(provider, notice, interval, config.transport, server);
            instruments.install(sample);
            telemetry
        }
        Err(reason) => off(&reason),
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
    let meter = provider.meter(SCOPE);
    let instruments = Instruments::new(&meter, transport, server, Arc::clone(&wake));
    let exits = Exits::new(&meter, transport);
    let lane = Lane::new(provider);
    let driver = tokio::runtime::Handle::try_current()
        .ok()
        .map(|runtime| runtime.spawn(throttle::drive(wake, lane.clone(), interval)));
    let telemetry = Telemetry {
        lane: Some((lane, exits)),
        driver,
        notice: Some(notice),
    };
    (telemetry, instruments)
}

fn off(reason: &str) -> Telemetry {
    Telemetry {
        lane: None,
        driver: None,
        notice: Some(format!("telemetry: off ({reason})")),
    }
}

/// The export period for one random `draw`: 75% to 125% of [`EXPORT_PERIOD`].
fn jittered(draw: u64) -> Duration {
    const HALF_MS: u64 = EXPORT_PERIOD.as_secs() * 500;
    EXPORT_PERIOD * 3 / 4 + Duration::from_millis(draw % HALF_MS)
}

/// Builds `telemetry`'s pipeline, the notice line naming it, and its export period.
///
/// `proxy` routes `otlp` requests. The error is a value-free reason for the
/// notice line.
pub(crate) fn provider(
    backend: Backend,
    telemetry: &telemetry::Config,
    proxy: Option<Proxy>,
) -> Result<(SdkMeterProvider, String, Duration), String> {
    let resource = resource::build(backend, telemetry);
    let endpoint = telemetry.destination.endpoint();
    let retry = RetryPolicy::recommended().with_max_retries(1);
    let interval = getrandom::u64().map_or(EXPORT_PERIOD, jittered);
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
    tracing::debug!("telemetry: export period {}s", interval.as_secs());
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

    use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    use prost::Message as _;

    use std::sync::mpsc::Receiver;

    use dbmcp_types::{Source, source};

    use super::*;
    use crate::collector::{self, Answer, Collector, Gate, Seen, capture, count, ours};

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

    /// `provider` running over stdio with an hourly interval and no server.
    fn hourly(provider: SdkMeterProvider) -> (Telemetry, Instruments) {
        running(
            provider,
            String::new(),
            Duration::from_hours(1),
            Transport::Stdio,
            || None,
        )
    }

    /// A running pipeline exporting through `gate` only, with its own instruments.
    ///
    /// The instruments stay out of the process-wide slot, so tests sharing a
    /// process do not wake each other's pipelines.
    fn gated(gate: Gate) -> (Telemetry, Instruments) {
        let (telemetry, instruments) = hourly(collector::provider(gate));
        instruments.count_start(None);
        (telemetry, instruments)
    }

    /// The metric names of the next body the gate lets in.
    fn next(entered: &Receiver<Vec<u8>>) -> Vec<String> {
        metric_names(&collector::next(entered))
    }

    fn call(instruments: &Instruments) {
        instruments.tool_call("read".into(), None, None, None, Duration::ZERO);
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
            telemetry.shutdown(ExitReason::Stopped).await;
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
            let shutdown = tokio::spawn(telemetry.shutdown(ExitReason::Stopped));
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
    fn exit_rides_its_own_pipelines_exit_export_behind_a_running_flush() {
        let (gate, entered, release) = Gate::new();
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");

        runtime.block_on(async {
            let (telemetry, instruments) = gated(gate);
            instruments.connected();
            let first = next(&entered);
            let shutdown = tokio::spawn(telemetry.shutdown(ExitReason::Ssh));
            release.send(()).expect("gate open");
            let second = next(&entered);
            release.send(()).expect("gate open");
            shutdown.await.expect("shutdown runs");

            assert!(!first.iter().any(|name| name == "dbmcp.process.exits"), "{first:?}");
            assert!(second.iter().any(|name| name == "dbmcp.process.exits"), "{second:?}");
        });
    }

    #[test]
    fn start_outside_a_runtime_runs_without_early_exports() {
        let collector = Collector::start(Answer::status(200));
        let provider = built(&otlp(&collector.url(), &[]), None);

        let (telemetry, instruments) = hourly(provider);
        instruments.count_start(None);
        instruments.connected();

        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");
        runtime.block_on(telemetry.shutdown(ExitReason::Stopped));
        assert_eq!(collector.seen().len(), 1, "the exit export alone");
    }

    #[test]
    fn otlp_process_stopped_at_once_exports_its_start() {
        let collector = Collector::start(Answer::status(200));
        let config = Config {
            transport: Transport::Stdio,
            sources: vec![Source {
                id: Source::DEFAULT_ID.to_owned(),
                source: source::Config::default(),
                privacy: None,
                ssh: None,
            }],
            http: None,
            telemetry: Ok(collector::config(&collector.url())),
        };

        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");
        runtime.block_on(async { start(&config, || None).shutdown(ExitReason::Stopped).await });

        let seen = collector.seen();
        assert_eq!(seen.len(), 1, "one exit export");
        let names = metric_names(&seen[0].body);
        assert!(names.iter().any(|name| name == "dbmcp.process.starts"), "{names:?}");
    }

    #[test]
    fn jittered_spans_45_to_75_minutes() {
        assert_eq!(jittered(0), Duration::from_mins(45));
        assert_eq!(jittered(1_799_999), Duration::from_millis(4_499_999));
        assert_eq!(jittered(1_800_000), Duration::from_mins(45));
    }

    #[test]
    fn built_pipeline_logs_its_drawn_export_period() {
        let logs = capture();
        let telemetry = telemetry::Config {
            sink: Sink::Log,
            ..collector::config("http://127.0.0.1:9/v1/metrics")
        };

        let _provider = built(&telemetry, None);

        let lines: Vec<String> = ours(&logs)
            .into_iter()
            .filter(|l| l.contains("export period"))
            .collect();
        assert_eq!(lines.len(), 1, "{lines:#?}");
        let drawn: u64 = lines[0]
            .split("telemetry: export period ")
            .nth(1)
            .and_then(|rest| rest.strip_suffix('s'))
            .and_then(|secs| secs.parse().ok())
            .unwrap_or_else(|| panic!("{lines:#?}"));
        assert!((2700..=4500).contains(&drawn), "{drawn}");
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
             randomly picked feature setting, tool-call counts, durations, and output sizes, catalog reads per \
             column-rule check, which column-rule check refused a statement, why the process exited; no SQL, no \
             data, no identifiers) to telemetry.haymon.ai; turn off with DBMCP_TELEMETRY_MODE=off; details: \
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
                        version, transport, the state of one randomly picked feature setting, tool-call counts, \
                        durations, and output sizes, catalog reads per column-rule check, which column-rule check \
                        refused a statement, why the process exited; no SQL, no data, no identifiers) to stderr \
                        instead of sending; nothing leaves this machine";
        assert_eq!(log_notice(), expected);
    }

    #[test]
    fn off_notice_names_the_reason_but_mode_off_prints_nothing() {
        for (off, expected) in [
            (telemetry::Off::Mode, None),
            (telemetry::Off::DoNotTrack, Some("telemetry: off (DO_NOT_TRACK)")),
        ] {
            let config = Config {
                transport: Transport::Stdio,
                sources: vec![Source {
                    id: Source::DEFAULT_ID.to_owned(),
                    source: source::Config::default(),
                    privacy: None,
                    ssh: None,
                }],
                http: None,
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
            off(&reason).notice(),
            Some("telemetry: off (telemetry.ssl_ca holds no readable PEM certificate)")
        );
    }
}

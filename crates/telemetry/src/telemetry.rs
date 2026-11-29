//! Starting and stopping the telemetry pipeline.

use std::time::{Duration, Instant};

use dbmcp_types::database::Backend;
use dbmcp_types::telemetry::{self, Mode};
use http::Uri;
use opentelemetry::metrics::MeterProvider as _;
use opentelemetry_otlp::RetryPolicy;
use opentelemetry_sdk::metrics::SdkMeterProvider;
use tracing::level_filters::LevelFilter;
use ureq::Proxy;

use crate::client::Client;
use crate::instruments::{self, Instruments, SCOPE, Server};
use crate::log::Log;
use crate::{pipeline, resource};

/// Upper bound on [`Telemetry::shutdown`]; the SDK's own wait ignores timeouts.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Age under which an `otlp` process without tool calls skips its export.
const YOUNG: Duration = Duration::from_mins(1);

const WHAT: &str = "usage metrics (dbmcp version, OS, database type and version line, MCP client name, \
                    tool-call counts; no SQL, no data, no identifiers)";

const DETAILS: &str = "https://dbmcp.haymon.ai/telemetry";

/// Telemetry for this process: a running pipeline, or off with the reason.
///
/// [`start`] always returns one. Off holds no pipeline, so dropping it sends
/// nothing; a running one exports when dropped without [`Self::shutdown`],
/// unbounded, so call [`Self::shutdown`] on every exit path.
#[derive(Debug)]
#[must_use = "call `shutdown` on every exit path: a dropped running pipeline exports without the two-second bound"]
pub struct Telemetry {
    live: Option<Live>,
    notice: String,
}

#[derive(Debug)]
struct Live {
    provider: SdkMeterProvider,
    /// Whether the young-process skip applies: `otlp` mode.
    skippable: bool,
    started: Instant,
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

    /// Exports the last delta and stops the reader, within two seconds.
    ///
    /// Returns at once when off. In `otlp` mode, a process younger than a
    /// minute that counted no tool call exports nothing.
    pub async fn shutdown(self) {
        let Some(live) = self.live else {
            return;
        };
        let provider = live.provider;
        if skips(live.skippable, instruments::tool_called(), live.started.elapsed()) {
            tracing::debug!("telemetry: young process without tool calls, export skipped");
            // Dropping the provider would run the SDK shutdown, which exports;
            // the process is exiting, so its reader thread ends with it.
            std::mem::forget(provider);
            return;
        }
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
                let _ = provider.shutdown();
                let _ = done.send(());
            });
        if spawned.is_ok() {
            drop(kept);
            let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, finished).await;
        } else {
            std::mem::forget(kept);
        }
    }
}

/// Starts telemetry for a `backend` server and counts `dbmcp.process.starts`.
///
/// `server` reports the connected server's line and tier, read on the first
/// `Ok` tool call. Telemetry is off when `telemetry` is `None` or when the
/// client or exporter fails to build; [`Telemetry::notice`] then names the
/// reason. Never installs a global meter provider; only the first started
/// pipeline records.
pub fn start(
    telemetry: Option<&telemetry::Config>,
    backend: Backend,
    server: fn() -> Option<Server<'static>>,
) -> Telemetry {
    let Some(telemetry) = telemetry else {
        return Telemetry {
            live: None,
            notice: off("telemetry.mode"),
        };
    };
    match provider(backend, telemetry, Proxy::try_from_env()) {
        Ok(provider) => {
            Instruments::new(&provider.meter(SCOPE), server).install();
            Telemetry {
                live: Some(Live {
                    provider,
                    skippable: telemetry.mode == Mode::Otlp,
                    started: Instant::now(),
                }),
                notice: notice(telemetry),
            }
        }
        Err(reason) => Telemetry {
            live: None,
            notice: off(&reason),
        },
    }
}

fn notice(telemetry: &telemetry::Config) -> String {
    match telemetry.mode {
        Mode::Off => off("telemetry.mode"),
        Mode::Log => {
            format!("telemetry: log mode, printing {WHAT} to stderr instead of sending; nothing leaves this machine")
        }
        Mode::Otlp => format!(
            "telemetry: sending {WHAT} to {} every {}s and at exit; turn off with DBMCP_TELEMETRY_MODE=off; \
             details: {DETAILS}",
            host(&telemetry.endpoint),
            telemetry.interval.as_secs()
        ),
    }
}

fn off(reason: &str) -> String {
    format!("telemetry: off ({reason})")
}

/// Whether shutdown skips the export: skippable, no tool call, and younger than [`YOUNG`].
fn skips(skippable: bool, called: bool, age: Duration) -> bool {
    skippable && !called && age < YOUNG
}

/// Builds the meter provider for `telemetry`'s mode; `proxy` routes `otlp` requests.
///
/// The error is a value-free reason for the notice line.
fn provider(backend: Backend, telemetry: &telemetry::Config, proxy: Option<Proxy>) -> Result<SdkMeterProvider, String> {
    let resource = resource::build(backend, telemetry);
    let endpoint = &telemetry.endpoint;
    let retry = RetryPolicy::recommended().with_max_retries(1);
    let built = match telemetry.mode {
        Mode::Off => return Err("telemetry.mode".to_owned()),
        Mode::Log => pipeline::provider(
            Log::new(origin(endpoint), debug()),
            endpoint,
            resource,
            telemetry.interval,
            retry,
        ),
        Mode::Otlp => {
            let client = Client::new(endpoint, &telemetry.headers, telemetry.ssl_ca.as_deref(), proxy)
                .map_err(|error| error.to_string())?;
            pipeline::provider(client, endpoint, resource, telemetry.interval, retry)
        }
    };
    built.map_err(|_| "the metrics exporter failed to build".to_owned())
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
    use secrecy::SecretString;

    use super::*;
    use crate::collector::{self, Answer, Collector, Seen};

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
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), SecretString::from(*value)))
                .collect(),
            ..collector::config(url)
        }
    }

    fn export(telemetry: &telemetry::Config, proxy: Option<Proxy>) -> SdkMeterProvider {
        let provider = provider(Backend::Sqlite, telemetry, proxy).expect("provider builds");
        provider
            .meter(SCOPE)
            .u64_counter("dbmcp.process.starts")
            .build()
            .add(1, &[]);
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
        let provider = provider(Backend::Sqlite, &otlp(&collector.url(), &[]), None).expect("provider builds");
        let counter = provider.meter(SCOPE).u64_counter("dbmcp.tool.calls").build();
        for n in 0..2_000 {
            counter.add(
                1,
                &[opentelemetry::KeyValue::new(
                    "dbmcp.mcp.client.name",
                    format!("{n:0>64}"),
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

    #[test]
    fn shutdown_returns_within_the_bound_when_the_collector_hangs() {
        let collector = Collector::start(Answer::Hang);
        let provider = provider(Backend::Sqlite, &otlp(&collector.url(), &[]), None).expect("provider builds");
        provider
            .meter(SCOPE)
            .u64_counter("dbmcp.process.starts")
            .build()
            .add(1, &[]);
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");

        let started = Instant::now();
        runtime.block_on(
            Telemetry {
                live: Some(Live {
                    provider,
                    skippable: false,
                    started: Instant::now(),
                }),
                notice: String::new(),
            }
            .shutdown(),
        );
        // A plain drop, as at the end of `#[tokio::main]`: nothing may be left
        // for it to wait on.
        drop(runtime);
        let elapsed = started.elapsed();

        assert!(
            elapsed >= SHUTDOWN_TIMEOUT,
            "returned before the export could finish: {elapsed:?}"
        );
        assert!(
            elapsed < SHUTDOWN_TIMEOUT + Duration::from_millis(500),
            "outlasted the bound: {elapsed:?}"
        );
        assert_eq!(collector.seen().len(), 1, "the export reached the collector");
    }

    #[test]
    fn young_otlp_process_without_calls_skips_the_export() {
        assert!(skips(true, false, Duration::ZERO));
        assert!(skips(true, false, Duration::from_secs(59)));
    }

    #[test]
    fn any_call_or_a_minute_of_age_flushes_the_export() {
        assert!(!skips(true, true, Duration::ZERO));
        assert!(!skips(true, false, YOUNG));
        assert!(!skips(true, false, Duration::from_hours(1)));
    }

    #[test]
    fn log_always_flushes() {
        assert!(!skips(false, false, Duration::ZERO));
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

    const DEFAULT: &str = "https://telemetry.haymon.ai/v1/metrics";
    const OWN: &str = "https://otel.example.com:4318/base/v1/metrics?tenant=a";

    fn with(mode: Mode, endpoint: &str) -> telemetry::Config {
        telemetry::Config {
            mode,
            interval: Duration::from_secs(90),
            ..otlp(endpoint, &[])
        }
    }

    #[test]
    fn notice_names_the_host_alone_the_interval_and_the_off_switch() {
        assert_eq!(
            notice(&with(Mode::Otlp, DEFAULT)),
            "telemetry: sending usage metrics (dbmcp version, OS, database type and version line, MCP client name, \
             tool-call counts; no SQL, no data, no identifiers) to telemetry.haymon.ai every 90s and at exit; turn \
             off with DBMCP_TELEMETRY_MODE=off; details: https://dbmcp.haymon.ai/telemetry"
        );
        assert!(notice(&with(Mode::Otlp, OWN)).contains(" to otel.example.com every 90s "));
    }

    #[test]
    fn log_notice_says_nothing_leaves_the_machine() {
        let expected = "telemetry: log mode, printing usage metrics (dbmcp version, OS, database type and version \
                        line, MCP client name, tool-call counts; no SQL, no data, no identifiers) to stderr instead \
                        of sending; nothing leaves this machine";
        assert_eq!(notice(&with(Mode::Log, DEFAULT)), expected);
        assert_eq!(notice(&with(Mode::Log, OWN)), expected);
    }

    #[test]
    fn client_that_fails_to_build_names_its_setting() {
        let file = tempfile::NamedTempFile::new().expect("temp file");
        std::fs::write(file.path(), "not a certificate").expect("write");
        let telemetry = telemetry::Config {
            ssl_ca: Some(file.path().to_owned()),
            ..otlp("https://127.0.0.1:1/v1/metrics", &[])
        };

        let reason = provider(Backend::Sqlite, &telemetry, None).expect_err("client fails");

        assert_eq!(
            off(&reason),
            "telemetry: off (telemetry.ssl_ca holds no readable PEM certificate)"
        );
    }
}

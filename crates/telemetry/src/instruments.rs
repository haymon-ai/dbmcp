//! Process-wide instruments, built once by [`crate::start`].

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use dbmcp_types::Transport;
use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Meter, ObservableCounter};

/// Instrumentation scope name; no scope version or attributes.
pub(crate) const SCOPE: &str = "dbmcp";

/// Longest client name sent, in bytes.
const CLIENT_NAME_MAX: usize = 64;

/// Distinct client names sent verbatim per process; later ones are `other`.
///
/// Each name multiplies the `dbmcp.tool.calls` points, and an export over
/// the request cap is dropped whole.
const CLIENT_NAMES_MAX: usize = 8;

/// Client name rmcp synthesizes when the client sent none.
const RMCP_PLACEHOLDER: &str = "rmcp";

/// Prefix Claude Desktop puts before the user's own server name.
const LOCAL_AGENT_MODE: &str = "local-agent-mode";

const UNKNOWN: &str = "unknown";

const OTHER: &str = "other";

/// The instruments of the running pipeline; unset while telemetry is off.
static INSTRUMENTS: OnceLock<Instruments> = OnceLock::new();

/// How a tool call ended; the `error.type` of `dbmcp.tool.calls`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The tool returned its result.
    Ok,
    /// dbmcp refused the statement.
    Refused,
    /// The database reported an error.
    DbError,
    /// The statement outlasted the query timeout.
    Timeout,
    /// The database could not be reached.
    Connection,
    /// The call's parameters were rejected.
    Invalid,
    /// Any other tool failure.
    ToolError,
}

impl Outcome {
    /// Returns the `error.type` value, or `None` for [`Outcome::Ok`].
    #[must_use]
    pub const fn error_type(self) -> Option<&'static str> {
        Some(match self {
            Self::Ok => return None,
            Self::Refused => "refused",
            Self::DbError => "db_error",
            Self::Timeout => "timeout",
            Self::Connection => "connection",
            Self::Invalid => "invalid",
            Self::ToolError => "tool_error",
        })
    }

    /// Returns the outcome whose `error.type` is `kind`, if any.
    #[must_use]
    pub fn from_kind(kind: &str) -> Option<Self> {
        [
            Self::Refused,
            Self::DbError,
            Self::Timeout,
            Self::Connection,
            Self::Invalid,
            Self::ToolError,
        ]
        .into_iter()
        .find(|outcome| outcome.error_type() == Some(kind))
    }
}

/// The connected server's line and tier, as `dbmcp.process.ready` reports them.
#[derive(Debug, Clone, Copy)]
pub struct Server<'a> {
    /// A listed line, whatever the tier; `None` is sent as `other`.
    pub line: Option<&'a str>,
    /// `supported`, `best_effort`, or `unsupported`.
    pub tier: &'static str,
}

#[derive(Debug)]
pub(crate) struct Instruments {
    /// `dbmcp.process.starts`: +1 when telemetry starts.
    starts: Counter<u64>,
    /// `dbmcp.process.ready`: +1 on the first `Ok` tool call.
    ready: Counter<u64>,
    /// `dbmcp.tool.calls`: +1 per counted tool call.
    calls: Counter<u64>,
    /// `dbmcp.uptime`: seconds since telemetry start, observed at each export.
    _uptime: ObservableCounter<u64>,
    /// `network.transport`, on every point.
    transport: &'static str,
    server: fn() -> Option<Server<'static>>,
    readied: AtomicBool,
    called: AtomicBool,
    clients: Mutex<Vec<String>>,
}

impl Instruments {
    /// Builds every instrument from `meter` for `transport`; uptime counts from now.
    pub(crate) fn new(meter: &Meter, transport: Transport, server: fn() -> Option<Server<'static>>) -> Self {
        let started = Instant::now();
        let transport = network_transport(transport);
        Self {
            starts: meter.u64_counter("dbmcp.process.starts").with_unit("{start}").build(),
            ready: meter.u64_counter("dbmcp.process.ready").with_unit("{start}").build(),
            calls: meter.u64_counter("dbmcp.tool.calls").with_unit("{call}").build(),
            _uptime: meter
                .u64_observable_counter("dbmcp.uptime")
                .with_unit("s")
                .with_callback(move |observer| {
                    observer.observe(
                        started.elapsed().as_secs(),
                        &[KeyValue::new("network.transport", transport)],
                    );
                })
                .build(),
            transport,
            server,
            readied: AtomicBool::new(false),
            called: AtomicBool::new(false),
            clients: Mutex::new(Vec::new()),
        }
    }

    /// Installs `self` process-wide and counts one start; a second call keeps the first.
    pub(crate) fn install(self) {
        INSTRUMENTS.get_or_init(|| self).count_start();
    }

    /// Counts one `dbmcp.process.starts`.
    fn count_start(&self) {
        self.starts.add(1, &[self.network()]);
    }

    fn tool_call(&self, name: Cow<'static, str>, outcome: Outcome, client: Option<&str>, protocol: Option<&str>) {
        let client = self.admit(client_name(client));
        let protocol = protocol.map(|version| KeyValue::new("mcp.protocol.version", version.to_owned()));
        self.called.store(true, Ordering::Relaxed);
        if outcome == Outcome::Ok && !self.readied.swap(true, Ordering::AcqRel) {
            let (line, tier) =
                (self.server)().map_or((OTHER, UNKNOWN), |server| (server.line.unwrap_or(OTHER), server.tier));
            let mut attributes = vec![
                KeyValue::new("dbmcp.db.line", line.to_owned()),
                KeyValue::new("dbmcp.db.tier", tier),
                KeyValue::new("dbmcp.mcp.client.name", client.clone()),
                self.network(),
            ];
            attributes.extend(protocol.clone());
            self.ready.add(1, &attributes);
        }
        let mut attributes = vec![
            KeyValue::new("gen_ai.tool.name", name),
            KeyValue::new("dbmcp.mcp.client.name", client),
            self.network(),
        ];
        attributes.extend(outcome.error_type().map(|error| KeyValue::new("error.type", error)));
        attributes.extend(protocol);
        self.calls.add(1, &attributes);
    }

    fn network(&self) -> KeyValue {
        KeyValue::new("network.transport", self.transport)
    }

    /// Returns `label`, or `other` once [`CLIENT_NAMES_MAX`] other names were sent.
    fn admit(&self, label: &str) -> String {
        if label != UNKNOWN && label != OTHER {
            let mut clients = self.clients.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !clients.iter().any(|known| known == label) {
                if clients.len() == CLIENT_NAMES_MAX {
                    return OTHER.to_owned();
                }
                clients.push(label.to_owned());
            }
        }
        label.to_owned()
    }

    fn called(&self) -> bool {
        self.called.load(Ordering::Relaxed)
    }
}

/// Whether the running pipeline counted any tool call; `false` while off.
pub(crate) fn tool_called() -> bool {
    INSTRUMENTS.get().is_some_and(Instruments::called)
}

/// Counts one call of tool `name` that ended in `outcome`, from `client`.
///
/// `client` is the client's raw name, guarded to a bounded set of labels.
/// `protocol` is the call's MCP protocol revision, already checked by the
/// caller; `None` omits `mcp.protocol.version`. The first `Ok` call of the
/// process also counts `dbmcp.process.ready` with the server [`crate::start`]
/// was given and this call's `protocol`. A no-op while telemetry is off.
pub fn tool_call(name: Cow<'static, str>, outcome: Outcome, client: Option<&str>, protocol: Option<&str>) {
    if let Some(instruments) = INSTRUMENTS.get() {
        instruments.tool_call(name, outcome, client, protocol);
    }
}

/// Spells `transport` as its semconv `network.transport` value.
const fn network_transport(transport: Transport) -> &'static str {
    match transport {
        Transport::Stdio => "pipe",
        Transport::Http => "tcp",
    }
}

fn client_name(name: Option<&str>) -> &str {
    let Some(name) = name.map(str::trim) else {
        return UNKNOWN;
    };
    if name.is_empty() || name == RMCP_PLACEHOLDER {
        UNKNOWN
    } else if name
        .strip_prefix(LOCAL_AGENT_MODE)
        .is_some_and(|rest| rest.starts_with('-'))
    {
        // The rest is the name the user gave the server: user text.
        LOCAL_AGENT_MODE
    } else if name.len() > CLIENT_NAME_MAX || !name.bytes().all(|byte| byte.is_ascii_graphic() || byte == b' ') {
        OTHER
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use dbmcp_types::telemetry::{self, Channel};
    use opentelemetry::metrics::MeterProvider as _;
    use opentelemetry_otlp::RetryPolicy;
    use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData, ResourceMetrics, ScopeMetrics};
    use opentelemetry_sdk::metrics::{
        InMemoryMetricExporter, InMemoryMetricExporterBuilder, PeriodicReader, SdkMeterProvider, Temporality,
    };

    use super::*;
    use crate::collector::{self, Capture};
    use crate::resource;
    use crate::telemetry::{MAX_REQUEST, meter_provider};

    const OUTCOMES: [Outcome; 7] = [
        Outcome::Ok,
        Outcome::Refused,
        Outcome::DbError,
        Outcome::Timeout,
        Outcome::Connection,
        Outcome::Invalid,
        Outcome::ToolError,
    ];

    /// One exported point: its attributes and value.
    type Point = (BTreeMap<String, String>, u64);

    /// Instruments over an in-memory exporter, outside the process-wide slot.
    struct Harness {
        exporter: InMemoryMetricExporter,
        provider: SdkMeterProvider,
        instruments: Instruments,
    }

    impl Harness {
        fn new() -> Self {
            Self::with(Transport::Stdio, || Some(SUPPORTED))
        }

        fn with(transport: Transport, server: fn() -> Option<Server<'static>>) -> Self {
            let exporter = InMemoryMetricExporterBuilder::new()
                .with_temporality(Temporality::Delta)
                .build();
            let provider = SdkMeterProvider::builder()
                .with_reader(PeriodicReader::builder(exporter.clone()).build())
                .build();
            let instruments = Instruments::new(&provider.meter(SCOPE), transport, server);
            Self {
                exporter,
                provider,
                instruments,
            }
        }

        /// Flushes and returns each instrument's (kind, unit, points) since the last export.
        fn export(&self) -> BTreeMap<String, (&'static str, String, Vec<Point>)> {
            self.provider.force_flush().expect("flush succeeds");
            let mut seen = BTreeMap::new();
            let finished = self.exporter.get_finished_metrics().expect("metrics kept");
            for metric in finished
                .iter()
                .flat_map(ResourceMetrics::scope_metrics)
                .flat_map(ScopeMetrics::metrics)
            {
                let AggregatedMetrics::U64(MetricData::Sum(sum)) = metric.data() else {
                    panic!("{} is not a u64 sum", metric.name());
                };
                assert_eq!(sum.temporality(), Temporality::Delta, "{}", metric.name());
                let kind = if sum.is_monotonic() { "counter" } else { "updown" };
                let points = sum.data_points().map(|point| {
                    let attributes = point
                        .attributes()
                        .map(|kv| (kv.key.to_string(), kv.value.to_string()))
                        .collect::<BTreeMap<_, _>>();
                    (attributes, point.value())
                });
                seen.entry(metric.name().to_owned())
                    .or_insert_with(|| (kind, metric.unit().to_owned(), Vec::new()))
                    .2
                    .extend(points);
            }
            self.exporter.reset();
            seen
        }

        fn points(&self, name: &str) -> Vec<Point> {
            let mut points = self
                .export()
                .remove(name)
                .map(|(_, _, points)| points)
                .unwrap_or_default();
            points.sort();
            points
        }
    }

    fn attributes(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    const SUPPORTED: Server<'static> = Server {
        line: Some("3.54"),
        tier: "supported",
    };

    #[test]
    fn recording_without_start_is_a_no_op() {
        tool_call("read".into(), Outcome::Ok, Some("claude-code"), None);

        assert!(INSTRUMENTS.get().is_none());
        assert!(!tool_called());
    }

    #[test]
    fn instruments_have_the_published_names_kinds_units_and_attributes() {
        for (transport, spelled) in [(Transport::Stdio, "pipe"), (Transport::Http, "tcp")] {
            let harness = Harness::with(transport, || Some(SUPPORTED));
            harness.instruments.count_start();
            harness
                .instruments
                .tool_call("read".into(), Outcome::Ok, Some("claude-code"), None);
            harness
                .instruments
                .tool_call("write".into(), Outcome::Refused, Some("claude-code"), None);

            let shape: Vec<_> = harness
                .export()
                .into_iter()
                .map(|(name, (kind, unit, points))| {
                    for (attributes, _) in &points {
                        assert_eq!(
                            attributes.get("network.transport").map(String::as_str),
                            Some(spelled),
                            "{name} under {transport:?}"
                        );
                    }
                    let mut keys: Vec<_> = points
                        .iter()
                        .flat_map(|(attributes, _)| attributes.keys().cloned())
                        .collect();
                    keys.sort();
                    keys.dedup();
                    (name, kind, unit, keys)
                })
                .collect();
            let expected = [
                (
                    "dbmcp.process.ready",
                    "counter",
                    "{start}",
                    vec![
                        "dbmcp.db.line",
                        "dbmcp.db.tier",
                        "dbmcp.mcp.client.name",
                        "network.transport",
                    ],
                ),
                ("dbmcp.process.starts", "counter", "{start}", vec!["network.transport"]),
                (
                    "dbmcp.tool.calls",
                    "counter",
                    "{call}",
                    vec![
                        "dbmcp.mcp.client.name",
                        "error.type",
                        "gen_ai.tool.name",
                        "network.transport",
                    ],
                ),
                ("dbmcp.uptime", "counter", "s", vec!["network.transport"]),
            ]
            .map(|(name, kind, unit, keys)| {
                (
                    name.to_owned(),
                    kind,
                    unit.to_owned(),
                    keys.into_iter().map(ToOwned::to_owned).collect::<Vec<_>>(),
                )
            });
            assert_eq!(shape, expected, "{transport:?}");
        }
    }

    #[test]
    fn each_outcome_has_its_attribute_set_and_ok_has_no_error_type() {
        let harness = Harness::new();
        let errors = [
            None,
            Some("refused"),
            Some("db_error"),
            Some("timeout"),
            Some("connection"),
            Some("invalid"),
            Some("tool_error"),
        ];
        for outcome in OUTCOMES {
            harness
                .instruments
                .tool_call("explain".into(), outcome, Some("cursor"), None);
        }

        let mut expected: Vec<Point> = errors
            .iter()
            .map(|error| {
                let mut set = attributes(&[
                    ("gen_ai.tool.name", "explain"),
                    ("dbmcp.mcp.client.name", "cursor"),
                    ("network.transport", "pipe"),
                ]);
                if let Some(error) = error {
                    set.insert("error.type".to_owned(), (*error).to_owned());
                }
                (set, 1)
            })
            .collect();
        expected.sort();
        assert_eq!(harness.points("dbmcp.tool.calls"), expected);
    }

    #[test]
    fn from_kind_reads_each_error_type_back() {
        for outcome in OUTCOMES {
            let back = outcome.error_type().and_then(Outcome::from_kind);
            assert_eq!(back, (outcome != Outcome::Ok).then_some(outcome));
        }
        assert_eq!(Outcome::from_kind("spoof"), None);
    }

    #[test]
    fn ready_fires_once_on_the_first_ok_call_with_line_tier_and_client() {
        let harness = Harness::new();
        harness
            .instruments
            .tool_call("read".into(), Outcome::DbError, Some("first"), None);
        assert!(
            harness.points("dbmcp.process.ready").is_empty(),
            "an error is not ready"
        );

        harness
            .instruments
            .tool_call("read".into(), Outcome::Ok, Some("claude-code"), None);
        harness
            .instruments
            .tool_call("read".into(), Outcome::Ok, Some("cursor"), None);

        assert_eq!(
            harness.points("dbmcp.process.ready"),
            [(
                attributes(&[
                    ("dbmcp.db.line", "3.54"),
                    ("dbmcp.db.tier", "supported"),
                    ("dbmcp.mcp.client.name", "claude-code"),
                    ("network.transport", "pipe"),
                ]),
                1
            )]
        );
        harness
            .instruments
            .tool_call("read".into(), Outcome::Ok, Some("cursor"), None);
        assert!(harness.points("dbmcp.process.ready").is_empty(), "ready fired again");
    }

    #[test]
    fn protocol_version_is_sent_when_given_and_absent_otherwise() {
        for (protocol, expected) in [(Some("2025-11-25"), Some("2025-11-25")), (None, None)] {
            let harness = Harness::new();
            harness
                .instruments
                .tool_call("read".into(), Outcome::Ok, Some("cursor"), protocol);

            let mut exported = harness.export();
            for name in ["dbmcp.process.ready", "dbmcp.tool.calls"] {
                let (_, _, points) = exported.remove(name).expect("instrument exported");
                assert_eq!(points.len(), 1, "{name}: {points:?}");
                assert_eq!(
                    points[0].0.get("mcp.protocol.version").map(String::as_str),
                    expected,
                    "{name} given {protocol:?}"
                );
            }
        }
    }

    #[test]
    fn ready_takes_the_protocol_version_of_the_first_ok_call() {
        let harness = Harness::new();
        harness
            .instruments
            .tool_call("read".into(), Outcome::DbError, Some("cursor"), Some("2026-07-28"));
        harness
            .instruments
            .tool_call("read".into(), Outcome::Ok, Some("cursor"), Some("2025-06-18"));

        let ready = harness.points("dbmcp.process.ready");
        assert_eq!(ready.len(), 1, "{ready:?}");
        assert_eq!(ready[0].0["mcp.protocol.version"], "2025-06-18");
    }

    #[test]
    fn ready_without_a_server_reports_other_and_unknown() {
        let harness = Harness::with(Transport::Stdio, || None);
        harness.instruments.tool_call("objects".into(), Outcome::Ok, None, None);

        assert_eq!(
            harness.points("dbmcp.process.ready"),
            [(
                attributes(&[
                    ("dbmcp.db.line", "other"),
                    ("dbmcp.db.tier", "unknown"),
                    ("dbmcp.mcp.client.name", "unknown"),
                    ("network.transport", "pipe"),
                ]),
                1
            )]
        );
    }

    #[test]
    fn any_counted_call_marks_the_process_called() {
        let harness = Harness::new();
        assert!(!harness.instruments.called());

        harness
            .instruments
            .tool_call("read".into(), Outcome::Invalid, None, None);

        assert!(harness.instruments.called());
    }

    #[test]
    fn uptime_counts_seconds_since_start() {
        let harness = Harness::new();

        let points = harness.points("dbmcp.uptime");

        assert_eq!(points.len(), 1);
        assert!(points[0].1 < 5, "{points:?}");
    }

    #[test]
    fn client_names_are_guarded() {
        let long = "a".repeat(65);
        let longest = "a".repeat(64);
        let rows = [
            (None, "unknown"),
            (Some("  claude-code \n"), "claude-code"),
            (Some(""), "unknown"),
            (Some("   "), "unknown"),
            (Some("rmcp"), "unknown"),
            (Some(" rmcp "), "unknown"),
            (Some(long.as_str()), "other"),
            (Some(longest.as_str()), longest.as_str()),
            (Some("claudé"), "other"),
            (Some("bad\u{7}name"), "other"),
            (Some("tab\tname"), "other"),
            (Some("Claude Desktop"), "Claude Desktop"),
            (Some("local-agent-mode-db"), "local-agent-mode"),
            (Some("local-agent-mode-my private db"), "local-agent-mode"),
            (Some("local-agent-mode"), "local-agent-mode"),
            (Some("local-agent-modes"), "local-agent-modes"),
        ];
        for (raw, expected) in rows {
            assert_eq!(client_name(raw), expected, "{raw:?}");
        }
    }

    #[test]
    fn client_names_past_the_cap_are_other() {
        let harness = Harness::new();
        let names: Vec<String> = (0..=CLIENT_NAMES_MAX).map(|n| format!("client-{n}")).collect();
        for name in names.iter().chain(&names) {
            harness
                .instruments
                .tool_call("read".into(), Outcome::Invalid, Some(name), None);
        }
        harness
            .instruments
            .tool_call("read".into(), Outcome::Invalid, Some(""), None);

        let mut sent: Vec<_> = harness
            .points("dbmcp.tool.calls")
            .into_iter()
            .map(|(attributes, value)| (attributes["dbmcp.mcp.client.name"].clone(), value))
            .collect();
        sent.sort();
        let mut expected: Vec<_> = names[..CLIENT_NAMES_MAX].iter().map(|name| (name.clone(), 2)).collect();
        expected.extend([("other".to_owned(), 2), ("unknown".to_owned(), 1)]);
        expected.sort();
        assert_eq!(sent, expected);
    }

    #[test]
    fn worst_case_export_fits_the_request_cap() {
        let capture = Capture::default();
        let provider = meter_provider(
            capture.clone(),
            "http://127.0.0.1:9/v1/metrics",
            resource::build(
                dbmcp_types::database::Backend::Postgres,
                &telemetry::Config {
                    channel: Channel::Unknown,
                    ..collector::config("http://127.0.0.1:9/v1/metrics")
                },
            ),
            Duration::from_hours(1),
            RetryPolicy::disabled(),
        )
        .expect("provider builds");
        let instruments = Instruments::new(&provider.meter(SCOPE), Transport::Stdio, || {
            Some(Server {
                line: None,
                tier: "best_effort",
            })
        });
        instruments.count_start();
        // Every admitted name at the longest length, then `other` and `unknown`.
        let mut clients: Vec<String> = (0..CLIENT_NAMES_MAX)
            .map(|n| format!("{n:0>CLIENT_NAME_MAX$}"))
            .collect();
        clients.extend(["past the cap".to_owned(), String::new()]);
        // rmcp's `ProtocolVersion::KNOWN_VERSIONS`, then absent. `dbmcp-server`'s
        // `known_protocol_versions_are_the_telemetry_worst_case` fails when rmcp
        // changes them: recheck this cap and the SDK's 2,000-series limit then.
        let protocols = [
            Some("2024-11-05"),
            Some("2025-03-26"),
            Some("2025-06-18"),
            Some("2025-11-25"),
            Some("2026-07-28"),
            None,
        ];
        for client in &clients {
            for tool in ["objects", "read", "write", "explain"] {
                for outcome in OUTCOMES {
                    for protocol in protocols {
                        instruments.tool_call(tool.into(), outcome, Some(client), protocol);
                    }
                }
            }
        }
        provider.force_flush().expect("flush succeeds");

        let bodies = capture.0.lock().expect("capture lock").clone();
        assert_eq!(bodies.len(), 1, "the export was sent");
        assert!(
            bodies[0].len() <= MAX_REQUEST,
            "worst case is {} bytes, over {MAX_REQUEST}",
            bodies[0].len()
        );
    }
}

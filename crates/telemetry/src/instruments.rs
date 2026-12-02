//! Process-wide instruments, built once by [`crate::start`].

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use dbmcp_types::Transport;
use dbmcp_types::privacy::Gate;
use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Histogram, Meter, ObservableCounter};

use crate::throttle::Wake;

/// Instrumentation scope name; no scope version or attributes.
pub(crate) const SCOPE: &str = "dbmcp";

/// Upper bounds, in seconds, of the `dbmcp.tool.duration` buckets.
///
/// Changing one is a schema change for the published histogram.
const DURATION_BOUNDS: [f64; 17] = [
    0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0,
];

/// Upper bounds, in chars, of the `dbmcp.tool.output.size` buckets.
///
/// Changing one is a schema change for the published histogram.
const OUTPUT_BOUNDS: [u32; 8] = [64, 256, 1024, 4096, 16384, 65536, 262_144, 1_048_576];

/// Upper bounds, in rounds, of the `dbmcp.policy.catalog.rounds` buckets.
///
/// Changing one is a schema change for the published histogram. The last is
/// `dbmcp_policy::CATALOG_PASSES`, the most fetches a statement can take, so
/// the bucket above it stays empty; change it with that cap.
const ROUNDS_BOUNDS: [u32; 7] = [0, 1, 2, 3, 4, 8, 16];

/// The size recorded for a result past the last [`OUTPUT_BOUNDS`] bound.
const OUTPUT_OVER: u64 = OUTPUT_BOUNDS[OUTPUT_BOUNDS.len() - 1] as u64 + 1;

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

/// How a tool call ended; the `error.type` of `dbmcp.tool.calls` and `dbmcp.tool.duration`.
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
    /// The call was cancelled before it finished.
    Cancelled,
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
            Self::Cancelled => "cancelled",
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
            Self::Cancelled,
            Self::ToolError,
        ]
        .into_iter()
        .find(|outcome| outcome.error_type() == Some(kind))
    }
}

/// Why the process exits; the `dbmcp.exit.reason` of `dbmcp.process.exits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitReason {
    /// A signal or the client ended the session.
    Stopped,
    /// The SSH tunnel failed to start.
    Ssh,
    /// The redactor or its NER model failed to load.
    Privacy,
    /// The HTTP listener could not bind.
    Bind,
    /// The MCP handshake or transport setup failed.
    Transport,
    /// Any other failure.
    Other,
}

impl ExitReason {
    /// Returns the `dbmcp.exit.reason` value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Ssh => "ssh",
            Self::Privacy => "privacy",
            Self::Bind => "bind",
            Self::Transport => "transport",
            Self::Other => "other",
        }
    }
}

/// One pipeline's `dbmcp.process.exits` counter, kept by its [`crate::Telemetry`].
#[derive(Debug)]
pub(crate) struct Exits {
    counter: Counter<u64>,
    network: KeyValue,
}

impl Exits {
    /// Builds the counter from `meter` for `transport`.
    pub(crate) fn new(meter: &Meter, transport: Transport) -> Self {
        Self {
            counter: meter.u64_counter("dbmcp.process.exits").with_unit("{exit}").build(),
            network: KeyValue::new("network.transport", network_transport(transport)),
        }
    }

    pub(crate) fn count(&self, reason: ExitReason) {
        let attributes = [
            KeyValue::new("dbmcp.exit.reason", reason.as_str()),
            self.network.clone(),
        ];
        self.counter.add(1, &attributes);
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
    /// `dbmcp.process.starts`: +1 when telemetry starts, with one sampled setting.
    starts: Counter<u64>,
    /// `dbmcp.process.ready`: +1 on the first `Ok` tool call.
    ready: Counter<u64>,
    /// `dbmcp.tool.calls`: +1 per counted tool call.
    calls: Counter<u64>,
    /// `dbmcp.tool.duration`: seconds per counted tool call.
    duration: Histogram<f64>,
    /// `dbmcp.tool.output.size`: chars per successful tool call's result.
    output: Histogram<u64>,
    /// `dbmcp.policy.catalog.rounds`: catalog fetches per statement checked against column rules.
    rounds: Histogram<u64>,
    /// `dbmcp.policy.refusals`: +1 per statement a column-rule check refused.
    refusals: Counter<u64>,
    /// `dbmcp.uptime`: seconds since telemetry start, observed at each export.
    _uptime: ObservableCounter<u64>,
    /// `network.transport`, on every point.
    network: KeyValue,
    server: fn() -> Option<Server<'static>>,
    readied: AtomicBool,
    clients: Mutex<Vec<String>>,
    wake: Arc<Wake>,
}

impl Instruments {
    /// Builds every instrument from `meter` for `transport`; uptime counts from now.
    pub(crate) fn new(
        meter: &Meter,
        transport: Transport,
        server: fn() -> Option<Server<'static>>,
        wake: Arc<Wake>,
    ) -> Self {
        let started = Instant::now();
        let network = KeyValue::new("network.transport", network_transport(transport));
        let observed = network.clone();
        Self {
            starts: meter.u64_counter("dbmcp.process.starts").with_unit("{start}").build(),
            ready: meter.u64_counter("dbmcp.process.ready").with_unit("{start}").build(),
            calls: meter.u64_counter("dbmcp.tool.calls").with_unit("{call}").build(),
            duration: meter
                .f64_histogram("dbmcp.tool.duration")
                .with_unit("s")
                .with_boundaries(DURATION_BOUNDS.to_vec())
                .build(),
            output: meter
                .u64_histogram("dbmcp.tool.output.size")
                .with_unit("{char}")
                .with_boundaries(OUTPUT_BOUNDS.map(f64::from).to_vec())
                .build(),
            rounds: meter
                .u64_histogram("dbmcp.policy.catalog.rounds")
                .with_unit("{round}")
                .with_boundaries(ROUNDS_BOUNDS.map(f64::from).to_vec())
                .build(),
            refusals: meter
                .u64_counter("dbmcp.policy.refusals")
                .with_unit("{refusal}")
                .build(),
            _uptime: meter
                .u64_observable_counter("dbmcp.uptime")
                .with_unit("s")
                .with_callback(move |observer| {
                    observer.observe(started.elapsed().as_secs(), std::slice::from_ref(&observed));
                })
                .build(),
            network,
            server,
            readied: AtomicBool::new(false),
            clients: Mutex::new(Vec::new()),
            wake,
        }
    }

    /// Installs `self` process-wide and counts one start; a second call keeps the first.
    pub(crate) fn install(self, sample: Option<[KeyValue; 2]>) {
        INSTRUMENTS.get_or_init(|| self).count_start(sample);
    }

    /// Counts one `dbmcp.process.starts` with `sample`.
    pub(crate) fn count_start(&self, sample: Option<[KeyValue; 2]>) {
        let mut attributes = vec![self.network.clone()];
        attributes.extend(sample.into_iter().flatten());
        self.starts.add(1, &attributes);
    }

    /// Counts and times one tool call, then asks for an early export.
    pub(crate) fn tool_call(
        &self,
        name: Cow<'static, str>,
        outcome: Outcome,
        client: Option<&str>,
        protocol: Option<&'static str>,
        duration: Duration,
    ) {
        let client = self.admit(client_name(client));
        let protocol = protocol.map(|version| KeyValue::new("mcp.protocol.version", version));
        if outcome == Outcome::Ok && !self.readied.swap(true, Ordering::AcqRel) {
            let (line, tier) =
                (self.server)().map_or((OTHER, UNKNOWN), |server| (server.line.unwrap_or(OTHER), server.tier));
            let mut attributes = vec![
                KeyValue::new("dbmcp.db.line", line.to_owned()),
                KeyValue::new("dbmcp.db.tier", tier),
                KeyValue::new("dbmcp.mcp.client.name", client.clone()),
                self.network.clone(),
            ];
            attributes.extend(protocol.clone());
            self.ready.add(1, &attributes);
        }
        let mut attributes = vec![KeyValue::new("gen_ai.tool.name", name), self.network.clone()];
        attributes.extend(outcome.error_type().map(|error| KeyValue::new("error.type", error)));
        self.duration.record(duration.as_secs_f64(), &attributes);
        attributes.push(KeyValue::new("dbmcp.mcp.client.name", client));
        attributes.extend(protocol);
        self.calls.add(1, &attributes);
        self.wake.trigger();
    }

    /// Records the size of one successful call's result, rounded up to its bucket's bound.
    ///
    /// An export often holds a single call, so an exact size would reveal
    /// the length of the data in the result.
    pub(crate) fn tool_output(&self, name: Cow<'static, str>, chars: usize, truncated: bool) {
        let chars = u64::try_from(chars).unwrap_or(u64::MAX);
        let rounded = OUTPUT_BOUNDS
            .into_iter()
            .map(u64::from)
            .find(|bound| chars <= *bound)
            .unwrap_or(OUTPUT_OVER);
        let attributes = [
            KeyValue::new("gen_ai.tool.name", name),
            KeyValue::new("dbmcp.tool.output.truncated", truncated),
            self.network.clone(),
        ];
        self.output.record(rounded, &attributes);
    }

    /// Records the catalog rounds one statement's analysis took.
    pub(crate) fn record_catalog_rounds(&self, rounds: u64) {
        self.rounds.record(rounds, std::slice::from_ref(&self.network));
    }

    /// Counts one refusal of tool `name` at `gate`; an unknown gate counts nothing.
    pub(crate) fn record_refusal(&self, name: Cow<'static, str>, gate: &str) {
        let Some(gate) = Gate::ALL.iter().find(|known| known.as_str() == gate) else {
            return;
        };
        let attributes = [
            KeyValue::new("dbmcp.policy.gate", gate.as_str()),
            KeyValue::new("gen_ai.tool.name", name),
            self.network.clone(),
        ];
        self.refusals.add(1, &attributes);
    }

    /// Asks for an early export.
    pub(crate) fn connected(&self) {
        self.wake.trigger();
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
}

/// Counts one call of tool `name` and records how long it took.
///
/// `client` is the client's raw name, guarded to a bounded set of labels.
/// `protocol` is the call's MCP protocol revision; `None` omits it. Neither
/// reaches `dbmcp.tool.duration`. The first `Ok` call of the process also
/// counts `dbmcp.process.ready` with the server [`crate::start`] was given.
/// Asks for an early export; a no-op while telemetry is off.
pub fn tool_call(
    name: Cow<'static, str>,
    outcome: Outcome,
    client: Option<&str>,
    protocol: Option<&'static str>,
    duration: Duration,
) {
    if let Some(instruments) = INSTRUMENTS.get() {
        instruments.tool_call(name, outcome, client, protocol, duration);
    }
}

/// Records the size, in chars, of a successful call's result to tool `name`.
///
/// `truncated` tells whether a size cap cut it. A no-op while telemetry is off.
pub fn tool_output(name: Cow<'static, str>, chars: usize, truncated: bool) {
    if let Some(instruments) = INSTRUMENTS.get() {
        instruments.tool_output(name, chars, truncated);
    }
}

/// Records how many catalog rounds one statement's analysis took.
///
/// A no-op while telemetry is off.
pub fn record_catalog_rounds(rounds: u64) {
    if let Some(instruments) = INSTRUMENTS.get() {
        instruments.record_catalog_rounds(rounds);
    }
}

/// Counts one `privacy.rules` refusal of tool `name` at `gate`.
///
/// Records nothing for an unknown gate; a no-op while telemetry is off.
pub fn record_refusal(name: Cow<'static, str>, gate: &str) {
    if let Some(instruments) = INSTRUMENTS.get() {
        instruments.record_refusal(name, gate);
    }
}

/// Asks for an early export when a client finishes connecting.
///
/// Call it on the MCP `initialized` notification. A no-op while telemetry
/// is off.
pub fn connected() {
    if let Some(instruments) = INSTRUMENTS.get() {
        instruments.connected();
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
    use std::collections::btree_map::Entry;

    use dbmcp_types::telemetry::{self, Channel};
    use opentelemetry::metrics::MeterProvider as _;
    use opentelemetry_otlp::RetryPolicy;
    use opentelemetry_sdk::metrics::data::{
        AggregatedMetrics, Histogram as HistogramData, MetricData, ResourceMetrics, ScopeMetrics,
    };
    use opentelemetry_sdk::metrics::{
        InMemoryMetricExporter, InMemoryMetricExporterBuilder, PeriodicReader, SdkMeterProvider, Temporality,
    };

    use super::*;
    use crate::collector::{self, Capture};
    use crate::resource;
    use crate::telemetry::{MAX_REQUEST, meter_provider};

    const OUTCOMES: [Outcome; 8] = [
        Outcome::Ok,
        Outcome::Refused,
        Outcome::DbError,
        Outcome::Timeout,
        Outcome::Connection,
        Outcome::Invalid,
        Outcome::Cancelled,
        Outcome::ToolError,
    ];

    const DURATION: Duration = Duration::from_millis(3);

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
            let instruments = Instruments::new(&provider.meter(SCOPE), transport, server, Arc::default());
            Self {
                exporter,
                provider,
                instruments,
            }
        }

        /// Flushes and returns each instrument's metric since the last export.
        ///
        /// A histogram point's value is its count.
        fn export(&self) -> BTreeMap<String, Metric> {
            self.provider.force_flush().expect("flush succeeds");
            let mut seen: BTreeMap<String, Metric> = BTreeMap::new();
            let finished = self.exporter.get_finished_metrics().expect("metrics kept");
            for metric in finished
                .iter()
                .flat_map(ResourceMetrics::scope_metrics)
                .flat_map(ScopeMetrics::metrics)
            {
                let entry = seen.entry(metric.name().to_owned());
                match metric.data() {
                    AggregatedMetrics::U64(MetricData::Sum(sum)) => {
                        assert_eq!(sum.temporality(), Temporality::Delta, "{}", metric.name());
                        let kind = if sum.is_monotonic() { "counter" } else { "updown" };
                        let exported = entry.or_insert_with(|| Metric {
                            kind,
                            unit: metric.unit().to_owned(),
                            ..Metric::default()
                        });
                        exported.points.extend(
                            sum.data_points()
                                .map(|point| (labels(point.attributes()), point.value())),
                        );
                    }
                    AggregatedMetrics::F64(MetricData::Histogram(histogram)) => {
                        add_histogram(entry, metric.unit(), histogram, |sum| sum);
                    }
                    AggregatedMetrics::U64(MetricData::Histogram(histogram)) => {
                        add_histogram(entry, metric.unit(), histogram, |sum| {
                            u32::try_from(sum).map(f64::from).expect("test sums fit a u32")
                        });
                    }
                    _ => panic!("{} is neither a u64 sum nor a histogram", metric.name()),
                }
            }
            self.exporter.reset();
            seen
        }

        fn points(&self, name: &str) -> Vec<Point> {
            let mut points = self
                .export()
                .remove(name)
                .map(|metric| metric.points)
                .unwrap_or_default();
            points.sort();
            points
        }
    }

    /// One exported instrument.
    #[derive(Default)]
    struct Metric {
        kind: &'static str,
        unit: String,
        points: Vec<Point>,
        bounds: Vec<f64>,
        sums: Vec<f64>,
    }

    /// Adds `histogram`'s points to its metric, each sum as `f64`.
    fn add_histogram<T: Copy>(
        entry: Entry<'_, String, Metric>,
        unit: &str,
        histogram: &HistogramData<T>,
        sum: fn(T) -> f64,
    ) {
        assert_eq!(histogram.temporality(), Temporality::Delta, "{unit}");
        let exported = entry.or_insert_with(|| Metric {
            kind: "histogram",
            unit: unit.to_owned(),
            ..Metric::default()
        });
        for point in histogram.data_points() {
            exported.points.push((labels(point.attributes()), point.count()));
            exported.bounds = point.bounds().collect();
            exported.sums.push(sum(point.sum()));
        }
    }

    fn labels<'a>(attributes: impl Iterator<Item = &'a KeyValue>) -> BTreeMap<String, String> {
        attributes
            .map(|kv| (kv.key.to_string(), kv.value.to_string()))
            .collect()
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
        tool_call("read".into(), Outcome::Ok, Some("claude-code"), None, DURATION);
        record_catalog_rounds(1);
        record_refusal("read".into(), "reference");

        assert!(INSTRUMENTS.get().is_none());
    }

    #[test]
    fn each_exit_counts_once_under_its_closed_reason() {
        let harness = Harness::new();
        let exits = Exits::new(&harness.provider.meter(SCOPE), Transport::Stdio);
        for reason in [
            ExitReason::Stopped,
            ExitReason::Ssh,
            ExitReason::Privacy,
            ExitReason::Bind,
            ExitReason::Transport,
            ExitReason::Other,
        ] {
            exits.count(reason);
        }

        let expected: Vec<Point> = ["bind", "other", "privacy", "ssh", "stopped", "transport"]
            .into_iter()
            .map(|reason| {
                let set = attributes(&[("dbmcp.exit.reason", reason), ("network.transport", "pipe")]);
                (set, 1)
            })
            .collect();
        assert_eq!(harness.points("dbmcp.process.exits"), expected);
    }

    #[test]
    fn histograms_have_the_published_bounds() {
        let harness = Harness::new();
        harness
            .instruments
            .tool_call("read".into(), Outcome::Ok, Some("claude-code"), None, DURATION);
        harness.instruments.tool_output("read".into(), 100, false);
        harness.instruments.record_catalog_rounds(2);

        let exported = harness.export();
        assert_eq!(
            exported["dbmcp.policy.catalog.rounds"].bounds,
            [0.0, 1.0, 2.0, 3.0, 4.0, 8.0, 16.0]
        );
        assert_eq!(
            exported["dbmcp.tool.output.size"].bounds,
            [64.0, 256.0, 1024.0, 4096.0, 16384.0, 65536.0, 262_144.0, 1_048_576.0]
        );
        assert_eq!(
            exported["dbmcp.tool.duration"].bounds,
            [
                0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0,
            ]
        );
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one table with a row per instrument")]
    fn instruments_have_the_published_names_kinds_units_and_attributes() {
        for (transport, spelled) in [(Transport::Stdio, "pipe"), (Transport::Http, "tcp")] {
            let harness = Harness::with(transport, || Some(SUPPORTED));
            harness.instruments.count_start(Some([
                KeyValue::new("dbmcp.config.key", "privacy.mode"),
                KeyValue::new("dbmcp.config.state", "full"),
            ]));
            harness
                .instruments
                .tool_call("read".into(), Outcome::Ok, Some("claude-code"), None, DURATION);
            harness
                .instruments
                .tool_call("write".into(), Outcome::Refused, Some("claude-code"), None, DURATION);
            harness.instruments.tool_output("read".into(), 100, false);
            harness.instruments.record_catalog_rounds(2);
            harness.instruments.record_refusal("read".into(), "reference");
            Exits::new(&harness.provider.meter(SCOPE), transport).count(ExitReason::Stopped);

            let exported = harness.export();
            let shape: Vec<_> = exported
                .into_iter()
                .map(|(name, Metric { kind, unit, points, .. })| {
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
                    "dbmcp.policy.catalog.rounds",
                    "histogram",
                    "{round}",
                    vec!["network.transport"],
                ),
                (
                    "dbmcp.policy.refusals",
                    "counter",
                    "{refusal}",
                    vec!["dbmcp.policy.gate", "gen_ai.tool.name", "network.transport"],
                ),
                (
                    "dbmcp.process.exits",
                    "counter",
                    "{exit}",
                    vec!["dbmcp.exit.reason", "network.transport"],
                ),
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
                (
                    "dbmcp.process.starts",
                    "counter",
                    "{start}",
                    vec!["dbmcp.config.key", "dbmcp.config.state", "network.transport"],
                ),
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
                (
                    "dbmcp.tool.duration",
                    "histogram",
                    "s",
                    vec!["error.type", "gen_ai.tool.name", "network.transport"],
                ),
                (
                    "dbmcp.tool.output.size",
                    "histogram",
                    "{char}",
                    vec!["dbmcp.tool.output.truncated", "gen_ai.tool.name", "network.transport"],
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
    fn start_without_a_sample_carries_the_transport_alone() {
        let harness = Harness::new();
        harness.instruments.count_start(None);

        assert_eq!(
            harness.points("dbmcp.process.starts"),
            [(attributes(&[("network.transport", "pipe")]), 1)]
        );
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
            Some("cancelled"),
            Some("tool_error"),
        ];
        for outcome in OUTCOMES {
            harness
                .instruments
                .tool_call("explain".into(), outcome, Some("cursor"), None, DURATION);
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
    fn each_call_records_one_duration_in_seconds_without_client_or_protocol() {
        let harness = Harness::new();
        for outcome in OUTCOMES {
            harness.instruments.tool_call(
                "explain".into(),
                outcome,
                Some("cursor"),
                Some("2025-11-25"),
                Duration::from_millis(1500),
            );
        }

        let mut exported = harness.export();
        let calls = exported.remove("dbmcp.tool.calls").expect("calls exported");
        let durations = exported.remove("dbmcp.tool.duration").expect("durations exported");
        let mut expected: Vec<Point> = calls
            .points
            .into_iter()
            .map(|(mut set, count)| {
                set.remove("dbmcp.mcp.client.name");
                set.remove("mcp.protocol.version");
                (set, count)
            })
            .collect();
        expected.sort();
        let mut points = durations.points;
        points.sort();
        assert_eq!(
            points, expected,
            "one duration per counted call, same tool, outcome, transport"
        );
        assert_eq!(durations.sums, [1.5; OUTCOMES.len()]);
    }

    #[test]
    fn output_sizes_are_rounded_up_to_their_bucket_per_tool_and_truncation() {
        let harness = Harness::new();
        // 64 + 256 + 256: a size on a bound keeps it, others round up.
        harness.instruments.tool_output("read".into(), 64, false);
        harness.instruments.tool_output("read".into(), 100, false);
        harness.instruments.tool_output("read".into(), 200, false);
        // 262_144 + 1_048_577: past the last bound is one char past it.
        harness.instruments.tool_output("read".into(), 98_500, true);
        harness.instruments.tool_output("read".into(), 2_000_000, true);

        let output = harness
            .export()
            .remove("dbmcp.tool.output.size")
            .expect("sizes exported");
        let mut points: Vec<_> = output.points.into_iter().zip(output.sums).collect();
        points.sort_by(|a, b| a.0.cmp(&b.0));
        let point = |truncated, count, sum| {
            let set = attributes(&[
                ("gen_ai.tool.name", "read"),
                ("dbmcp.tool.output.truncated", truncated),
                ("network.transport", "pipe"),
            ]);
            ((set, count), sum)
        };
        assert_eq!(points, [point("false", 3, 576.0), point("true", 2, 1_310_721.0)]);
    }

    #[test]
    fn refusals_count_per_gate_and_tool_and_drop_unknown_gates() {
        let harness = Harness::new();
        for gate in Gate::ALL {
            harness.instruments.record_refusal("read".into(), gate.as_str());
        }
        for unknown in ["spoof", "", "Wildcard"] {
            harness.instruments.record_refusal("read".into(), unknown);
        }

        let mut expected: Vec<Point> = [
            "lineage",
            "function",
            "type",
            "relation",
            "statement",
            "explain",
            "explain-analyze",
            "index",
            "reference",
            "combine",
            "laundering",
            "chosen",
            "computed",
            "trigger",
            "row-movement",
            "target",
            "wildcard",
            "result",
            "changed",
            "backend",
            "rollback",
        ]
        .into_iter()
        .map(|gate| {
            let set = attributes(&[
                ("dbmcp.policy.gate", gate),
                ("gen_ai.tool.name", "read"),
                ("network.transport", "pipe"),
            ]);
            (set, 1)
        })
        .collect();
        expected.sort();
        assert_eq!(harness.points("dbmcp.policy.refusals"), expected);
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
            .tool_call("read".into(), Outcome::DbError, Some("first"), None, DURATION);
        assert!(
            harness.points("dbmcp.process.ready").is_empty(),
            "an error is not ready"
        );

        harness
            .instruments
            .tool_call("read".into(), Outcome::Ok, Some("claude-code"), None, DURATION);
        harness
            .instruments
            .tool_call("read".into(), Outcome::Ok, Some("cursor"), None, DURATION);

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
            .tool_call("read".into(), Outcome::Ok, Some("cursor"), None, DURATION);
        assert!(harness.points("dbmcp.process.ready").is_empty(), "ready fired again");
    }

    #[test]
    fn protocol_version_is_sent_when_given_and_absent_otherwise() {
        for (protocol, expected) in [(Some("2025-11-25"), Some("2025-11-25")), (None, None)] {
            let harness = Harness::new();
            harness
                .instruments
                .tool_call("read".into(), Outcome::Ok, Some("cursor"), protocol, DURATION);

            let mut exported = harness.export();
            for name in ["dbmcp.process.ready", "dbmcp.tool.calls"] {
                let points = exported.remove(name).expect("instrument exported").points;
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
        harness.instruments.tool_call(
            "read".into(),
            Outcome::DbError,
            Some("cursor"),
            Some("2026-07-28"),
            DURATION,
        );
        harness
            .instruments
            .tool_call("read".into(), Outcome::Ok, Some("cursor"), Some("2025-06-18"), DURATION);

        let ready = harness.points("dbmcp.process.ready");
        assert_eq!(ready.len(), 1, "{ready:?}");
        assert_eq!(ready[0].0["mcp.protocol.version"], "2025-06-18");
    }

    #[test]
    fn ready_without_a_server_reports_other_and_unknown() {
        let harness = Harness::with(Transport::Stdio, || None);
        harness
            .instruments
            .tool_call("objects".into(), Outcome::Ok, None, None, DURATION);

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
                .tool_call("read".into(), Outcome::Invalid, Some(name), None, DURATION);
        }
        harness
            .instruments
            .tool_call("read".into(), Outcome::Invalid, Some(""), None, DURATION);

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
        let instruments = Instruments::new(
            &provider.meter(SCOPE),
            Transport::Stdio,
            || {
                Some(Server {
                    line: None,
                    tier: "best_effort",
                })
            },
            Arc::default(),
        );
        // The longest key and state.
        instruments.count_start(Some([
            KeyValue::new("dbmcp.config.key", "database.read_only"),
            KeyValue::new("dbmcp.config.state", "rules"),
        ]));
        // Every admitted name at the longest length, then `other` and `unknown`.
        let mut clients: Vec<String> = (0..CLIENT_NAMES_MAX)
            .map(|n| format!("{n:0>CLIENT_NAME_MAX$}"))
            .collect();
        clients.extend(["past the cap".to_owned(), String::new()]);
        // rmcp's `ProtocolVersion::KNOWN_VERSIONS` (guarded in `dbmcp-server`), then absent.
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
                for truncated in [false, true] {
                    instruments.tool_output(tool.into(), 1, truncated);
                }
                for gate in Gate::ALL {
                    instruments.record_refusal(tool.into(), gate.as_str());
                }
                for outcome in OUTCOMES {
                    for protocol in protocols {
                        instruments.tool_call(tool.into(), outcome, Some(client), protocol, DURATION);
                    }
                }
            }
        }
        instruments.record_catalog_rounds(16);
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

//! Test support: a loopback HTTP listener standing in for a collector or
//! proxy, a client capturing exported bodies, a settings fixture, and a
//! log capture.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use dbmcp_types::telemetry::{self, Channel, Destination, Sink};
use http::{Request, Response};
use opentelemetry::metrics::MeterProvider as _;
use opentelemetry_http::{HttpClient, HttpError};
use opentelemetry_otlp::RetryPolicy;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::metrics::SdkMeterProvider;
use secrecy::SecretString;

use crate::instruments::SCOPE;
use crate::telemetry::meter_provider;

/// `otlp` settings for [`own`]`(endpoint)`.
pub(crate) fn config(endpoint: &str) -> telemetry::Config {
    telemetry::Config {
        sink: Sink::Otlp,
        destination: own(endpoint),
        interval: Duration::from_hours(1),
        channel: Channel::Direct,
    }
}

/// The user's collector at `endpoint`, without extras.
pub(crate) fn own(endpoint: &str) -> Destination {
    own_with(endpoint, &[], None)
}

/// The user's collector at `endpoint` with `headers` and `ssl_ca`.
pub(crate) fn own_with(endpoint: &str, headers: &[(&str, &str)], ssl_ca: Option<PathBuf>) -> Destination {
    Destination::Own {
        endpoint: endpoint.to_owned(),
        headers: headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), SecretString::from(*value)))
            .collect(),
        ssl_ca,
        resource_attributes: BTreeMap::new(),
    }
}

/// Keeps every request body the exporter hands over; answers `200`.
#[derive(Debug, Clone, Default)]
pub(crate) struct Capture(pub(crate) Arc<Mutex<Vec<Vec<u8>>>>);

#[async_trait]
impl HttpClient for Capture {
    async fn send_bytes(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
        self.0.lock().expect("capture lock").push(request.body().to_vec());
        Ok(Response::builder().status(200).body(Bytes::new())?)
    }
}

/// Hands each request body to the test, then answers `200` once released.
///
/// Dropping the release sender opens the gate for good.
#[derive(Debug)]
pub(crate) struct Gate {
    entered: Sender<Vec<u8>>,
    release: Mutex<Receiver<()>>,
}

impl Gate {
    /// Returns the gate, the receiver of entered bodies, and the release sender.
    pub(crate) fn new() -> (Self, Receiver<Vec<u8>>, Sender<()>) {
        let (entered, bodies) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let gate = Self {
            entered,
            release: Mutex::new(released),
        };
        (gate, bodies, release)
    }
}

#[async_trait]
impl HttpClient for Gate {
    async fn send_bytes(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
        let _ = self.entered.send(request.body().to_vec());
        let _ = self.release.lock().expect("release lock").recv();
        Ok(Response::builder().status(200).body(Bytes::new())?)
    }
}

/// Waits up to 10 s for the next body `entered` receives from a [`Gate`].
pub(crate) fn next(entered: &Receiver<Vec<u8>>) -> Vec<u8> {
    entered
        .recv_timeout(Duration::from_secs(10))
        .expect("an export within 10s")
}

/// A provider exporting through `client` hourly, without retries.
pub(crate) fn provider<C: HttpClient + 'static>(client: C) -> SdkMeterProvider {
    meter_provider(
        client,
        "http://127.0.0.1:1/v1/metrics",
        Resource::builder_empty().build(),
        Duration::from_hours(1),
        RetryPolicy::disabled(),
    )
    .expect("provider builds")
}

/// Counts one `dbmcp.process.starts` on `provider`.
pub(crate) fn count(provider: SdkMeterProvider) -> SdkMeterProvider {
    provider
        .meter(SCOPE)
        .u64_counter("dbmcp.process.starts")
        .build()
        .add(1, &[]);
    provider
}

#[derive(Debug, Clone)]
pub(crate) enum Answer {
    /// `status` with a body of `body` bytes and the extra `headers`.
    Status {
        status: u16,
        body: usize,
        headers: Vec<(&'static str, String)>,
    },
    /// `200` keeping the connection open for the next request.
    KeepAlive,
    /// Reads the request and never answers.
    Hang,
    /// `status` announcing a longer body than it sends, then closes.
    Truncated { status: u16 },
}

impl Answer {
    pub(crate) const fn status(status: u16) -> Self {
        Self::Status {
            status,
            body: 0,
            headers: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Seen {
    /// The request line, e.g. `POST /v1/metrics HTTP/1.1`.
    pub(crate) line: String,
    /// Header names (lowercased) and values, in wire order.
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Seen {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Collector {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
    accepted: Arc<AtomicUsize>,
}

impl Collector {
    pub(crate) fn start(answer: Answer) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("loopback bind");
        let port = listener.local_addr().expect("local addr").port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&seen);
        let accepted = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&accepted);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                counted.fetch_add(1, Ordering::SeqCst);
                let kept = Arc::clone(&kept);
                let answer = answer.clone();
                std::thread::spawn(move || serve(stream, &answer, &kept));
            }
        });
        Self { port, seen, accepted }
    }

    pub(crate) const fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn url(&self) -> String {
        format!("http://127.0.0.1:{}/v1/metrics", self.port)
    }

    pub(crate) fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("seen lock").clone()
    }

    /// Connections accepted so far.
    pub(crate) fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

fn serve(mut stream: TcpStream, answer: &Answer, seen: &Mutex<Vec<Seen>>) {
    let mut reader = BufReader::new(stream.try_clone().expect("stream clone"));
    while answer_one(&mut reader, &mut stream, answer, seen) {}
}

/// Reads and answers one request; `true` when the connection stays open.
fn answer_one(
    reader: &mut BufReader<TcpStream>,
    stream: &mut TcpStream,
    answer: &Answer,
    seen: &Mutex<Vec<Seen>>,
) -> bool {
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.is_empty() {
        return false;
    }
    let mut headers = Vec::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() || header.trim_end().is_empty() {
            break;
        }
        if let Some((name, value)) = header.trim_end().split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    seen.lock().expect("seen lock").push(Seen {
        line: line.trim_end().to_owned(),
        headers,
        body,
    });

    match answer {
        Answer::KeepAlive => {
            return stream.write_all(b"HTTP/1.1 200 X\r\ncontent-length: 0\r\n\r\n").is_ok();
        }
        Answer::Hang => std::thread::sleep(Duration::from_mins(1)),
        Answer::Truncated { status } => {
            let head = format!("HTTP/1.1 {status} X\r\ncontent-length: 100\r\nconnection: close\r\n\r\nshort");
            let _ = stream.write_all(head.as_bytes());
        }
        Answer::Status { status, body, headers } => {
            let mut head = format!("HTTP/1.1 {status} X\r\ncontent-length: {body}\r\nconnection: close\r\n");
            for (name, value) in headers {
                let _ = write!(head, "{name}: {value}\r\n");
            }
            head.push_str("\r\n");
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&vec![b'x'; *body]);
        }
    }
    false
}

/// Captures every thread's `dbmcp_telemetry` events.
///
/// Installs the global subscriber, so it needs nextest's one process per
/// test; the reader and shutdown threads log outside a scoped default.
pub(crate) fn capture() -> Arc<Mutex<Vec<u8>>> {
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

/// A writer appending to a shared buffer.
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
pub(crate) fn ours(buffer: &Mutex<Vec<u8>>) -> Vec<String> {
    String::from_utf8_lossy(&buffer.lock().expect("buffer"))
        .lines()
        .filter(|line| line.contains("dbmcp_telemetry"))
        .map(ToOwned::to_owned)
        .collect()
}

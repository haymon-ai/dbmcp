//! Serves a catalog from an app inside the test and follows its changes over HTTP.
//!
//! Shared by the networked functional tests. The sources reach the database `DBMCP_DB_*`
//! names, through sshd when `DBMCP_SSH_HOST` is set. The app serves until its process ends,
//! so each test needs its own process, which nextest gives it.

use std::collections::{BTreeMap, VecDeque};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dbmcp_app::{App, Applied, BoxFuture, Catalog, Changes, Document, Entries, Listed, LoadOptions, Setup, Snapshot};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::{Notify, watch};

const TIMEOUT: Duration = Duration::from_secs(20);

/// `database.connection_timeout` of the source that never connects.
const SILENT_SECS: u64 = 5;

struct Entry {
    key: &'static str,
    id: &'static str,
    settings: Value,
}

struct Change {
    changed: Vec<Entry>,
    gone: Vec<&'static str>,
}

#[derive(Clone)]
struct Store(Arc<Shared>);

struct Shared {
    start: Vec<Entry>,
    next: Mutex<VecDeque<Change>>,
    wake: Notify,
    applied: watch::Sender<Applied>,
}

fn listed(sources: &[Entry], entries: &Entries) -> Vec<Listed> {
    let list = |entry: &Entry| Listed {
        key: entry.key.to_owned(),
        id: entry.id.to_owned(),
        labels: BTreeMap::new(),
        source: entries
            .check(entry.id, &entry.settings, &BTreeMap::new())
            .map(|(source, _)| source),
    };
    sources.iter().map(list).collect()
}

impl Catalog for Store {
    fn snapshot<'a>(&'a self, entries: &'a Entries) -> BoxFuture<'a, Result<Snapshot, String>> {
        let sources = listed(&self.0.start, entries);
        Box::pin(async { Ok(Snapshot { sources, upto: 0 }) })
    }

    fn changes<'a>(&'a self, since: i64, entries: &'a Entries) -> BoxFuture<'a, Result<Changes, String>> {
        let next = self.0.next.lock().expect("no holder panics").pop_front();
        let changes = next.map_or(Changes::Unchanged, |Change { changed, gone }| Changes::Delta {
            changed: listed(&changed, entries),
            gone: gone.into_iter().map(str::to_owned).collect(),
            upto: since + 1,
        });
        Box::pin(async { Ok(changes) })
    }

    fn woken(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.0.wake.notified())
    }

    fn settled(&self, applied: &Applied) {
        self.0.applied.send_replace(applied.clone());
    }
}

struct Served {
    store: Store,
    port: u16,
}

impl Served {
    async fn new(start: Vec<Entry>, setup: Setup) -> Self {
        let store = Store(Arc::new(Shared {
            start,
            next: Mutex::default(),
            wake: Notify::new(),
            applied: watch::Sender::default(),
        }));
        let port = free_port();
        let mut options = LoadOptions::default();
        options.documents = vec![Document::new(
            "app.yaml",
            format!("transport: http\nhttp:\n  port: {port}\n"),
        )];
        let app = App::new("catalog-test", "0.0.0").catalog(store.clone(), setup);
        std::thread::spawn(move || app.run_with(options));

        let listening = async {
            while !listens(port).await {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(TIMEOUT, listening).await.expect("the app listens");
        // The app's hook leaves out the message, which a failed assertion needs.
        drop(std::panic::take_hook());
        Self { store, port }
    }

    /// Returns once the sources are swapped; none may be broken.
    async fn change(&self, changed: Vec<Entry>, gone: Vec<&'static str>) {
        let mut applied = self.store.0.applied.subscribe();
        let upto = applied.borrow().upto + 1;
        let change = Change { changed, gone };
        self.store.0.next.lock().expect("no holder panics").push_back(change);
        self.store.0.wake.notify_one();
        let settled = tokio::time::timeout(TIMEOUT, applied.wait_for(|applied| applied.upto == upto)).await;
        let applied = settled.expect("the change applies").expect("the store lives");
        assert!(applied.broken.is_empty(), "{:?}", applied.broken);
    }

    async fn request(&self, method: &str, params: Value) -> Value {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
        let request = format!(
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\n\
             Accept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut response = String::new();
        let exchange = async {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).await?;
            stream.write_all(request.as_bytes()).await?;
            stream.read_to_string(&mut response).await
        };
        let exchanged = tokio::time::timeout(TIMEOUT, exchange).await;
        exchanged.expect("an answer in time").expect("an HTTP exchange");
        let (_, body) = response.split_once("\r\n\r\n").expect("an HTTP response");
        serde_json::from_str(body).unwrap_or_else(|error| panic!("{error}: {response}"))
    }

    /// The prefix of each `read` tool, in order; empty for a bare one.
    async fn prefixes(&self) -> Vec<String> {
        let listed = self.request("tools/list", json!({})).await;
        let tools = listed["result"]["tools"].as_array().expect("tools").iter();
        tools
            .filter_map(|tool| Some(tool["name"].as_str()?.strip_suffix("read")?.to_owned()))
            .collect()
    }

    async fn call(&self, tool: &str, query: &str) -> Value {
        let params = json!({ "name": tool, "arguments": { "query": query } });
        self.request("tools/call", params).await["result"].take()
    }

    /// The column `v` of the first row.
    async fn value(&self, tool: &str, query: &str) -> Value {
        let mut result = self.call(tool, query).await;
        assert_ne!(result["isError"], true, "{tool}: {result}");
        result["structuredContent"]["rows"][0]["v"].take()
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a free port");
    listener.local_addr().expect("a local address").port()
}

/// Connects to nothing: MySQL blocks a host after too many dropped connections.
fn is_free(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}

async fn listens(port: u16) -> bool {
    TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.is_ok()
}

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set (run via ./tests/run.sh)"))
}

fn port_var(name: &str) -> u16 {
    var(name).parse().expect("a port")
}

/// Settings that reach the seeded database `name`, through sshd in the SSH suite.
fn seeded(name: &str) -> Value {
    let backend = var("DBMCP_DB_BACKEND");
    let mut settings = json!({
        "database": {
            "backend": backend,
            "host": var("DBMCP_DB_HOST"),
            "port": port_var("DBMCP_DB_PORT"),
            "user": if backend == "postgres" { "postgres" } else { "root" },
            "name": name,
            // One connection, so its session tells whether the source was replaced.
            "max_pool_size": 1,
        },
    });
    if let Ok(host) = std::env::var("DBMCP_SSH_HOST") {
        settings["ssh"] = json!({
            "host": host,
            "port": port_var("DBMCP_SSH_PORT"),
            "user": var("DBMCP_SSH_USER"),
            "password": var("DBMCP_SSH_PASSWORD"),
            "strict_host_key_checking": "no",
        });
    }
    settings
}

/// As [`seeded`], but the first host it connects to accepts and never answers.
fn silent(listener: &TcpListener) -> Value {
    let mut settings = seeded("app");
    let first = if settings["ssh"].is_null() { "database" } else { "ssh" };
    settings[first]["host"] = json!("127.0.0.1");
    settings[first]["port"] = json!(listener.local_addr().expect("a local address").port());
    settings["database"]["connection_timeout"] = json!(SILENT_SECS);
    settings
}

/// Adds, changes and removes sources while the app serves; the others keep their connections.
pub async fn assert_follows_changes() {
    let (database, session) = if var("DBMCP_DB_BACKEND") == "postgres" {
        ("SELECT current_database() AS v", "SELECT pg_backend_pid() AS v")
    } else {
        ("SELECT DATABASE() AS v", "SELECT CONNECTION_ID() AS v")
    };
    let mut settings = seeded("app");
    let tunnel = settings.get_mut("ssh").map(|ssh| {
        let port = free_port();
        ssh["local_port"] = json!(port);
        port
    });
    let app = Entry {
        key: "1",
        id: "app",
        settings,
    };
    let second = |id, name| Entry {
        key: "2",
        id,
        settings: seeded(name),
    };

    let served = Served::new(vec![app], Setup::FirstCall).await;
    assert_eq!(served.prefixes().await, [""]);
    let user = served.value("read", "SELECT name AS v FROM users WHERE id = 1").await;
    assert_eq!(user, "Alice Johnson");
    let running = served.value("read", session).await;
    assert!(running.is_number(), "{running}");

    served.change(vec![second("events", "analytics")], Vec::new()).await;
    assert_eq!(served.prefixes().await, ["app_", "events_"]);
    assert_eq!(served.value("events_read", database).await, "analytics");
    assert_eq!(served.value("app_read", database).await, "app");
    assert_eq!(served.value("app_read", session).await, running, "it was not replaced");

    served.change(vec![second("people", "app")], Vec::new()).await;
    assert_eq!(served.prefixes().await, ["app_", "people_"]);
    assert_eq!(served.value("people_read", database).await, "app");
    assert_eq!(served.value("app_read", session).await, running, "it was not replaced");
    let kept = served.value("people_read", session).await;
    assert_ne!(kept, running, "each source has its own connection");
    if let Some(port) = tunnel {
        assert!(!is_free(port), "the tunnel listens");
    }

    served.change(Vec::new(), vec!["1"]).await;
    assert_eq!(served.prefixes().await, [""]);
    assert_eq!(served.value("read", session).await, kept, "it was not replaced");
    if let Some(port) = tunnel {
        let closed = async {
            while !is_free(port) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(TIMEOUT, closed)
            .await
            .expect("the tunnel of the removed source closes");
    }
}

/// Adds a source whose host never answers; the others serve and change while a call to it waits.
pub async fn assert_outlives_a_silent_host() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a free port");
    let entry = |key, id, settings| Entry { key, id, settings };
    let served = Served::new(vec![entry("1", "app", seeded("app"))], Setup::Start).await;
    let one = "SELECT 1 AS v";

    served
        .change(vec![entry("2", "silent", silent(&listener))], Vec::new())
        .await;
    let others = async {
        assert_eq!(served.value("app_read", one).await, 1);
        served
            .change(vec![entry("3", "events", seeded("analytics"))], Vec::new())
            .await;
        assert_eq!(served.value("events_read", one).await, 1);
        assert_eq!(served.value("app_read", one).await, 1);
    };
    let waiting = served.call("silent_read", one);
    tokio::pin!(waiting);
    tokio::select! {
        biased;
        failed = &mut waiting => panic!("the silent source answered first: {failed}"),
        () = others => {}
    }

    let failed = waiting.await;
    assert_eq!(failed["isError"], true, "{failed}");
    assert_eq!(served.prefixes().await, ["app_", "silent_", "events_"]);
    assert_eq!(served.value("app_read", one).await, 1);
}

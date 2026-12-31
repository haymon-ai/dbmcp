//! Runs a build shaped like one in another repository, over HTTP.
//!
//! It breaks when a change to the extension seam would break such a build, so
//! dbmcp items come from `dbmcp_app` only, and each new hook gets a use here.
//!
//! `App::run` serves until a signal, so the test runs its own binary again as
//! that build. The child runs every test in this file: keep it to one.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead as _, BufReader, ErrorKind, Read as _, Write as _};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post, put};
use dbmcp_app::{
    Announcer, App, Applied, Before, BoxFuture, Call, CallGuard, CallId, CallObserver, CallRecord, Catalog, Changes,
    Check, Config, Configuration, Decision, Document, Entries, ExposeSecret as _, Extension, ExtensionInit, Hub,
    Listed, LoadOptions, Reconfigure, Refusal, ReloadOutcome, SecretString, Snapshot, Source, Statement, Storage,
    TemplateError, Transport, Verdict, is_reference, parse_yaml, probe_source, substitute, variables,
};
use dbmcp_testing::net::free_port;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;

/// Set for the child that runs [`build`].
const CHILD: &str = "DOWNSTREAM_BUILD";

/// Names the file the build writes its trail to when it closes.
const TRAIL: &str = "DOWNSTREAM_TRAIL";

const TIMEOUT: Duration = Duration::from_secs(20);

/// What the other repository's `main` returns.
fn build() -> ExitCode {
    let store = Store::new("sources:\n  sales: {}\n");
    let console = Console::new(&store);
    App::new("downstream", "1.2.3")
        .description("A downstream build.")
        .homepage("https://downstream.example")
        .storage(store)
        // First, so the others can require its trail and gate.
        .extension(Auth::default())
        .extension(Access::default())
        .extension(console)
        .run()
}

/// Config the console edits while the server runs.
#[derive(Debug)]
struct Store {
    /// Each edit, with its revision.
    edits: watch::Receiver<(i64, String)>,
    editor: watch::Sender<(i64, String)>,
    settled: Arc<Mutex<Option<ReloadOutcome>>>,
}

impl Store {
    fn new(yaml: &str) -> Self {
        let (editor, edits) = watch::channel((0, yaml.to_owned()));
        Self {
            edits,
            editor,
            settled: Arc::default(),
        }
    }
}

impl Storage for Store {
    fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
        let document = Document::new("store.yaml", self.edits.borrow().1.as_str());
        Box::pin(async move { Ok(vec![document]) })
    }

    fn revision(&self) -> BoxFuture<'_, Result<i64, String>> {
        let revision = self.edits.borrow().0;
        Box::pin(async move { Ok(revision) })
    }

    fn woken(&self) -> BoxFuture<'_, ()> {
        let mut edits = self.edits.clone();
        Box::pin(async move {
            if edits.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        })
    }

    fn settled(&self, outcome: &ReloadOutcome) {
        *self.settled.lock().expect("settled lock") = Some(outcome.clone());
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AuthConfig {
    auth: Option<AuthSection>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AuthSection {
    token: String,
    user: String,
}

impl Configuration for AuthConfig {
    fn validate(&self, errors: &mut Vec<String>) {
        if self.auth.as_ref().is_some_and(|auth| auth.token.is_empty()) {
            errors.push("auth.token: must not be empty".to_owned());
        }
    }

    fn validate_with(&self, global: &Config, errors: &mut Vec<String>) {
        if self.auth.is_some() && global.transport != Transport::Http {
            errors.push("auth: needs transport: http".to_owned());
        }
    }
}

#[derive(Clone, Debug)]
struct Identity(String);

#[derive(Debug, Default)]
struct Auth(Gate);

#[derive(Debug)]
struct Login {
    /// Replaced when a hotreload changes it.
    section: RwLock<Arc<AuthSection>>,
    trail: Arc<Trail>,
}

impl Extension for Auth {
    type Config = AuthConfig;

    async fn init(&mut self, init: ExtensionInit<AuthConfig>, hub: &mut Hub) -> Result<(), String> {
        let trail = Arc::<Trail>::default();
        hub.provide(Arc::clone(&trail))?;
        self.0 = Gate(init.config.auth.map(|section| {
            let section = RwLock::new(Arc::new(section));
            Arc::new(Login { section, trail })
        }));
        hub.provide(self.0.clone())
    }

    async fn reconfigure(&self, config: AuthConfig, _: Arc<Config>) -> Result<Reconfigure, String> {
        // `route` is not read again, so turning auth on or off needs a restart.
        let (Some(login), Some(section)) = (self.0.0.clone(), config.auth) else {
            return Ok(Reconfigure::Restart);
        };
        let section = Arc::new(section);
        Ok(Reconfigure::commit(move || {
            *login.section.write().expect("section lock") = section;
        }))
    }

    fn authenticates(config: &AuthConfig) -> bool {
        config.auth.is_some()
    }

    fn route(&self, router: axum::Router) -> axum::Router {
        self.0.wrap(router)
    }
}

/// The `auth` check, for pages of extensions plugged in after [`Auth`].
#[derive(Clone, Debug, Default)]
struct Gate(Option<Arc<Login>>);

impl Gate {
    fn wrap(&self, router: axum::Router) -> axum::Router {
        match &self.0 {
            Some(login) => router.layer(axum::middleware::from_fn_with_state(Arc::clone(login), authenticate)),
            None => router,
        }
    }
}

async fn authenticate(State(login): State<Arc<Login>>, mut request: Request, next: Next) -> Response {
    let section = Arc::clone(&login.section.read().expect("section lock"));
    let expected = format!("Bearer {}", section.token);
    if request.headers().get(header::AUTHORIZATION).map(HeaderValue::as_bytes) != Some(expected.as_bytes()) {
        login.trail.push("- refused".to_owned());
        return StatusCode::UNAUTHORIZED.into_response();
    }
    request.extensions_mut().insert(Identity(section.user.clone()));
    next.run(request).await
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AccessConfig {
    /// The source ids each user may call; required, so the build never serves unguarded.
    access: BTreeMap<String, Vec<String>>,
}

impl Configuration for AccessConfig {}

#[derive(Debug, Default)]
struct Access(Option<Arc<Grants>>);

#[derive(Debug)]
struct Grants {
    users: RwLock<BTreeMap<String, Vec<String>>>,
    announcer: Announcer,
    gate: Gate,
}

impl Extension for Access {
    type Config = AccessConfig;

    async fn init(&mut self, init: ExtensionInit<AccessConfig>, hub: &mut Hub) -> Result<(), String> {
        self.0 = Some(Arc::new(Grants {
            users: RwLock::new(init.config.access),
            announcer: init.announcer,
            gate: hub.require()?,
        }));
        Ok(())
    }

    fn routes(&self) -> Option<axum::Router> {
        let grants = self.0.clone()?;
        let gate = grants.gate.clone();
        let grant = move |users: String| async move {
            let users = serde_json::from_str(&users).expect("the test sends grants");
            *grants.users.write().expect("grants lock") = users;
            grants.announcer.tools_changed();
            StatusCode::NO_CONTENT
        };
        Some(gate.wrap(axum::Router::new().route("/grants", put(grant))))
    }

    fn guard(&self) -> Option<Arc<dyn CallGuard>> {
        self.0.clone().map(|grants| grants as Arc<dyn CallGuard>)
    }
}

impl CallGuard for Grants {
    fn check<'a>(&'a self, call: &'a Call<'a>) -> Check<'a> {
        Box::pin(async move {
            let users = self.users.read().expect("grants lock");
            let entry = call
                .caller
                .get::<Identity>()
                .and_then(|identity| users.get_key_value(&identity.0));
            let denied = Verdict::deny(Refusal::new("no grant for this source")).because("grant:none");
            let Some((user, sources)) = entry else {
                return denied;
            };
            let verdict = if sources.iter().any(|source| source == call.source) {
                Verdict::allow().because("granted")
            } else {
                denied
            };
            assert!(
                call.facts
                    .is_some_and(|facts| facts.key == call.source && facts.backend == Some("sqlite"))
            );
            verdict.by_rule(format!("access.{user}"))
        })
    }
}

/// One line per call (caller, source, tool, outcome, reason, rule, statement) or refused request.
#[derive(Debug, Default)]
struct Trail {
    lines: Mutex<Vec<String>>,
    /// The statements of the calls let through that have not ended.
    begun: Mutex<HashMap<CallId, Option<String>>>,
}

impl Trail {
    fn push(&self, line: String) {
        self.lines.lock().expect("trail lock").push(line);
    }
}

impl CallObserver for Trail {
    fn before<'a>(&'a self, call: &'a Call<'a>) -> Before<'a> {
        let id = call.id.expect("a call has an id");
        self.begun.lock().expect("begun lock").insert(id, text(call.statement));
        Box::pin(std::future::ready(Ok(())))
    }

    fn on_call(&self, record: &CallRecord<'_>) {
        let caller = record.caller.get::<Identity>().map_or("-", |identity| &identity.0);
        let outcome = record.outcome.error_type().unwrap_or("ok");
        let (reason, rule) = match &record.verdict {
            Some(Decision::Allowed { reason, rule, .. } | Decision::Denied { reason, rule, .. }) => {
                (*reason, rule.as_deref())
            }
            _ => (None, None),
        };
        let begun = self.begun.lock().expect("begun lock").remove(&record.id);
        let statement = text(record.statement);
        let suffix = match begun {
            None => " (never begun)",
            Some(begun) if begun == statement => "",
            Some(_) => " (another statement)",
        };
        self.push(format!(
            "{caller} {} {} {outcome} {} {} [{}]{suffix}",
            record.source,
            record.tool,
            reason.unwrap_or("-"),
            rule.unwrap_or("-"),
            statement.as_deref().unwrap_or("-")
        ));
    }
}

fn text(statement: Option<Statement<'_>>) -> Option<String> {
    statement.map(|statement| statement.as_str().to_owned())
}

#[derive(Debug)]
struct Console {
    editor: watch::Sender<(i64, String)>,
    settled: Arc<Mutex<Option<ReloadOutcome>>>,
    trail: Arc<Trail>,
    gate: Gate,
    running: Option<Arc<ExtensionInit<()>>>,
}

impl Console {
    fn new(store: &Store) -> Self {
        Self {
            editor: store.editor.clone(),
            settled: Arc::clone(&store.settled),
            trail: Arc::default(),
            gate: Gate::default(),
            running: None,
        }
    }
}

impl Extension for Console {
    type Config = ();

    async fn init(&mut self, init: ExtensionInit<()>, hub: &mut Hub) -> Result<(), String> {
        if init.global.transport != Transport::Http {
            return Err("console: needs the http transport".to_owned());
        }
        self.running = Some(Arc::new(init));
        self.trail = hub.require()?;
        self.gate = hub.require()?;
        Ok(())
    }

    fn observer(&self) -> Option<Arc<dyn CallObserver>> {
        Some(Arc::clone(&self.trail) as Arc<dyn CallObserver>)
    }

    fn routes(&self) -> Option<axum::Router> {
        let running = self.running.clone().expect("init runs before routes");
        let drafts = running.drafts.clone();
        let settled = Arc::clone(&self.settled);
        let trail = Arc::clone(&self.trail);
        let editor = self.editor.clone();
        let show = move || async move {
            json!({
                "started": ids(&running.global),
                "serving": ids(&running.live.borrow()),
                "settled": settled.lock().expect("settled lock").as_ref().map(spell),
                "trail": *trail.lines.lock().expect("trail lock"),
                "running": trail.begun.lock().expect("begun lock").len(),
            })
            .to_string()
        };
        let unsettled = Arc::clone(&self.settled);
        let edit = move |yaml: String| async move {
            // So the outcome a test waits for is this edit's.
            *unsettled.lock().expect("settled lock") = None;
            editor.send_modify(|(revision, text)| (*revision, *text) = (*revision + 1, yaml));
            StatusCode::ACCEPTED
        };
        let check = move |yaml: String| async move {
            match drafts.check(vec![Document::new("draft.yaml", yaml)]).await {
                Ok((loaded, _)) => ids(&loaded.config).join(","),
                Err(error) => error.to_string(),
            }
        };
        let running = self.running.clone().expect("init runs before routes");
        // Tests a draft: the first source on another file.
        let probe = move |file: String| async move {
            let mut draft = running.live.borrow().sources[0].clone();
            draft.database.name = Some(file);
            match probe_source(&draft).await {
                Ok(()) => "ok",
                Err(error) => error.kind(),
            }
        };
        let pages = axum::Router::new()
            .route("/console", get(show).put(edit))
            .route("/console/check", post(check))
            .route("/console/probe", post(probe));
        Some(self.gate.wrap(pages))
    }

    async fn close(&self, _: tokio::time::Instant) {
        // Nothing but the app waits for this write.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let lines = self.trail.lines.lock().expect("trail lock").join("\n");
        let path = std::env::var_os(TRAIL).expect("the test names the trail file");
        std::fs::write(path, lines).expect("write the trail");
    }
}

fn ids(config: &Config) -> Vec<&str> {
    config.sources.iter().map(|source| source.id.as_str()).collect()
}

fn spell(outcome: &ReloadOutcome) -> String {
    match outcome {
        ReloadOutcome::Applied { pending_restart, .. } => format!("applied {pending_restart:?}"),
        ReloadOutcome::Refused { kind, pending_restart } => format!("refused {kind} {pending_restart:?}"),
        _ => "unknown".to_owned(),
    }
}

struct Shelf {
    entries: Vec<(String, Value)>,
    /// By setting path.
    secrets: BTreeMap<String, SecretString>,
    applied: Mutex<Option<Applied>>,
}

impl Shelf {
    fn listed(&self, entries: &Entries) -> Vec<Listed> {
        let list = |(id, entry): &(String, Value)| Listed {
            key: format!("key-of-{id}"),
            id: id.clone(),
            labels: BTreeMap::from([("team".to_owned(), "sales".to_owned())]),
            source: entries
                .check(id, entry, &self.secrets)
                .map(|(source, _): (Source, _)| source)
                .map_err(|problems| {
                    let reasons = problems.iter().map(|one| one.value_free().to_string());
                    reasons.collect::<Vec<_>>().join("\n")
                }),
        };
        self.entries.iter().map(list).collect()
    }
}

impl Catalog for Shelf {
    fn snapshot<'a>(&'a self, entries: &'a Entries) -> BoxFuture<'a, Result<Snapshot, String>> {
        let sources = self.listed(entries);
        Box::pin(async { Ok(Snapshot { sources, upto: 1 }) })
    }

    fn changes<'a>(&'a self, since: i64, _: &'a Entries) -> BoxFuture<'a, Result<Changes, String>> {
        Box::pin(async move { Ok(if since < 1 { Changes::Resync } else { Changes::Unchanged }) })
    }

    fn woken(&self) -> BoxFuture<'_, ()> {
        Box::pin(std::future::pending())
    }

    fn settled(&self, applied: &Applied) {
        *self.applied.lock().expect("applied lock") = Some(applied.clone());
    }
}

/// Compiles the seam; serves nothing.
fn assert_checks_shelf() {
    let shelf = |yaml: &str| Shelf {
        entries: vec![("sales".to_owned(), parse_yaml(yaml).expect("valid YAML"))],
        secrets: BTreeMap::from([("database.password".to_owned(), SecretString::from("a${B}"))]),
        applied: Mutex::default(),
    };
    let good = shelf("database:\n  backend: postgres\n  name: crm\n");
    let bad = shelf("database:\n  backend: oracle\n");
    let app = App::new("downstream", "1.2.3").catalog(shelf(""));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime builds");
    let entries = runtime
        .block_on(app.check(LoadOptions::default()))
        .map(|(loaded, _)| loaded.entries)
        .expect("the config is valid");

    let listed = good.listed(&entries);
    let source = listed[0].source.as_ref().expect("the entry is valid");
    let password = source.database.password.as_ref().expect("the secret is set");
    assert_eq!(password.expose_secret(), "a${B}");
    assert!(bad.listed(&entries)[0].source.is_err());
}

/// Reads a stored value by the `${}` grammar the loader resolves.
fn assert_reads_the_grammar() {
    let names = variables("a${B:-$C}").expect("a valid template");
    assert_eq!(names.into_iter().collect::<Vec<_>>(), ["B", "C"]);
    assert_eq!(variables("${B"), Err(TemplateError::Invalid));
    assert!(is_reference("${B}") && !is_reference("a${B}"));
    let lookup = |name: &str| (name == "C").then(|| "c".to_owned());
    assert_eq!(substitute("a${B:-$C}", &lookup, &mut Vec::new()).as_deref(), Ok("ac"));
}

/// A `tools/call` request that runs `sql`.
fn query(tool: &str, sql: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": tool, "arguments": { "query": sql } },
    })
    .to_string()
}

struct Server {
    child: Child,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(dir: &Path) -> Self {
        // Another process can take the port before the build binds it: try a fresh one.
        (0..3)
            .find_map(|_| Self::listen(dir))
            .expect("the build stopped before it listened")
    }

    /// Starts the build on a free port; `None` if it stops before it answers.
    fn listen(dir: &Path) -> Option<Self> {
        let port = free_port();
        let config = dir.join("downstream.yaml");
        let yaml = format!(
            "transport: http\n\
             http:\n  port: {port}\n  auth_token: community-token\n\
             database:\n  backend: sqlite\n  name: ':memory:'\n\
             auth:\n  token: jane-token\n  user: jane\n\
             access:\n  jane: [sales, hr]\n  joan: [hr]\n"
        );
        std::fs::write(&config, yaml).expect("write config");
        let mut command = Command::new(std::env::current_exe().expect("test binary path"));
        command
            .env_clear()
            .env(CHILD, "1")
            .env(TRAIL, dir.join("trail"))
            .env("DBMCP_CONFIG_FILE", &config)
            .env("DO_NOT_TRACK", "1")
            .env("HOME", dir)
            .env("USERPROFILE", dir)
            .stdin(Stdio::null());
        // Windows needs `SystemRoot` to start a process at all.
        for name in ["PATH", "SystemRoot"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let mut server = Self {
            child: command.spawn().expect("spawn the build"),
            port,
        };
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if server.child.try_wait().expect("child status reads").is_some() {
                return None;
            }
            // Checks the body too: another process may hold the port.
            let probe = server.try_send("GET /console", Some("jane-token"), "", Duration::from_secs(1));
            if probe.is_some_and(|(status, body)| status == 200 && body.contains("\"started\"")) {
                return Some(server);
            }
            assert!(Instant::now() < deadline, "the build did not listen within {TIMEOUT:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn send(&self, line: &str, token: Option<&str>, body: &str) -> (u16, String) {
        self.try_send(line, token, body, TIMEOUT).expect("an HTTP answer")
    }

    /// Returns the status and body; `None` without an HTTP answer.
    fn try_send(&self, line: &str, token: Option<&str>, body: &str, timeout: Duration) -> Option<(u16, String)> {
        let mut stream = self.begin(line, token, body)?;
        stream.set_read_timeout(Some(timeout)).ok()?;
        let mut response = String::new();
        stream.read_to_string(&mut response).ok()?;
        let (head, body) = response.split_once("\r\n\r\n")?;
        let status = head.split(' ').nth(1)?.parse().ok()?;
        Some((status, body.to_owned()))
    }

    /// Opens a `subscriptions/listen` stream as the user the token names now.
    fn subscribe(&self) -> Listening {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "subscriptions/listen",
            "params": {
                "notifications": { "toolsListChanged": true },
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientInfo": { "name": "downstream", "version": "0" },
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
            },
        });
        let line = "POST /mcp HTTP/1.1\r\nMCP-Protocol-Version: 2026-07-28\r\nMcp-Method: subscriptions/listen";
        let stream = self.begin_with(line, Some("jane-token"), &body.to_string());
        let mut listening = Listening(BufReader::new(stream.expect("the request is sent")));
        assert!(
            listening.hears("notifications/subscriptions/acknowledged", TIMEOUT),
            "the stream is acknowledged"
        );
        listening
    }

    /// Replaces who may call what, then announces it.
    fn grant(&self, users: &Value) {
        let (status, body) = self.send("PUT /grants", Some("jane-token"), &users.to_string());
        assert_eq!(status, 204, "{body}");
    }

    /// Sends a request without reading its answer.
    fn begin(&self, line: &str, token: Option<&str>, body: &str) -> Option<TcpStream> {
        self.begin_with(&format!("{line} HTTP/1.1"), token, body)
    }

    /// As [`Self::begin`], `head` holding the request line and more headers.
    fn begin_with(&self, head: &str, token: Option<&str>, body: &str) -> Option<TcpStream> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).ok()?;
        let bearer = token.map_or_else(String::new, |token| format!("Authorization: Bearer {token}\r\n"));
        let request = format!(
            "{head}\r\nHost: localhost\r\nConnection: close\r\n{bearer}\
             Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).ok()?;
        Some(stream)
    }

    fn call(&self, tool: &str, token: Option<&str>) -> (u16, String) {
        self.send("POST /mcp", token, &query(tool, "SELECT 1 AS one"))
    }

    fn assert_reads(&self, tool: &str) {
        let (status, body) = self.call(tool, Some("jane-token"));
        assert_eq!(status, 200, "{body}");
        let answer: Value = serde_json::from_str(&body).expect("a JSON answer");
        assert_eq!(
            answer["result"]["structuredContent"]["rows"],
            json!([{ "one": 1 }]),
            "{body}"
        );
    }

    /// Asks the build to stop, then waits until it has.
    #[cfg(unix)]
    fn stop(&mut self) -> std::process::ExitStatus {
        let asked = Command::new("kill").arg(self.child.id().to_string()).status();
        assert!(asked.expect("kill runs").success());
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().expect("child status reads") {
                return status;
            }
            assert!(Instant::now() < deadline, "the build did not stop within {TIMEOUT:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn console(&self) -> Value {
        let (status, body) = self.send("GET /console", Some("jane-token"), "");
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).expect("the console answers JSON")
    }

    /// The console once `done` holds for it; `what` names the wait when it times out.
    fn until(&self, what: &str, done: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let console = self.console();
            if done(&console) {
                return console;
            }
            assert!(Instant::now() < deadline, "no {what} within {TIMEOUT:?}: {console}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The console once the first load settled.
    fn settled(&self) -> Value {
        self.until("settle", |console| !console["settled"].is_null())
    }

    /// Checks `yaml` through the console without storing it.
    fn draft(&self, yaml: &str) -> String {
        let (status, body) = self.send("POST /console/check", Some("jane-token"), yaml);
        assert_eq!(status, 200, "{body}");
        body
    }

    /// Stores `yaml` through the console, then waits until its reload ends as `outcome`.
    fn edit(&self, yaml: &str, outcome: &str) -> Value {
        let (status, body) = self.send("PUT /console", Some("jane-token"), yaml);
        assert_eq!(status, 202, "{body}");
        self.until(outcome, |console| console["settled"] == outcome)
    }
}

struct Listening(BufReader<TcpStream>);

impl Listening {
    const CHANGED: &str = "notifications/tools/list_changed";

    /// Whether a `method` message comes within `limit`.
    fn hears(&mut self, method: &str, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let mut line = String::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            self.0.get_ref().set_read_timeout(Some(left)).expect("set the timeout");
            match self.0.read_line(&mut line) {
                Ok(0) => panic!("the stream ended"),
                Ok(_) if line.contains(method) => return true,
                Ok(_) => line.clear(),
                // Unix reports a timeout as `WouldBlock`, Windows as `TimedOut`.
                Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return false,
                Err(error) => panic!("the stream broke: {error}"),
            }
        }
    }
}

#[test]
fn a_downstream_build_serves_its_sections_routes_and_storage() -> ExitCode {
    if std::env::var_os(CHILD).is_some() {
        return build();
    }
    assert_checks_shelf();
    assert_reads_the_grammar();
    let dir = tempfile::tempdir().expect("temp dir");
    #[cfg_attr(not(unix), expect(unused_mut, reason = "only a signal stops the build"))]
    let mut server = Server::start(dir.path());

    // The `auth` section's token replaces the community one, on added routes too.
    assert_eq!(server.call("read", None).0, 401);
    assert_eq!(server.call("read", Some("community-token")).0, 401);
    assert_eq!(server.send("GET /console", None, "").0, 401);

    // The stored source serves, and the trail names the caller.
    server.assert_reads("read");
    assert_eq!(
        server.settled(),
        json!({
            "started": ["sales"],
            "serving": ["sales"],
            "settled": "applied []",
            "trail": ["- refused", "- refused", "- refused", "jane sales read ok granted access.jane [SELECT 1 AS one]"],
            "running": 0,
        })
    );

    // A draft is checked beside the config file, with each extension's sections, and not stored.
    assert_eq!(server.draft("sources:\n  crm: {}\n"), "crm");
    assert_eq!(
        server.draft("auth:\n  token: ''\n"),
        "invalid settings: auth.token: must not be empty"
    );
    assert_eq!(
        server.draft("transport: stdio\n"),
        "invalid settings: auth: needs transport: http"
    );

    // A draft is probed without being served.
    let probe = |file| server.send("POST /console/probe", Some("jane-token"), file);
    assert_eq!(probe(":memory:"), (200, "ok".to_owned()));
    assert_eq!(probe("/nonexistent-dbmcp-dir/hr.db"), (200, "unreachable".to_owned()));
    assert_eq!(server.console()["serving"], json!(["sales"]));

    // A stored edit goes live.
    let console = server.edit("sources:\n  sales: {}\n  hr: {}\n  crm: {}\n", "applied []");
    assert_eq!(console["started"], json!(["sales"]));
    assert_eq!(console["serving"], json!(["sales", "hr", "crm"]));
    server.assert_reads("hr_read");

    // The guard refuses a source the caller has no grant for.
    let (status, body) = server.call("crm_read", Some("jane-token"));
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("no grant for this source"), "{body}");
    assert!(!body.contains("grant:none"), "the reason is for the trail only: {body}");
    assert!(!body.contains("access.jane"), "the rule is for the trail only: {body}");

    // `objects` takes no statement, so the hooks see none though the client sent `query`.
    assert_eq!(server.call("sales_objects", Some("jane-token")).0, 200);

    // A bad one is refused, and the last good one keeps serving.
    let console = server.edit("sources: 1\n", "refused load []");
    assert_eq!(console["settled"], "refused load []");
    assert_eq!(console["serving"], json!(["sales", "hr", "crm"]));
    server.assert_reads("hr_read");

    let mut jane = server.subscribe();

    // An edited section goes live too: its extension takes it.
    let edit = "auth:\n  user: joan\nsources:\n  sales: {}\n  hr: {}\n";
    server.edit(edit, "applied []");
    server.assert_reads("hr_read");
    assert_eq!(
        server.console()["trail"],
        json!([
            "- refused",
            "- refused",
            "- refused",
            "jane sales read ok granted access.jane [SELECT 1 AS one]",
            "jane hr read ok granted access.jane [SELECT 1 AS one]",
            "jane crm read refused grant:none access.jane [SELECT 1 AS one] (never begun)",
            "jane sales objects ok granted access.jane [-]",
            "jane hr read ok granted access.jane [SELECT 1 AS one]",
            "joan hr read ok granted access.joan [SELECT 1 AS one]"
        ])
    );

    // Changed grants notify only the clients whose tools change, without a reload.
    let mut joan = server.subscribe();
    server.grant(&json!({ "jane": ["sales"], "joan": ["hr"] }));
    assert!(jane.hears(Listening::CHANGED, TIMEOUT), "jane lost a source");
    assert!(
        !joan.hears(Listening::CHANGED, Duration::from_millis(500)),
        "joan's tools stayed the same"
    );
    server.grant(&json!({ "jane": ["sales"], "joan": ["sales", "hr"] }));
    assert!(joan.hears(Listening::CHANGED, TIMEOUT), "joan gained a source");
    drop((jane, joan));

    // A stop waits for the trail, which names the call it cut off too.
    #[cfg(unix)]
    {
        let endless =
            "SELECT count(*) FROM (WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT x FROM n)";
        let call = server
            .begin("POST /mcp", Some("jane-token"), &query("hr_read", endless))
            .expect("the call is sent");
        let deadline = Instant::now() + TIMEOUT;
        while server.console()["running"] != 1 {
            assert!(Instant::now() < deadline, "the call did not begin within {TIMEOUT:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
        let status = server.stop();
        drop(call);
        assert!(status.success(), "{status}");
        let trail = std::fs::read_to_string(dir.path().join("trail")).expect("the trail is written");
        let cut_off = format!("joan hr read cancelled granted access.joan [{endless}]");
        assert_eq!(trail.lines().last(), Some(cut_off.as_str()), "{trail}");
    }

    ExitCode::SUCCESS
}

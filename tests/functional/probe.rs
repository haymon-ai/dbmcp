//! Spawns `dbmcp` on the HTTP transport and probes its endpoints.
//!
//! Shared by the per-backend functional tests. Requests are raw
//! HTTP/1.1 over a TCP stream, so no HTTP client dependency is needed.

use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, ChildStderr, Command};

/// Bearer token every spawned server requires on `/mcp`.
const AUTH_TOKEN: &str = "probe-test-token";

/// Returns a loopback port that nothing listens on right now.
pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("reserve free port")
        .port()
}

/// Returns a `dbmcp` command that sends no telemetry.
pub fn dbmcp() -> Command {
    let mut command = Command::new(
        std::env::var("CARGO_BIN_EXE_dbmcp")
            .expect("cargo test (1.94+) and nextest set CARGO_BIN_EXE_dbmcp at run time"),
    );
    command.env("DO_NOT_TRACK", "1");
    command
}

/// Returns a `dbmcp` command without inherited `DBMCP_*`, which would beat the settings under test.
#[allow(dead_code, reason = "used by the database-free targets only")]
pub fn dbmcp_without_env() -> Command {
    let mut command = dbmcp();
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("DBMCP_") {
            command.env_remove(name);
        }
    }
    command
}

/// Returns a `dbmcp` command for `backend` with the test user and the `app` database.
#[allow(dead_code, reason = "used by the networked backends only")]
pub fn backend_command(backend: &str, default_user: &str) -> Command {
    let mut command = dbmcp();
    command
        .env("DBMCP_DB_BACKEND", backend)
        .env(
            "DBMCP_DB_USER",
            std::env::var("DBMCP_DB_USER").unwrap_or_else(|_| default_user.into()),
        )
        .env("DBMCP_DB_NAME", "app");
    command
}

/// Asserts the job database, filled from `DBMCP_DB_*`, serves as `app` beside a `SQLite` entry `local`.
#[allow(dead_code, reason = "used by the networked backends only")]
pub async fn assert_beside_sqlite(backend: &str, default_user: &str, line: &str) {
    use rmcp::ServiceExt as _;
    use rmcp::model::CallToolRequestParams;

    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("local.db");
    std::fs::write(&file, "").expect("create database file");
    let file = file.display().to_string().replace('\'', "''");
    let config = dir.path().join("dbmcp.yaml");
    std::fs::write(
        &config,
        format!("sources:\n  app: {{}}\n  local:\n    database:\n      backend: sqlite\n      name: '{file}'\n"),
    )
    .expect("write config");
    let mut command = backend_command(backend, default_user);
    command.arg("--config-file").arg(&config);
    let transport = rmcp::transport::TokioChildProcess::new(command).expect("spawn dbmcp");
    let client = ().serve(transport).await.expect("mcp handshake");

    let instructions = client
        .peer_info()
        .and_then(|info| info.instructions.clone())
        .expect("instructions");
    assert!(instructions.contains(line), "{instructions}");
    assert!(instructions.contains("- `local`: SQLite database"), "{instructions}");
    for tool in ["app_read", "local_read"] {
        let arguments = serde_json::json!({ "query": "SELECT 1 AS one" });
        let result = client
            .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments.as_object().cloned().expect("object")))
            .await
            .expect(tool);
        assert_ne!(result.is_error, Some(true), "{tool}: {result:?}");
        let rows = &result.structured_content.expect("structured content")["rows"];
        assert_eq!(rows[0]["one"], 1, "{tool}");
    }
    client.cancel().await.expect("shutdown");
}

/// Points `command` at a closed loopback port so the database is unreachable.
#[allow(dead_code, reason = "used by the networked backends only")]
pub fn unreachable(mut command: Command) -> Command {
    command
        .env("DBMCP_DB_HOST", "127.0.0.1")
        .env("DBMCP_DB_PORT", free_port().to_string())
        .env("DBMCP_DB_CONNECTION_TIMEOUT", "1");
    command
}

/// Asserts both probes answer `200` without a token while `/mcp` demands one.
pub async fn assert_ready(command: Command) {
    let server = HttpServer::spawn(command).await;
    assert_eq!(server.get("/healthz").await, 200);
    assert_eq!(server.get("/readyz").await, 200);
    assert_eq!(server.get("/mcp").await, 401, "MCP endpoint must stay behind the token");
}

pub async fn assert_unready(command: Command) {
    let server = HttpServer::spawn(command).await;
    assert_eq!(server.get("/healthz").await, 200);
    assert_eq!(server.get("/readyz").await, 503);
}

/// A child's stderr, read line by line in the background.
pub struct Stderr {
    lines: tokio::sync::mpsc::UnboundedReceiver<String>,
    text: tokio::task::JoinHandle<String>,
}

impl Stderr {
    /// Starts reading `stderr`, echoing each line to the test's stderr.
    pub fn capture(stderr: ChildStderr) -> Self {
        let mut reader = BufReader::new(stderr).lines();
        let (sender, lines) = tokio::sync::mpsc::unbounded_channel();
        // Always drained, so a full pipe never blocks the child.
        let text = tokio::spawn(async move {
            let mut text = String::new();
            while let Some(line) = reader.next_line().await.expect("stderr reads") {
                eprintln!("{line}");
                text.push_str(&line);
                text.push('\n');
                let _ = sender.send(line);
            }
            text
        });
        Self { lines, text }
    }

    /// Waits up to 10 s for a line containing `needle`.
    #[allow(dead_code, reason = "used by the SQLite suite only")]
    pub async fn wait(&mut self, needle: &str) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(line) = self.lines.recv().await {
                if line.contains(needle) {
                    return;
                }
            }
            panic!("stderr closed before {needle}");
        })
        .await
        .unwrap_or_else(|_| panic!("no {needle} on stderr within 10s"));
    }

    /// Waits for stderr to close and returns all of it.
    #[allow(dead_code, reason = "used by the SQLite suite only")]
    pub async fn text(self) -> String {
        self.text.await.expect("stderr task")
    }
}

/// A running `dbmcp` HTTP server, killed on drop.
pub struct HttpServer {
    child: Child,
    port: u16,
    #[allow(dead_code, reason = "used by the SQLite suite only")]
    pub stderr: Stderr,
}

impl HttpServer {
    /// Starts `command` on a free loopback port and waits until it listens.
    pub async fn spawn(mut command: Command) -> Self {
        let port = free_port();
        let mut child = command
            .env("DBMCP_TRANSPORT", "http")
            .env("DBMCP_HTTP_PORT", port.to_string())
            .env("DBMCP_HTTP_AUTH_TOKEN", AUTH_TOKEN)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn dbmcp");
        let stderr = Stderr::capture(child.stderr.take().expect("stderr piped"));

        for _ in 0..100 {
            if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                return Self { child, port, stderr };
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("dbmcp did not listen on port {port} within 10s");
    }

    #[allow(dead_code, reason = "used by the SQLite suite only")]
    pub fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Opens a `POST /mcp` whose body never completes, once the server reads it.
    ///
    /// The server's `100 Continue` answer marks that the request reached
    /// the MCP service; the returned stream keeps the request open.
    #[allow(dead_code, reason = "used by the SQLite suite only")]
    pub async fn stall(&self) -> TcpStream {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.expect("connect");
        let request = format!(
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {AUTH_TOKEN}\r\n\
             Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
             Expect: 100-continue\r\nContent-Length: 1024\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.expect("write request");
        let mut answer = Vec::new();
        let mut buffer = [0; 256];
        while !String::from_utf8_lossy(&answer).contains("\r\n\r\n") {
            let read = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut buffer))
                .await
                .expect("the server answers within 10s")
                .expect("read answer");
            assert_ne!(read, 0, "the server closed the connection");
            answer.extend_from_slice(&buffer[..read]);
        }
        let answer = String::from_utf8_lossy(&answer);
        assert!(
            answer.starts_with("HTTP/1.1 100 Continue"),
            "unexpected answer: {answer}"
        );
        stream.write_all(b"{").await.expect("write partial body");
        stream
    }

    /// Sends `GET path` without credentials and returns the status code.
    pub async fn get(&self, path: &str) -> u16 {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.expect("connect");
        let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.expect("write request");
        let mut response = String::new();
        stream.read_to_string(&mut response).await.expect("read response");
        response
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or_else(|| panic!("malformed response: {response}"))
    }
}

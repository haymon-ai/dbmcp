//! Answers the stdio handshake with a startup error.
//!
//! When startup fails before a transport runs, the client still waits for
//! its handshake. [`answer`] reads its requests from stdin and answers
//! each with a JSON-RPC error carrying the [`Report`]: `server/discover`
//! with `-32601`, so a dual-era client falls back to `initialize` (Codex
//! then restarts in legacy mode and shows the message), and `initialize`
//! and every other request with `-32603`. Notifications and anything that
//! is not a request get no reply. After the `initialize` reply it stays
//! briefly, until stdin closes or [`GRACE`] passes, so a client records the
//! error before the process exits. It never runs when stdin is a terminal
//! or the transport is HTTP.
//!
//! Hand-written and synchronous on purpose: it runs after the Tokio runtime
//! is gone (an argument or load failure) as well as inside it, it is a pure
//! request → reply table that unit tests drive line by line, and it owns its
//! exit timing ([`GRACE`], [`IDLE`]), which a full MCP service does not offer.

use std::io::{BufRead as _, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dbmcp_types::Transport;
use rmcp::model::ErrorCode;
use rmcp::serde_json::{Value, json};

use crate::diagnostic::Report;
use crate::error::{Error, ErrorKind};

/// How long the process stays after the `initialize` reply.
const GRACE: Duration = Duration::from_millis(1500);

/// How long the process waits for a line before giving up.
///
/// Clients send their first request at once; a pipe nobody writes to (a
/// supervisor, `docker run -i`) should not hold a failed start for long.
const IDLE: Duration = Duration::from_secs(10);

/// The JSON-RPC method a dual-era client probes first.
const DISCOVER: &str = "server/discover";

/// The legacy handshake request.
const INITIALIZE: &str = "initialize";

/// Writes `error` to stderr, then answers the stdio handshake when it applies.
///
/// Call it once, with the error [`crate::run`] returned. An error `run`
/// already answered was written to stderr before its answer, so it is not
/// repeated. Otherwise it returns at once when stdin is a terminal, the
/// error is not a startup failure, or the transport is HTTP; else it
/// returns once stdin closes, the client is gone, or a deadline passes.
pub fn report(error: &Error) {
    if error.answered {
        return;
    }
    print(&error.kind);
    if stdin_is_terminal() || http_selected(&error.kind) {
        return;
    }
    let Some(report) = Report::early(&error.kind) else {
        return;
    };
    respond_until_done(&report.render(home().as_deref()));
}

/// Writes `error` to stderr, ignoring a failed write.
///
/// A panic here would skip the answer that follows.
pub(crate) fn print(error: &ErrorKind) {
    let _ = writeln!(std::io::stderr(), "{error}");
}

/// Answers each request with `message` until stdin closes or a deadline passes.
pub(crate) fn respond_until_done(message: &str) {
    respond_lines(&read_lines(), &mut std::io::stdout().lock(), message, GRACE, IDLE);
}

/// Answers each line from `lines` on `out` until told to stop.
///
/// It stops when the channel closes, a write fails, or a deadline passes.
/// `grace` runs from the first `initialize` reply and is never extended;
/// `idle` runs from the last line received.
fn respond_lines(lines: &mpsc::Receiver<String>, out: &mut impl Write, message: &str, grace: Duration, idle: Duration) {
    let mut last_input = Instant::now();
    let mut grace_ends: Option<Instant> = None;
    loop {
        let deadline = grace_ends.unwrap_or(last_input + idle);
        let Ok(line) = lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) else {
            return;
        };
        last_input = Instant::now();
        let Some((reply, initialize)) = respond(&line, message) else {
            continue;
        };
        if out
            .write_all(reply.as_bytes())
            .and_then(|()| out.write_all(b"\n"))
            .and_then(|()| out.flush())
            .is_err()
        {
            return;
        }
        if initialize && grace_ends.is_none() {
            grace_ends = Some(Instant::now() + grace);
        }
    }
}

/// Returns the reply to one input line, and whether the line was `initialize`.
///
/// Only requests get a reply: an object with a `method` and an `id` that is
/// a string or an integer. A float or an integer beyond 64 bits gets none,
/// since it could not be echoed exactly.
pub(crate) fn respond(line: &str, message: &str) -> Option<(String, bool)> {
    let line = line.trim_start_matches('\u{feff}').trim();
    let Ok(Value::Object(request)) = rmcp::serde_json::from_str::<Value>(line) else {
        return None;
    };
    let id = request
        .get("id")
        .filter(|id| id.is_string() || id.is_i64() || id.is_u64())?;
    let method = request.get("method").and_then(Value::as_str)?;
    let code = if method == DISCOVER {
        ErrorCode::METHOD_NOT_FOUND
    } else {
        ErrorCode::INTERNAL_ERROR
    };
    let reply = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code.0, "message": message },
    });
    Some((reply.to_string(), method == INITIALIZE))
}

/// Whether stdin is a terminal, where no client waits for a reply.
pub(crate) fn stdin_is_terminal() -> bool {
    use std::io::IsTerminal as _;
    std::io::stdin().is_terminal()
}

/// Whether the failed start selected the HTTP transport.
///
/// A load that read the env files names the transport its sources select,
/// as far as it got. Otherwise only the raw process env is known, so a
/// broken HTTP deployment exits without waiting on stdin.
fn http_selected(kind: &ErrorKind) -> bool {
    match kind {
        ErrorKind::Config(error) if error.transport.is_some() => error.transport == Some(Transport::Http),
        _ => std::env::var("DBMCP_TRANSPORT").is_ok_and(|value| value.trim().eq_ignore_ascii_case("http")),
    }
}

/// The home directory folded to `~` in the client's message.
pub(crate) fn home() -> Option<std::path::PathBuf> {
    dbmcp_config::home_dir()
}

/// Reads stdin lines on a thread, so the caller can wait with a deadline.
///
/// The channel closes at EOF or on a read error, and at once when no
/// thread can be started, so nothing is answered. A line that is not UTF-8
/// is read lossily; it cannot parse as a request anyway.
fn read_lines() -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    // A failed spawn drops the closure and its sender, closing the channel.
    let _ = std::thread::Builder::new().spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match stdin.read_until(b'\n', &mut buffer) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    if sender.send(String::from_utf8_lossy(&buffer).into_owned()).is_err() {
                        return;
                    }
                }
            }
        }
    });
    receiver
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn reply(line: &str) -> Option<(Value, bool)> {
        respond(line, "boom").map(|(json, last)| (rmcp::serde_json::from_str(&json).expect("reply is JSON"), last))
    }

    #[test]
    fn discover_gets_method_not_found_with_string_id() {
        let (reply, last) = reply(r#"{"jsonrpc":"2.0","id":"server-discover-probe-1","method":"server/discover"}"#)
            .expect("discover is answered");
        assert_eq!(reply["id"], "server-discover-probe-1");
        assert_eq!(reply["error"]["code"], -32601);
        assert_eq!(reply["error"]["message"], "boom");
        assert!(!last);
    }

    #[test]
    fn initialize_gets_internal_error_and_ends() {
        let (reply, last) =
            reply(r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{}}"#).expect("initialize is answered");
        assert_eq!(reply["id"], 0);
        assert_eq!(reply["error"]["code"], -32603);
        assert!(reply.get("result").is_none());
        assert!(reply["error"].get("data").is_none());
        assert!(last);
    }

    #[test]
    fn other_requests_echo_their_id() {
        let (reply, last) = reply(r#"{"jsonrpc":"2.0","id":"1","method":"ping"}"#).expect("ping is answered");
        assert_eq!(reply["id"], "1", "a string id stays a string");
        assert_eq!(reply["error"]["code"], -32603);
        assert!(!last);
    }

    #[test]
    fn integer_ids_are_echoed_exactly() {
        for id in ["-1", "9223372036854775807", "18446744073709551615"] {
            let line = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"initialize"}}"#);
            let (json, _) = respond(&line, "boom").expect("an integer id is answered");
            assert!(json.contains(&format!(r#""id":{id}"#)), "{json}");
        }
    }

    #[test]
    fn ids_that_cannot_be_echoed_exactly_get_no_reply() {
        for id in ["12345678901234567890123", "-0", "1.5", "1e3"] {
            let line = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"initialize"}}"#);
            assert!(respond(&line, "boom").is_none(), "{id}");
        }
    }

    #[test]
    fn non_requests_get_no_reply() {
        for line in [
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#,
            r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
            "not json",
            "",
            "\r\n",
        ] {
            assert!(reply(line).is_none(), "{line}");
        }
    }

    #[test]
    fn bom_and_crlf_are_tolerated() {
        assert!(reply("\u{feff}{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"initialize\"}\r\n").is_some());
    }

    #[test]
    fn rendered_report_reaches_the_reply_verbatim() {
        let report = Report {
            class: "invalid settings".into(),
            problems: vec!["/home/me/a.yaml:1:1: x: bad".into()],
            warnings: Vec::new(),
        };
        let message = report.render(Some(Path::new("/home/me")));
        let (json, _) = respond(r#"{"jsonrpc":"2.0","id":0,"method":"initialize"}"#, &message).expect("answered");
        let reply: Value = rmcp::serde_json::from_str(&json).expect("JSON");
        assert_eq!(reply["error"]["message"], message.as_str());
        assert!(!json.contains('\n'), "one JSON-RPC message per line");
    }

    const SHORT: Duration = Duration::from_millis(100);
    const LONG: Duration = Duration::from_secs(30);

    #[test]
    fn idle_deadline_ends_a_silent_pipe() {
        let (_sender, lines) = mpsc::channel::<String>();
        let mut out = Vec::new();
        let start = Instant::now();
        respond_lines(&lines, &mut out, "boom", LONG, SHORT);
        assert!(start.elapsed() < LONG / 2, "the idle deadline ended it");
        assert!(out.is_empty());
    }

    #[test]
    fn grace_ends_after_initialize_and_is_not_extended() {
        let (sender, lines) = mpsc::channel::<String>();
        let feeder = std::thread::spawn(move || {
            sender
                .send(r#"{"jsonrpc":"2.0","id":0,"method":"initialize"}"#.into())
                .expect("send");
            // Later requests are still answered but do not extend the grace.
            for id in 1..=20 {
                std::thread::sleep(Duration::from_millis(20));
                if sender
                    .send(format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping"}}"#))
                    .is_err()
                {
                    return;
                }
            }
        });
        let mut out = Vec::new();
        let start = Instant::now();
        respond_lines(&lines, &mut out, "boom", SHORT, LONG);
        let took = start.elapsed();
        // Loose upper bound for busy runners; the reply count proves the
        // grace was not extended (an extended one answers all 21 lines).
        assert!(took >= SHORT && took < LONG / 2, "{took:?}");
        let text = String::from_utf8(out).expect("UTF-8");
        assert!(text.lines().count() < 20, "returned before the pings ended");
        drop(lines);
        feeder.join().expect("feeder");
    }

    #[test]
    fn closed_channel_ends_at_once() {
        let (sender, lines) = mpsc::channel::<String>();
        sender
            .send(r#"{"jsonrpc":"2.0","id":0,"method":"initialize"}"#.into())
            .expect("send");
        drop(sender);
        let mut out = Vec::new();
        let start = Instant::now();
        respond_lines(&lines, &mut out, "boom", LONG, LONG);
        assert!(start.elapsed() < LONG / 2);
        assert_eq!(String::from_utf8(out).expect("UTF-8").lines().count(), 1);
    }
}

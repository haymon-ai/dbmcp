//! [`CallObserver`] and the [`CallRecord`] it sees per routed call.

use std::time::Duration;

use crate::outcome::Outcome;

/// Observes every routed tool call and client handshake of a [`Server`](crate::Server).
pub trait CallObserver: Send + Sync + 'static {
    /// Called once per tool call, inside the call before its result is
    /// returned. Must not block: queue and return. Must not panic: the
    /// call's result is lost.
    fn on_call(&self, record: &CallRecord<'_>);

    /// Called when a client finishes its handshake. Must not block or panic.
    fn on_initialized(&self) {}
}

/// Ignores every call.
impl CallObserver for () {
    fn on_call(&self, _: &CallRecord<'_>) {}
}

/// The facts of one tool call, with no result value or error message.
///
/// Value-free but for [`caller`](Self::caller), which may identify a person.
#[derive(Debug)]
#[non_exhaustive]
pub struct CallRecord<'a> {
    /// The id of the source the call was routed to.
    pub source: &'a str,
    pub tool: &'static str,
    /// The HTTP request's extensions, without its headers; empty over stdio.
    ///
    /// A layer around `/mcp` inserts who is calling as its own type.
    pub caller: &'a http::Extensions,
    pub outcome: Outcome,
    /// The request's `_meta` client name, else the peer's `initialize` one;
    /// stateless HTTP reports rmcp's own name.
    pub client: Option<&'a str>,
    /// The call's protocol revision, when real and in rmcp's known versions.
    pub protocol: Option<&'static str>,
    /// The column-rule gate the tool error names; unchecked.
    pub gate: Option<&'a str>,
    /// The chars of a successful result's text, before the envelope.
    pub chars: Option<usize>,
    /// Whether a successful result was truncated.
    pub truncated: bool,
    /// From route entry to the final result.
    pub duration: Duration,
}

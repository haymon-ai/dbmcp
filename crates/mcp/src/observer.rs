//! [`CallObserver`], the [`Call`] its `before` stage may refuse, and the
//! [`CallRecord`] it sees per routed call.

use std::pin::Pin;
use std::time::Duration;

use crate::outcome::Outcome;

/// Observes every routed tool call and client handshake of a [`Server`](crate::Server).
pub trait CallObserver: Send + Sync + 'static {
    /// Awaited before the call's arguments are read; a [`Refusal`] answers
    /// the call with its message and the tool does not run.
    ///
    /// A cancel while it is pending ends the call as cancelled. It runs while
    /// the call holds its source, so a slow one delays a remount's close.
    fn before<'a>(&'a self, call: &'a Call<'a>) -> Before<'a> {
        let _ = call;
        Box::pin(std::future::ready(Ok(())))
    }

    /// Called once per tool call, inside the call before its result is
    /// returned, whether or not `before` passed it; a call whose future is
    /// dropped unfinished is reported as cancelled. Must not block: queue and return. Must not panic: the
    /// call's result is lost.
    fn on_call(&self, record: &CallRecord<'_>);

    /// Called when a client finishes its handshake. Must not block or panic.
    fn on_initialized(&self) {}
}

/// The future [`CallObserver::before`] returns.
pub type Before<'a> = Pin<Box<dyn Future<Output = Result<(), Refusal>> + Send + 'a>>;

/// Why a [`CallObserver::before`] refused a call; its message is value-free.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Refusal(&'static str);

impl Refusal {
    /// A refusal the client reads as `message`, as written: it is not redacted.
    #[must_use]
    pub const fn new(message: &'static str) -> Self {
        Self(message)
    }

    /// The message the client reads.
    #[must_use]
    pub const fn message(self) -> &'static str {
        self.0
    }
}

/// The facts of a routed tool call before it runs, with no argument.
///
/// Value-free but for [`caller`](Self::caller), which may identify a person.
#[derive(Debug)]
#[non_exhaustive]
pub struct Call<'a> {
    /// The id of the source the call was routed to.
    pub source: &'a str,
    pub tool: &'static str,
    /// The HTTP request's extensions, where a layer around `/mcp` puts who is
    /// calling; empty over stdio.
    pub caller: &'a http::Extensions,
    /// The request's `_meta` client name, else the peer's `initialize` one;
    /// stateless HTTP reports rmcp's own name.
    pub client: Option<&'a str>,
    /// The call's protocol revision, when real and in rmcp's known versions.
    pub protocol: Option<&'static str>,
}

impl<'a> Call<'a> {
    /// A call to `tool` on `source` from `caller`, with no client or protocol.
    #[must_use]
    pub const fn new(source: &'a str, tool: &'static str, caller: &'a http::Extensions) -> Self {
        Self {
            source,
            tool,
            caller,
            client: None,
            protocol: None,
        }
    }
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
    /// The HTTP request's extensions, where a layer around `/mcp` puts who is
    /// calling; empty over stdio.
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

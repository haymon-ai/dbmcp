//! [`CallObserver`], the [`Call`] it may refuse and the [`CallRecord`] it sees.

use std::fmt;
use std::pin::Pin;
use std::time::Duration;

use uuid::Uuid;

use crate::guard::Decision;
use crate::outcome::Outcome;

/// Observes every routed tool call and client handshake of a [`Server`](crate::Server).
pub trait CallObserver: Send + Sync + 'static {
    /// Awaited after the [guards](crate::CallGuard), before the arguments are
    /// read; a [`Refusal`] answers the call and the tool does not run. A cancel
    /// ends it; a slow one delays a remount's close, as the call holds its source.
    /// Not asked when tools are listed.
    fn before<'a>(&'a self, call: &'a Call<'a>) -> Before<'a> {
        let _ = call;
        Box::pin(std::future::ready(Ok(())))
    }

    /// Called once per tool call, refused or dropped ones included, inside the
    /// call before its result is returned. Must not block: queue and return.
    /// Must not panic: the call's result is lost.
    fn on_call(&self, record: &CallRecord<'_>);

    /// Called when a client finishes its handshake. Must not block or panic.
    fn on_initialized(&self) {}
}

/// The future [`CallObserver::before`] returns.
pub type Before<'a> = Pin<Box<dyn Future<Output = Result<(), Refusal>> + Send + 'a>>;

/// Why a guard or observer refused a call; its message is value-free.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Refusal(&'static str);

impl Refusal {
    /// A refusal the client reads as `message`, not redacted.
    #[must_use]
    pub const fn new(message: &'static str) -> Self {
        Self(message)
    }

    #[must_use]
    pub const fn message(self) -> &'static str {
        self.0
    }
}

/// Tells one routed tool call apart from every other, across restarts and replicas.
///
/// Random and made by the server, not the client's JSON-RPC id, which can
/// repeat. Displays as an opaque string; do not parse it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CallId(Uuid);

impl CallId {
    pub(crate) fn random() -> Self {
        Self(Uuid::new_v4())
    }
}

impl fmt::Display for CallId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The facts of a routed tool call before it runs, with no argument.
///
/// Value-free but for [`caller`](Self::caller), which may identify a person.
#[derive(Debug)]
#[non_exhaustive]
pub struct Call<'a> {
    /// The same in every hook and in the call's [`CallRecord`]; `None` when a
    /// guard is only asked whether to list the tool.
    pub id: Option<CallId>,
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
    /// A call with no id, client or protocol.
    #[must_use]
    pub const fn new(source: &'a str, tool: &'static str, caller: &'a http::Extensions) -> Self {
        Self {
            id: None,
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
    /// The [`Call::id`] the guards and [`CallObserver::before`] saw.
    pub id: CallId,
    /// The id of the source the call was routed to.
    pub source: &'a str,
    pub tool: &'static str,
    /// The HTTP request's extensions, where a layer around `/mcp` puts who is
    /// calling; empty over stdio.
    pub caller: &'a http::Extensions,
    /// What the guards decided; `None` without guards, or when the call ended
    /// before they did.
    pub verdict: Option<Decision>,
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

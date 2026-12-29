//! [`CallObserver`], the [`Call`] it may refuse and the [`CallRecord`] it sees.

use std::collections::BTreeMap;
use std::fmt;
use std::pin::Pin;
use std::time::Duration;

use dbmcp_types::privacy::Gate;
use uuid::Uuid;

use crate::guard::Decision;
use crate::outcome::Outcome;

/// Observes every routed tool call and client handshake of a [`Server`](crate::Server).
pub trait CallObserver: Send + Sync + 'static {
    /// Awaited after the [guards](crate::CallGuard), before the arguments are
    /// parsed; a [`Refusal`] answers the call and the tool does not run. A cancel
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

/// A routed tool call's random id, unique across restarts and replicas.
///
/// Not the client's JSON-RPC id, which can repeat.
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

/// The SQL text of a tool call, as the client sent it.
///
/// It may hold values and secrets, so its `Debug` leaves the text out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Statement<'a>(&'a str);

impl<'a> Statement<'a> {
    /// Wraps `text`, as to test a guard or observer.
    #[must_use]
    pub const fn new(text: &'a str) -> Self {
        Self(text)
    }

    /// The text itself; do not log it.
    #[must_use]
    pub const fn as_str(self) -> &'a str {
        self.0
    }
}

impl fmt::Debug for Statement<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Statement(..)")
    }
}

/// What the application told about a source; never sent to a client.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// Tells the source apart, also after a rename if the application gave a lasting key.
    pub key: String,
    /// The `database.backend` value; `None` for a [broken](crate::Mount::broken) source.
    pub backend: Option<&'static str>,
    pub labels: BTreeMap<String, String>,
}

impl Facts {
    pub(crate) fn of(id: &str) -> Self {
        Self {
            key: id.to_owned(),
            ..Self::default()
        }
    }
}

/// The facts of a routed tool call before it runs.
///
/// Value-free but for [`caller`](Self::caller), which may identify a person,
/// and [`statement`](Self::statement).
#[derive(Debug)]
#[non_exhaustive]
pub struct Call<'a> {
    /// The same in every hook; `None` when a guard is asked for a listing.
    pub id: Option<CallId>,
    /// The id of the source the call was routed to.
    pub source: &'a str,
    /// The facts of the very source that answers; `None` only in a call built
    /// by hand. A guard that decides on them must then deny.
    pub facts: Option<&'a Facts>,
    pub tool: &'static str,
    /// The HTTP request's extensions, where a layer around `/mcp` puts who is
    /// calling; empty over stdio.
    pub caller: &'a http::Extensions,
    /// The request's `_meta` client name, else the peer's `initialize` one;
    /// stateless HTTP reports rmcp's own name.
    pub client: Option<&'a str>,
    /// The call's protocol revision, when real and in rmcp's known versions.
    pub protocol: Option<&'static str>,
    /// The call's `query` argument, exactly as the tool gets it; unchecked.
    ///
    /// `None` for a tool without one, when it is missing or no string, when a
    /// guard is asked for a listing, and for a [broken](crate::Mount::broken) source.
    ///
    /// Deciding on it is no security boundary: SQL can spell one effect in many
    /// ways, and reach a table through a view or function it does not name.
    pub statement: Option<Statement<'a>>,
}

impl<'a> Call<'a> {
    /// A call with no id, facts, client, protocol or statement.
    #[must_use]
    pub const fn new(source: &'a str, tool: &'static str, caller: &'a http::Extensions) -> Self {
        Self {
            id: None,
            source,
            facts: None,
            tool,
            caller,
            client: None,
            protocol: None,
            statement: None,
        }
    }
}

impl CallObserver for () {
    fn on_call(&self, _: &CallRecord<'_>) {}
}

/// The facts of one tool call, with no result value or error message.
///
/// Value-free but for [`caller`](Self::caller), which may identify a person,
/// [`statement`](Self::statement), and the rule name in
/// [`verdict`](Self::verdict), which its guard chose.
#[derive(Debug)]
#[non_exhaustive]
pub struct CallRecord<'a> {
    /// The call's [`Call::id`].
    pub id: CallId,
    /// The id of the source the call was routed to.
    pub source: &'a str,
    /// As [`Call::facts`].
    pub facts: Option<&'a Facts>,
    pub tool: &'static str,
    /// As [`Call::caller`].
    pub caller: &'a http::Extensions,
    /// What the guards decided, [`Decision::Unguarded`] without any; `None`
    /// when the call ended before they decided.
    pub verdict: Option<Decision>,
    pub outcome: Outcome,
    /// As [`Call::client`].
    pub client: Option<&'a str>,
    /// As [`Call::protocol`].
    pub protocol: Option<&'static str>,
    /// As [`Call::statement`]; set however the call ended.
    pub statement: Option<Statement<'a>>,
    /// The column-rule gate that refused the call.
    pub gate: Option<Gate>,
    /// The chars of a successful result's text, before the envelope.
    pub chars: Option<usize>,
    /// Whether a successful result was truncated.
    pub truncated: bool,
    /// From route entry to the final result.
    pub duration: Duration,
}

#[cfg(test)]
mod tests {
    use super::*;

    const SQL: &str = "SELECT 'jane@doe.com'";

    #[test]
    fn debug_output_leaves_the_statement_text_out() {
        let caller = http::Extensions::new();
        let statement = Some(Statement::new(SQL));
        let call = Call {
            statement,
            ..Call::new("sales", "read", &caller)
        };
        let record = CallRecord {
            id: CallId::random(),
            source: "sales",
            facts: None,
            tool: "read",
            caller: &caller,
            verdict: None,
            outcome: Outcome::Ok,
            client: None,
            protocol: None,
            statement,
            gate: None,
            chars: None,
            truncated: false,
            duration: Duration::ZERO,
        };

        for debug in [format!("{call:?}"), format!("{record:?}")] {
            assert!(debug.contains("statement: Some(Statement(..))"), "{debug}");
            assert!(!debug.contains("jane"), "{debug}");
        }
    }
}

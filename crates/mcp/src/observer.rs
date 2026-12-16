//! [`CallObserver`] and the value-free [`CallRecord`] it sees per routed call.

use std::sync::Arc;
use std::time::Duration;

use crate::outcome::Outcome;

/// Observes every routed tool call and client handshake of a [`Server`](crate::Server).
pub trait CallObserver: Send + Sync + 'static {
    /// Called once per tool call, inside the call before its result is
    /// returned. Must not block: queue and return. Must not panic: release
    /// builds abort, and the call's result is lost.
    fn on_call(&self, record: &CallRecord<'_>);

    /// Called when a client finishes its handshake. Must not block or panic.
    fn on_initialized(&self) {}
}

/// The facts of one tool call, with no result value or error message.
#[derive(Debug)]
#[non_exhaustive]
pub struct CallRecord<'a> {
    pub tool: &'static str,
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

/// A server's observers, passed to tool routing in each call's extensions.
#[derive(Clone, Default)]
pub(crate) struct Observers(Arc<[Arc<dyn CallObserver>]>);

impl Observers {
    pub(crate) fn with(&self, observer: impl CallObserver) -> Self {
        let mut observers = self.0.to_vec();
        observers.push(Arc::new(observer));
        Self(observers.into())
    }

    pub(crate) fn on_call(&self, record: &CallRecord<'_>) {
        for observer in self.0.iter() {
            observer.on_call(record);
        }
    }

    pub(crate) fn on_initialized(&self) {
        for observer in self.0.iter() {
            observer.on_initialized();
        }
    }
}

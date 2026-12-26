//! [`CallGuard`], which decides whether a [`Call`] may run.

use std::pin::Pin;
use std::sync::Arc;

use crate::observer::{Call, Refusal};

/// Decides whether a routed tool call may run; see [`Server::guard`](crate::Server::guard).
///
/// Asked before [`CallObserver::before`](crate::CallObserver::before) and
/// before the arguments are read. A panic refuses the call.
///
/// Also asked about every tool, concurrently, when a client lists the tools or
/// reads the instructions: a tool it does not allow, panics on or takes over
/// 10 seconds to decide is left out. No call need follow, so a guard only decides; a
/// [`CallObserver`](crate::CallObserver) records.
pub trait CallGuard: Send + Sync + 'static {
    /// Decides on `call`; a guard that cannot decide must return [`Verdict::Deny`].
    fn check<'a>(&'a self, call: &'a Call<'a>) -> Check<'a>;
}

/// The future [`CallGuard::check`] returns.
pub type Check<'a> = Pin<Box<dyn Future<Output = Verdict> + Send + 'a>>;

/// What a [`CallGuard`] makes of a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Verdict {
    /// The call may run unless another guard denies it.
    Allow,
    /// Refuses the call; the client reads the refusal's message.
    Deny(Refusal),
    /// Leaves the call to the other guards.
    NoOpinion,
}

const NOT_ALLOWED: Refusal = Refusal::new("not allowed to call this tool");

/// Asks `guards` in order until one denies; see [`Server::guard`](crate::Server::guard).
pub(crate) async fn authorize(guards: &[Arc<dyn CallGuard>], call: &Call<'_>) -> Result<(), Refusal> {
    let mut allowed = guards.is_empty();
    for guard in guards {
        match guard.check(call).await {
            Verdict::Allow => allowed = true,
            Verdict::Deny(refusal) => return Err(refusal),
            Verdict::NoOpinion => {}
        }
    }
    if allowed { Ok(()) } else { Err(NOT_ALLOWED) }
}

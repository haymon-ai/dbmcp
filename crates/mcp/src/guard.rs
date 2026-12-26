//! [`CallGuard`], which decides whether a [`Call`] may run, and its [`Verdict`].

use std::pin::Pin;
use std::sync::Arc;

use crate::observer::{Call, Refusal};

/// Decides whether a routed tool call may run; see [`Server::guard`](crate::Server::guard).
///
/// Asked for each call, on the source it will run on, before
/// [`CallObserver::before`](crate::CallObserver::before) and before the
/// arguments are read. A panic refuses the call.
pub trait CallGuard: Send + Sync + 'static {
    /// Decides on `call`; a guard that cannot decide must return [`Verdict::Deny`].
    ///
    /// A cancel ends it; a slow one delays a remount's close, as the call
    /// holds its source.
    fn check<'a>(&'a self, call: &'a Call<'a>) -> Check<'a>;
}

/// The future [`CallGuard::check`] returns.
pub type Check<'a> = Pin<Box<dyn Future<Output = Verdict> + Send + 'a>>;

/// What a [`CallGuard`] makes of a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Verdict {
    /// The call may run, unless another guard denies it.
    Allow,
    /// The call must not run, whatever other guards say; the client reads the
    /// refusal's message.
    Deny(Refusal),
    /// Leaves the call to the other guards; it is refused if none allows it.
    NoOpinion,
}

const NOT_ALLOWED: Refusal = Refusal::new("not allowed to call this tool");

/// Asks `guards` in order until one denies; refuses `call` unless one allowed it.
///
/// Without a guard every call passes.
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

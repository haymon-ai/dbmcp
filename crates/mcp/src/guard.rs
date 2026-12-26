//! [`CallGuard`], which decides whether a [`Call`] may run, and the [`Decision`] reached.

use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;

use futures_util::FutureExt as _;

use crate::observer::{Call, Refusal};
use crate::tool::PANICKED;

/// Decides whether a routed tool call may run; see [`Server::guard`](crate::Server::guard).
///
/// Asked before [`CallObserver::before`](crate::CallObserver::before) and
/// before the arguments are read. A panic refuses the call.
///
/// Also asked about every tool, concurrently, when a client lists the tools or
/// reads the instructions; one not allowed within 10 seconds is left out.
/// [`Call::id`] is `None` then. No call need follow, so record in a [`CallObserver`](crate::CallObserver).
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

/// What a server's guards decided on a call, and which one did; value-free.
///
/// `guard` is the name given to [`Server::guard`](crate::Server::guard).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Decision {
    /// No guard denied the call; `guard` is the first that allowed it.
    Allowed { guard: &'static str },
    /// `guard` denied the call; `None` when no guard had an opinion.
    Denied {
        guard: Option<&'static str>,
        refusal: Refusal,
    },
    /// `guard` panicked, which refuses the call.
    Failed { guard: &'static str },
}

impl Decision {
    /// What the client reads when the call may not run.
    pub(crate) const fn refusal(self) -> Option<Refusal> {
        match self {
            Self::Allowed { .. } => None,
            Self::Denied { refusal, .. } => Some(refusal),
            Self::Failed { .. } => Some(Refusal::new(PANICKED)),
        }
    }
}

const NOT_ALLOWED: Refusal = Refusal::new("not allowed to call this tool");

/// Asks `guards` in order until one denies or panics; `None` without guards.
pub(crate) async fn authorize(guards: &[(&'static str, Arc<dyn CallGuard>)], call: &Call<'_>) -> Option<Decision> {
    if guards.is_empty() {
        return None;
    }
    let mut allowed = None;
    for &(name, ref guard) in guards {
        match AssertUnwindSafe(async { guard.check(call).await }).catch_unwind().await {
            Ok(Verdict::Allow) => {
                allowed.get_or_insert(name);
            }
            Ok(Verdict::Deny(refusal)) => {
                return Some(Decision::Denied {
                    guard: Some(name),
                    refusal,
                });
            }
            Ok(Verdict::NoOpinion) => {}
            Err(_) => return Some(Decision::Failed { guard: name }),
        }
    }
    Some(match allowed {
        Some(guard) => Decision::Allowed { guard },
        None => Decision::Denied {
            guard: None,
            refusal: NOT_ALLOWED,
        },
    })
}

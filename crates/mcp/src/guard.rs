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
/// No call need follow, so record in a [`CallObserver`](crate::CallObserver).
pub trait CallGuard: Send + Sync + 'static {
    /// Decides on `call`; a guard that cannot decide must return [`Verdict::Deny`].
    fn check<'a>(&'a self, call: &'a Call<'a>) -> Check<'a>;
}

/// The future [`CallGuard::check`] returns.
pub type Check<'a> = Pin<Box<dyn Future<Output = Verdict> + Send + 'a>>;

/// What a [`CallGuard`] makes of a call.
///
/// ```
/// use dbmcp_mcp::{Refusal, Verdict};
///
/// let _ = Verdict::allow().because("role-granted");
/// let _ = Verdict::deny(Refusal::new("not granted")).because("no-role");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Verdict {
    /// The call may run unless another guard denies it; see [`Verdict::allow`].
    #[non_exhaustive]
    Allow { reason: Option<&'static str> },
    /// Refuses the call; see [`Verdict::deny`].
    #[non_exhaustive]
    Deny {
        refusal: Refusal,
        reason: Option<&'static str>,
    },
    /// Leaves the call to the other guards.
    NoOpinion,
}

impl Verdict {
    /// Lets the call run unless another guard denies it.
    pub const fn allow() -> Self {
        Self::Allow { reason: None }
    }

    /// Refuses the call; the client reads the refusal's message.
    pub const fn deny(refusal: Refusal) -> Self {
        Self::Deny { refusal, reason: None }
    }

    /// Says why with a value-free code, such as the rule that decided;
    /// [`NoOpinion`](Self::NoOpinion) keeps none.
    ///
    /// Reaches every observer in [`CallRecord::verdict`](crate::CallRecord::verdict),
    /// never the client. A `&'static str`, like [`Refusal`], so it carries no
    /// value of the call: a guard that wants more logs it to its own sink.
    pub const fn because(self, why: &'static str) -> Self {
        match self {
            Self::Allow { .. } => Self::Allow { reason: Some(why) },
            Self::Deny { refusal, .. } => Self::Deny {
                refusal,
                reason: Some(why),
            },
            Self::NoOpinion => Self::NoOpinion,
        }
    }
}

/// What a server's guards decided on a call, and which one did; value-free.
///
/// `guard` is the name given to [`Server::guard`](crate::Server::guard), and
/// `reason` the code that guard gave to [`Verdict::because`], never sent to the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Decision {
    /// No guard denied the call; `guard` is the first that allowed it.
    #[non_exhaustive]
    Allowed {
        guard: &'static str,
        reason: Option<&'static str>,
    },
    /// `guard` denied the call; `None` when no guard had an opinion.
    #[non_exhaustive]
    Denied {
        guard: Option<&'static str>,
        refusal: Refusal,
        reason: Option<&'static str>,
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
            Ok(Verdict::Allow { reason }) => {
                allowed.get_or_insert(Decision::Allowed { guard: name, reason });
            }
            Ok(Verdict::Deny { refusal, reason }) => {
                return Some(Decision::Denied {
                    guard: Some(name),
                    refusal,
                    reason,
                });
            }
            Ok(Verdict::NoOpinion) => {}
            Err(_) => return Some(Decision::Failed { guard: name }),
        }
    }
    Some(allowed.unwrap_or(Decision::Denied {
        guard: None,
        refusal: NOT_ALLOWED,
        reason: None,
    }))
}

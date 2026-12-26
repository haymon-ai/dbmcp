//! [`CallGuard`], which decides whether a [`Call`] may run, and the [`Decision`] reached.

use std::borrow::Cow;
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
/// let role = "analyst";
/// let _ = Verdict::allow().because(format!("role:{role}"));
/// let _ = Verdict::deny(Refusal::new("not granted")).because("no role grants it");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Verdict {
    /// The call may run unless another guard denies it; see [`Verdict::allow`].
    #[non_exhaustive]
    Allow { reason: Option<Cow<'static, str>> },
    /// Refuses the call; see [`Verdict::deny`].
    #[non_exhaustive]
    Deny {
        refusal: Refusal,
        reason: Option<Cow<'static, str>>,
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

    /// Says why, such as the role that decided; [`NoOpinion`](Self::NoOpinion) keeps none.
    ///
    /// Reaches observers in [`CallRecord::verdict`](crate::CallRecord::verdict),
    /// never the client. Passed on as is, so leave out secrets and query values.
    pub fn because(mut self, why: impl Into<Cow<'static, str>>) -> Self {
        if let Self::Allow { reason } | Self::Deny { reason, .. } = &mut self {
            *reason = Some(why.into());
        }
        self
    }
}

/// What a server's guards decided on a call, and which one did.
///
/// `guard` is the name given to [`Server::guard`](crate::Server::guard).
/// `reason` is what that guard gave to [`Verdict::because`], unchecked and
/// never sent to the client; the rest is value-free.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Decision {
    /// No guard denied the call; `guard` is the first that allowed it.
    #[non_exhaustive]
    Allowed {
        guard: &'static str,
        reason: Option<Cow<'static, str>>,
    },
    /// `guard` denied the call; `None` when no guard had an opinion.
    #[non_exhaustive]
    Denied {
        guard: Option<&'static str>,
        refusal: Refusal,
        reason: Option<Cow<'static, str>>,
    },
    /// `guard` panicked, which refuses the call.
    Failed { guard: &'static str },
}

impl Decision {
    /// What the client reads when the call may not run.
    pub(crate) const fn refusal(&self) -> Option<Refusal> {
        match self {
            Self::Allowed { .. } => None,
            Self::Denied { refusal, .. } => Some(*refusal),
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

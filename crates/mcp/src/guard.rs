//! [`CallGuard`], which decides whether a [`Call`] may run, and the [`Decision`] reached.

use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt as _;
use futures_util::future::join_all;
use tokio::time::Instant;

use crate::observer::{Call, Refusal};
use crate::pipe::PANICKED;

/// Decides whether a routed tool call may run; see [`Server::guard`](crate::Server::guard).
///
/// Asked before [`CallObserver::before`](crate::CallObserver::before) and
/// before the arguments are parsed. A panic refuses the call, as does no
/// decision from all guards together within 10 seconds.
///
/// Also asked about every tool, concurrently, when a client lists the tools or
/// reads the instructions; one not allowed is left out.
/// No call need follow, so record in a [`CallObserver`](crate::CallObserver).
pub trait CallGuard: Send + Sync + 'static {
    /// Decides on `call`; a guard that cannot decide must return [`Verdict::Deny`].
    ///
    /// Deciding on the SQL text is no security boundary; see [`Call::statement`].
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
    /// No guard was added; the call may run.
    Unguarded,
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
    /// `guard` had not decided when the time ran out, which refuses the call.
    TimedOut { guard: &'static str },
}

impl Decision {
    /// What the client reads when the call may not run.
    pub(crate) const fn refusal(self) -> Option<Refusal> {
        match self {
            Self::Unguarded | Self::Allowed { .. } => None,
            Self::Denied { refusal, .. } => Some(refusal),
            Self::Failed { .. } => Some(Refusal::new(PANICKED)),
            Self::TimedOut { .. } => Some(TIMED_OUT),
        }
    }
}

/// The server's guards, in the order added.
#[derive(Clone, Default)]
pub(crate) struct Guards(Arc<[(&'static str, Arc<dyn CallGuard>)]>);

impl Guards {
    pub(crate) fn with(&self, name: &'static str, guard: impl CallGuard) -> Self {
        let added: Arc<dyn CallGuard> = Arc::new(guard);
        Self(self.0.iter().cloned().chain([(name, added)]).collect())
    }

    /// Asks the guards in order until one denies, panics or [`TIMEOUT`] runs out.
    pub(crate) async fn decide(&self, call: &Call<'_>) -> Decision {
        if self.0.is_empty() {
            return Decision::Unguarded;
        }
        let deadline = Instant::now() + TIMEOUT;
        let mut allowed = None;
        for &(name, ref guard) in self.0.iter() {
            let checked = AssertUnwindSafe(async { guard.check(call).await }).catch_unwind();
            let Ok(checked) = tokio::time::timeout_at(deadline, checked).await else {
                return Decision::TimedOut { guard: name };
            };
            match checked {
                Ok(Verdict::Allow { reason }) => {
                    allowed.get_or_insert(Decision::Allowed { guard: name, reason });
                }
                Ok(Verdict::Deny { refusal, reason }) => {
                    return Decision::Denied {
                        guard: Some(name),
                        refusal,
                        reason,
                    };
                }
                Ok(Verdict::NoOpinion) => {}
                Err(_) => return Decision::Failed { guard: name },
            }
        }
        allowed.unwrap_or(Decision::Denied {
            guard: None,
            refusal: NOT_ALLOWED,
            reason: None,
        })
    }

    /// The items of `offered` whose call may run, in order, asked concurrently.
    pub(crate) async fn visible<'c, T>(&self, offered: impl IntoIterator<Item = (Call<'c>, T)>) -> Vec<T> {
        let asked = offered
            .into_iter()
            .map(|(call, item)| async move { self.decide(&call).await.refusal().is_none().then_some(item) });
        join_all(asked).await.into_iter().flatten().collect()
    }
}

/// How long the guards together may take to decide on one call or listed tool.
///
/// Bounded because rmcp reads no cancel or EOF from stdio during `initialize`.
const TIMEOUT: Duration = Duration::from_secs(10);

const NOT_ALLOWED: Refusal = Refusal::new("not allowed to call this tool");
const TIMED_OUT: Refusal = Refusal::new("not decided in time");

#[cfg(test)]
mod tests {
    use super::*;

    /// Guard allowing every tool but `slow`, on which it never answers.
    struct Slow;

    impl CallGuard for Slow {
        fn check<'a>(&'a self, call: &'a Call<'a>) -> Check<'a> {
            match call.tool {
                "slow" => Box::pin(std::future::pending()),
                _ => Box::pin(std::future::ready(Verdict::allow())),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_tool_not_decided_in_time_does_not_hide_the_others() {
        let caller = http::Extensions::new();
        let guards = Guards::default().with("slow", Slow);
        let offered = ["slow", "read"].map(|tool| (Call::new("sales", tool, &caller), tool));

        assert_eq!(guards.visible(offered).await, ["read"]);
    }
}

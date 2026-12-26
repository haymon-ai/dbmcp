//! [`CallGuard`], which decides whether a [`Call`] may run, and the [`Decision`] reached.
//!
//! [`Guards`] owns "who may call what": the server's guards in order, how
//! their verdicts combine, the default without any, panic containment and
//! the time they may take. The call path asks [`Guards::decide`] for a
//! definite [`Decision`], and the tool listing and instructions ask
//! [`Guards::visible`], which keeps what the same decision allows.

use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use futures_util::FutureExt as _;
use futures_util::future::join_all;
use tokio_util::sync::CancellationToken;

use crate::observer::{Call, Refusal};
use crate::pipe::PANICKED;

/// Decides whether a routed tool call may run; see [`Server::guard`](crate::Server::guard).
///
/// Asked before [`CallObserver::before`](crate::CallObserver::before) and
/// before the arguments are read. A panic refuses the call, and so does the
/// guards not deciding within 10 seconds together.
///
/// Also asked about every tool, concurrently, when a client lists the tools or
/// reads the instructions; one not allowed in that time is left out.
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
    /// No guard was added, so every call may run.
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
    /// `guard` was still deciding when the guards' time ran out, which refuses the call.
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

/// The server's guards, in the order added, asked as one.
#[derive(Clone, Default)]
pub(crate) struct Guards(Arc<[(&'static str, Arc<dyn CallGuard>)]>);

impl Guards {
    /// These guards, then `guard` under `name`.
    pub(crate) fn with(&self, name: &'static str, guard: impl CallGuard) -> Self {
        let added: Arc<dyn CallGuard> = Arc::new(guard);
        Self(self.0.iter().cloned().chain([(name, added)]).collect())
    }

    /// May `call` run, and why; [`Decision::refusal`] says what the client reads if not.
    ///
    /// Without guards every call may run. With any, the guards are asked in
    /// order until one denies, panics or [`TIMEOUT`] runs out; the call runs
    /// only if one allowed it.
    pub(crate) async fn decide(&self, call: &Call<'_>) -> Decision {
        authorize(&self.0, call).await
    }

    /// The items of `offered` whose call may run, in order, the calls asked
    /// concurrently; `None` once `cancel` fires.
    pub(crate) async fn visible<'c, T>(
        &self,
        offered: impl IntoIterator<Item = (Call<'c>, T)>,
        cancel: &CancellationToken,
    ) -> Option<Vec<T>> {
        let asked = join_all(
            offered
                .into_iter()
                .map(|(call, item)| async move { self.decide(&call).await.refusal().is_none().then_some(item) }),
        );
        let visible = cancel.run_until_cancelled(asked).await?;
        Some(visible.into_iter().flatten().collect())
    }
}

/// How long the guards together may take to decide on one call or listed tool.
///
/// Bounded so a hung guard fails closed, and because rmcp reads no cancel or
/// EOF from stdio during `initialize`.
const TIMEOUT: Duration = Duration::from_secs(10);

const NOT_ALLOWED: Refusal = Refusal::new("not allowed to call this tool");

/// What the client reads when the guards did not decide in time.
const TIMED_OUT: Refusal = Refusal::new("not decided in time");

/// Asks `guards` in order until one denies, panics or [`TIMEOUT`] runs out.
async fn authorize(guards: &[(&'static str, Arc<dyn CallGuard>)], call: &Call<'_>) -> Decision {
    if guards.is_empty() {
        return Decision::Unguarded;
    }
    let deadline = Instant::now() + TIMEOUT;
    let mut allowed = None;
    for &(name, ref guard) in guards {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn without_guards_every_call_may_run_as_unguarded() {
        let caller = http::Extensions::new();

        let decision = Guards::default().decide(&Call::new("sales", "read", &caller)).await;

        assert_eq!(decision, Decision::Unguarded);
        assert_eq!(decision.refusal(), None);
    }

    /// Guard with a fixed verdict.
    struct Fixed(Verdict);

    impl CallGuard for Fixed {
        fn check<'a>(&'a self, _: &'a Call<'a>) -> Check<'a> {
            Box::pin(std::future::ready(self.0))
        }
    }

    const NO_ROLE: Refusal = Refusal::new("no role grants it");

    #[tokio::test]
    async fn a_denial_overrides_an_earlier_allow() {
        let caller = http::Extensions::new();
        let guards = Guards::default()
            .with("roles", Fixed(Verdict::allow()))
            .with("audit", Fixed(Verdict::deny(NO_ROLE).because("frozen")));

        let decision = guards.decide(&Call::new("sales", "write", &caller)).await;

        assert_eq!(
            decision,
            Decision::Denied {
                guard: Some("audit"),
                refusal: NO_ROLE,
                reason: Some("frozen"),
            }
        );
        assert_eq!(decision.refusal(), Some(NO_ROLE));
    }

    /// Guard allowing tool `read` only; panics on tool `boom`, never answers on `slow`.
    struct ReadOnly;

    impl CallGuard for ReadOnly {
        fn check<'a>(&'a self, call: &'a Call<'a>) -> Check<'a> {
            assert_ne!(call.tool, "boom");
            match call.tool {
                "read" => Box::pin(std::future::ready(Verdict::allow())),
                "slow" => Box::pin(std::future::pending()),
                _ => Box::pin(std::future::ready(Verdict::deny(NO_ROLE))),
            }
        }
    }

    /// Asks `guards` which of `tools` on source `sales` an anonymous caller sees.
    async fn listed(guards: &Guards, tools: &[&'static str], cancel: &CancellationToken) -> Option<Vec<&'static str>> {
        let caller = http::Extensions::new();
        let offered = tools.iter().map(|&tool| (Call::new("sales", tool, &caller), tool));
        guards.visible(offered, cancel).await
    }

    #[tokio::test]
    async fn a_listing_shows_only_the_tools_the_guards_allow() {
        let guards = Guards::default().with("read-only", ReadOnly);

        let listed = listed(&guards, &["read", "write", "boom"], &CancellationToken::new()).await;

        assert_eq!(listed, Some(vec!["read"]));
    }

    #[tokio::test(start_paused = true)]
    async fn a_guard_that_does_not_answer_in_time_hides_the_tool() {
        let guards = Guards::default().with("read-only", ReadOnly);

        let listed = listed(&guards, &["slow", "read"], &CancellationToken::new()).await;

        assert_eq!(listed, Some(vec!["read"]));
    }

    #[tokio::test(start_paused = true)]
    async fn a_guard_that_does_not_answer_in_time_refuses_the_call() {
        let caller = http::Extensions::new();
        let guards = Guards::default()
            .with("roles", Fixed(Verdict::allow()))
            .with("read-only", ReadOnly);

        let decision = guards.decide(&Call::new("sales", "slow", &caller)).await;

        assert_eq!(decision, Decision::TimedOut { guard: "read-only" });
        assert_eq!(decision.refusal(), Some(TIMED_OUT));
    }
}

//! [`CallGuard`], which decides whether a [`Call`] may run, and the [`Decision`] reached.
//!
//! A listing asks each guard in order about every tool still open, as a call
//! asks it about one: the first denial decides, and all guards together share
//! one [`GUARD_TIMEOUT`] per listing.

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
/// decision from all guards together within [`GUARD_TIMEOUT`].
///
/// Also asked about every tool when a client lists the tools or reads the
/// instructions; one not allowed is left out. Through [`CallGuard::scope`]
/// once per listing, else through [`CallGuard::check`] per tool, concurrently.
/// No call need follow, so record in a [`CallObserver`](crate::CallObserver).
pub trait CallGuard: Send + Sync + 'static {
    /// Decides on `call`; a guard that cannot decide must return [`Verdict::Deny`].
    ///
    /// Deciding on the SQL text is no security boundary; see [`Call::statement`].
    fn check<'a>(&'a self, call: &'a Call<'a>) -> Check<'a>;

    /// Reads once what decides on a listing for its caller; `None` asks `check` per tool.
    ///
    /// Asked when a client lists the tools or reads the instructions, never for
    /// a tool call: its [`Decide`] must decide as `check` would on a call with
    /// no id or statement. A guard that reads its rules from a store reads them
    /// here once, not once per tool. A panic, or no [`Decide`] within
    /// [`GUARD_TIMEOUT`], leaves out every tool still open.
    fn scope<'a>(&'a self, _: &'a Scope<'a>) -> Option<Scoped<'a>> {
        None
    }
}

/// The future [`CallGuard::check`] returns.
pub type Check<'a> = Pin<Box<dyn Future<Output = Verdict> + Send + 'a>>;

/// The future [`CallGuard::scope`] returns.
pub type Scoped<'a> = Pin<Box<dyn Future<Output = Box<dyn Decide + 'a>> + Send + 'a>>;

/// Decides on each listed tool for the caller a [`CallGuard::scope`] read.
pub trait Decide: Send {
    /// Decides on `call` at once; a panic leaves out only this tool.
    fn check(&self, call: &Call<'_>) -> Verdict;
}

/// Who asks for a listing: what every [`Call`] in it shares.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Scope<'a> {
    /// As [`Call::caller`].
    pub caller: &'a http::Extensions,
    /// As [`Call::client`].
    pub client: Option<&'a str>,
    /// As [`Call::protocol`].
    pub protocol: Option<&'static str>,
}

impl<'a> Scope<'a> {
    /// A scope with no client or protocol.
    #[must_use]
    pub const fn new(caller: &'a http::Extensions) -> Self {
        Self {
            caller,
            client: None,
            protocol: None,
        }
    }
}

/// What a [`CallGuard`] makes of a call.
///
/// ```
/// use dbmcp_mcp::{Refusal, Verdict};
///
/// let _ = Verdict::allow().because("role-granted");
/// let _ = Verdict::deny(Refusal::new("not granted")).because("role-denies").by_rule("intern");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Verdict {
    /// The call may run unless another guard denies it; see [`Verdict::allow`].
    #[non_exhaustive]
    Allow {
        reason: Option<&'static str>,
        rule: Option<Arc<str>>,
    },
    /// Refuses the call; see [`Verdict::deny`].
    #[non_exhaustive]
    Deny {
        refusal: Refusal,
        reason: Option<&'static str>,
        rule: Option<Arc<str>>,
        hidden: bool,
    },
    /// Leaves the call to the other guards.
    NoOpinion,
}

impl Verdict {
    /// Lets the call run unless another guard denies it.
    pub const fn allow() -> Self {
        Self::Allow {
            reason: None,
            rule: None,
        }
    }

    /// Refuses the call; the client reads the refusal's message.
    pub const fn deny(refusal: Refusal) -> Self {
        Self::Deny {
            refusal,
            reason: None,
            rule: None,
            hidden: false,
        }
    }

    /// Refuses the call with an unknown tool's answer; observers still see the refusal.
    ///
    /// Return it, not [`NoOpinion`](Self::NoOpinion), for each tool to hide, and
    /// add the guard first: the first denial decides. A panic, a timeout or a call
    /// no guard allows is refused openly. An unknown tool is answered without
    /// asking the guards, so the time taken can still differ.
    pub const fn hide() -> Self {
        Self::Deny {
            refusal: Refusal::new(NOT_FOUND),
            reason: None,
            rule: None,
            hidden: true,
        }
    }

    /// Says why with a value-free code, such as the kind of rule that decided;
    /// [`NoOpinion`](Self::NoOpinion) keeps none.
    ///
    /// Reaches every observer in [`CallRecord::verdict`](crate::CallRecord::verdict),
    /// never the client. A `&'static str`, like [`Refusal`], so it carries no
    /// value of the call: [`by_rule`](Self::by_rule) names a rule known only at
    /// runtime, and a guard that wants more logs it to its own sink.
    pub const fn because(mut self, why: &'static str) -> Self {
        if let Self::Allow { reason, .. } | Self::Deny { reason, .. } = &mut self {
            *reason = Some(why);
        }
        self
    }

    /// Names the rule that decided, such as a role from the guard's config;
    /// [`NoOpinion`](Self::NoOpinion) keeps none.
    ///
    /// The name must come from the guard's own rules, never from the call:
    /// nothing checks it. Reaches every observer in
    /// [`CallRecord::verdict`](crate::CallRecord::verdict), never the client;
    /// dbmcp itself neither logs nor counts it.
    pub fn by_rule(mut self, name: impl Into<Arc<str>>) -> Self {
        if let Self::Allow { rule, .. } | Self::Deny { rule, .. } = &mut self {
            *rule = Some(name.into());
        }
        self
    }
}

/// What a server's guards decided on a call, and which one did.
///
/// `guard` is the name given to [`Server::guard`](crate::Server::guard),
/// `reason` the code that guard gave to [`Verdict::because`], and `rule` the
/// name it gave to [`Verdict::by_rule`]; neither is sent to the client.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Decision {
    /// No guard was added; the call may run.
    Unguarded,
    /// No guard denied the call; `guard` is the first that allowed it.
    #[non_exhaustive]
    Allowed {
        guard: &'static str,
        reason: Option<&'static str>,
        rule: Option<Arc<str>>,
    },
    /// `guard` denied the call; `None` when no guard had an opinion.
    #[non_exhaustive]
    Denied {
        guard: Option<&'static str>,
        refusal: Refusal,
        reason: Option<&'static str>,
        rule: Option<Arc<str>>,
        /// Set by [`Verdict::hide`]: the client read that the tool does not exist.
        hidden: bool,
    },
    /// `guard` panicked, which refuses the call.
    Failed { guard: &'static str },
    /// `guard` had not decided when the time ran out, which refuses the call.
    TimedOut { guard: &'static str },
}

impl Decision {
    pub(crate) const fn hidden(&self) -> bool {
        matches!(self, Self::Denied { hidden: true, .. })
    }

    /// What the client reads when the call may not run.
    pub(crate) const fn refusal(&self) -> Option<Refusal> {
        match self {
            Self::Unguarded | Self::Allowed { .. } => None,
            Self::Denied { refusal, .. } => Some(*refusal),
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

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Asks the guards in order until one denies, panics or [`GUARD_TIMEOUT`] runs out.
    pub(crate) async fn decide(&self, call: &Call<'_>) -> Decision {
        if self.is_empty() {
            return Decision::Unguarded;
        }
        let deadline = Instant::now() + GUARD_TIMEOUT;
        let mut allowed = None;
        for &(name, ref guard) in self.0.iter() {
            let checked = AssertUnwindSafe(async { guard.check(call).await }).catch_unwind();
            let Ok(checked) = tokio::time::timeout_at(deadline, checked).await else {
                return Decision::TimedOut { guard: name };
            };
            match checked {
                Ok(Verdict::Allow { reason, rule }) => {
                    allowed.get_or_insert(Decision::Allowed {
                        guard: name,
                        reason,
                        rule,
                    });
                }
                Ok(Verdict::Deny {
                    refusal,
                    reason,
                    rule,
                    hidden,
                }) => {
                    return Decision::Denied {
                        guard: Some(name),
                        refusal,
                        reason,
                        rule,
                        hidden,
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
            rule: None,
            hidden: false,
        })
    }

    /// The items of `offered` whose call may run, in order; `scope` is who asks.
    pub(crate) async fn visible<'c, T>(
        &self,
        scope: &Scope<'_>,
        offered: impl IntoIterator<Item = (Call<'c>, T)>,
    ) -> Vec<T> {
        let (calls, items): (Vec<Call<'c>>, Vec<T>) = offered.into_iter().unzip();
        if self.is_empty() {
            return items;
        }
        let deadline = Instant::now() + GUARD_TIMEOUT;
        let mut standings = vec![Standing::Open; calls.len()];
        for (_, guard) in self.0.iter() {
            let open: Vec<usize> = (0..calls.len())
                .filter(|&at| standings[at] != Standing::Refused)
                .collect();
            if open.is_empty() {
                break;
            }
            let verdicts = match std::panic::catch_unwind(AssertUnwindSafe(|| guard.scope(scope))) {
                Ok(Some(scoped)) => {
                    let decider = tokio::time::timeout_at(deadline, AssertUnwindSafe(scoped).catch_unwind()).await;
                    match decider {
                        Ok(Ok(decider)) => open
                            .iter()
                            .map(|&at| std::panic::catch_unwind(AssertUnwindSafe(|| decider.check(&calls[at]))).ok())
                            .collect(),
                        Ok(Err(_)) | Err(_) => vec![None; open.len()],
                    }
                }
                Ok(None) => {
                    let asked = open.iter().map(|&at| {
                        let call = &calls[at];
                        let checked = AssertUnwindSafe(async move { guard.check(call).await }).catch_unwind();
                        async move { tokio::time::timeout_at(deadline, checked).await.ok()?.ok() }
                    });
                    join_all(asked).await
                }
                Err(_) => vec![None; open.len()],
            };
            for (at, verdict) in open.into_iter().zip(verdicts) {
                standings[at] = standings[at].after(verdict);
            }
        }
        let allowed = standings.into_iter().map(|standing| standing == Standing::Allowed);
        items
            .into_iter()
            .zip(allowed)
            .filter_map(|(item, allowed)| allowed.then_some(item))
            .collect()
    }
}

/// Where a listed tool stands after the guards asked so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    Open,
    Allowed,
    Refused,
}

impl Standing {
    /// `None` when the guard panicked or ran out of time, which refuses as on a call.
    fn after(self, verdict: Option<Verdict>) -> Self {
        match (self, verdict) {
            (Self::Refused, _) | (_, None | Some(Verdict::Deny { .. })) => Self::Refused,
            (_, Some(Verdict::Allow { .. })) => Self::Allowed,
            (standing, Some(Verdict::NoOpinion)) => standing,
        }
    }
}

/// How long all [`CallGuard`]s together may take to decide on one call or one listing.
///
/// A guard asked later gets what the earlier ones left. Bounded because rmcp
/// reads no cancel or EOF from stdio during `initialize`.
pub const GUARD_TIMEOUT: Duration = Duration::from_secs(10);

/// Shared with [`Verdict::hide`], so a hidden tool reads as an unknown one.
pub(crate) const NOT_FOUND: &str = "tool not found";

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
        let scope = Scope::new(&caller);
        let guards = Guards::default().with("slow", Slow);
        let offered = ["slow", "read"].map(|tool| (Call::new("sales", tool, &caller), tool));

        assert_eq!(guards.visible(&scope, offered).await, ["read"]);
    }

    struct Takes(Duration);

    impl CallGuard for Takes {
        fn check<'a>(&'a self, _: &'a Call<'a>) -> Check<'a> {
            Box::pin(async move {
                tokio::time::sleep(self.0).await;
                Verdict::allow()
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_guards_have_exactly_guard_timeout_to_decide() {
        let caller = http::Extensions::new();
        let call = Call::new("sales", "read", &caller);
        let margin = Duration::from_millis(1);

        let inside = Guards::default().with(
            "inside",
            Takes(GUARD_TIMEOUT.checked_sub(margin).expect("the limit exceeds the margin")),
        );
        let outside = Guards::default().with("outside", Takes(GUARD_TIMEOUT + margin));

        assert!(matches!(inside.decide(&call).await, Decision::Allowed { .. }));
        assert!(matches!(
            outside.decide(&call).await,
            Decision::TimedOut { guard: "outside" }
        ));
    }

    /// Guard reading its rules once per caller: it allows `read` and denies the rest.
    #[derive(Default)]
    struct Once(std::sync::atomic::AtomicUsize);

    struct ReadOnly;

    impl Decide for ReadOnly {
        fn check(&self, call: &Call<'_>) -> Verdict {
            match call.tool {
                "read" => Verdict::allow(),
                "panics" => panic!("cannot decide"),
                _ => Verdict::deny(Refusal::new("not granted")),
            }
        }
    }

    impl CallGuard for Once {
        fn check<'a>(&'a self, _: &'a Call<'a>) -> Check<'a> {
            panic!("a listing asks the scope, not each tool");
        }

        fn scope<'a>(&'a self, _: &'a Scope<'a>) -> Option<Scoped<'a>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(Box::pin(std::future::ready(Box::new(ReadOnly) as Box<dyn Decide>)))
        }
    }

    fn offered<'c>(caller: &'c http::Extensions, tools: &[&'static str]) -> Vec<(Call<'c>, &'static str)> {
        tools
            .iter()
            .map(|&tool| (Call::new("sales", tool, caller), tool))
            .collect()
    }

    #[tokio::test]
    async fn a_scoped_guard_is_asked_once_per_listing() {
        let caller = http::Extensions::new();
        let scope = Scope::new(&caller);
        let once = Arc::new(Once::default());
        let guards = Guards::default().with("once", Shared(Arc::clone(&once)));

        let visible = guards.visible(&scope, offered(&caller, &["write", "read", "explain"]));

        assert_eq!(visible.await, ["read"]);
        assert_eq!(once.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_decider_that_panics_hides_only_its_tool() {
        let caller = http::Extensions::new();
        let scope = Scope::new(&caller);
        let guards = Guards::default().with("once", Once::default());

        let visible = guards.visible(&scope, offered(&caller, &["panics", "read"]));

        assert_eq!(visible.await, ["read"]);
    }

    #[tokio::test]
    async fn scoped_and_unscoped_guards_decide_as_on_a_call() {
        let caller = http::Extensions::new();
        let scope = Scope::new(&caller);
        let guards = Guards::default().with("once", Once::default()).with("slow", Slow);

        let visible = guards.visible(&scope, offered(&caller, &["slow", "read", "write"]));

        assert_eq!(visible.await, ["read"]);
    }

    /// Guard whose scope panics before it returns, panics later, or never ends.
    enum Broken {
        Panics,
        PanicsLater,
        Never,
    }

    impl CallGuard for Broken {
        fn check<'a>(&'a self, _: &'a Call<'a>) -> Check<'a> {
            Box::pin(std::future::ready(Verdict::allow()))
        }

        fn scope<'a>(&'a self, _: &'a Scope<'a>) -> Option<Scoped<'a>> {
            match self {
                Self::Panics => panic!("no store"),
                Self::PanicsLater => Some(Box::pin(async { panic!("no store") })),
                Self::Never => Some(Box::pin(std::future::pending())),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_scope_that_fails_or_takes_too_long_hides_every_tool() {
        let caller = http::Extensions::new();
        let scope = Scope::new(&caller);

        for broken in [Broken::Panics, Broken::PanicsLater, Broken::Never] {
            let guards = Guards::default()
                .with("broken", broken)
                .with("open", Takes(Duration::ZERO));

            let visible = guards.visible(&scope, offered(&caller, &["read", "write"]));

            assert_eq!(visible.await, Vec::<&str>::new());
        }
    }

    /// Forwards to a shared guard, as a server-wide wrapper would.
    struct Shared(Arc<Once>);

    impl CallGuard for Shared {
        fn check<'a>(&'a self, call: &'a Call<'a>) -> Check<'a> {
            self.0.check(call)
        }

        fn scope<'a>(&'a self, scope: &'a Scope<'a>) -> Option<Scoped<'a>> {
            self.0.scope(scope)
        }
    }
}

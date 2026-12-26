//! [`Phase`] and [`Status`]: the lifecycle as the outside sees it.
//!
//! These values are value-free: they may reach logs, probe bodies and extensions.

use tokio::sync::watch;
use tokio::time::Instant;
use tracing::info;

/// Where the process is in its lifecycle.
///
/// More values may come in a minor release: treat one you do not know as not serving.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Loading the config, initialising the extensions, building the sources.
    Starting,
    /// Serving tool calls, also while a reload runs or waits to retry.
    Serving,
    /// Draining connections, then closing the pools.
    Stopping,
    /// Ended cleanly.
    Stopped,
    /// Ended by a failure, answered on stderr and to a waiting stdio client.
    Failed,
}

impl Phase {
    /// The phase as logged.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Serving => "serving",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
        }
    }

    /// Whether tool calls are served.
    #[must_use]
    pub const fn serves(self) -> bool {
        matches!(self, Self::Serving)
    }
}

/// The lifecycle as levels: the [`Phase`], and the conditions that hold beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    phase: Phase,
    reload_pending: bool,
    degraded: bool,
    retry_at: Option<Instant>,
}

impl Status {
    /// Before the first load.
    pub(crate) const STARTING: Self = Self {
        phase: Phase::Starting,
        reload_pending: false,
        degraded: false,
        retry_at: None,
    };

    /// Where the process is.
    #[must_use]
    pub const fn phase(self) -> Phase {
        self.phase
    }

    /// Whether a reload runs or waits to retry; the running sources serve meanwhile.
    #[must_use]
    pub const fn reload_pending(self) -> bool {
        self.reload_pending
    }

    /// Whether the last storage load failed or an extension section is half applied.
    #[must_use]
    pub const fn degraded(self) -> bool {
        self.degraded
    }

    /// The deadline of a refused reload's next try; `None` unless one waits.
    #[must_use]
    pub const fn retry_at(self) -> Option<Instant> {
        self.retry_at
    }
}

/// Moves `status` to `phase`, keeping its conditions; the only place that logs a transition.
pub(crate) fn enter(status: &watch::Sender<Status>, phase: Phase) {
    let mut from = None;
    status.send_if_modified(|current| {
        if current.phase == phase {
            return false;
        }
        from = Some(current.phase);
        current.phase = phase;
        true
    });
    if let Some(from) = from {
        info!(from = from.as_str(), to = phase.as_str(), "lifecycle transition");
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::watch;
    use tokio::time::Instant;

    use super::{Phase, Status, enter};

    const PHASES: [Phase; 5] = [
        Phase::Starting,
        Phase::Serving,
        Phase::Stopping,
        Phase::Stopped,
        Phase::Failed,
    ];

    #[test]
    fn only_the_serving_phase_serves() {
        for phase in PHASES {
            assert_eq!(phase.serves(), phase == Phase::Serving, "{phase:?}");
        }
    }

    #[test]
    fn each_phase_has_its_own_name() {
        let names = PHASES.map(Phase::as_str);

        assert_eq!(names, ["starting", "serving", "stopping", "stopped", "failed"]);
    }

    #[test]
    fn entering_the_current_phase_notifies_no_one() {
        let status = watch::Sender::new(Status::STARTING);
        let seen = status.subscribe();

        enter(&status, Phase::Starting);

        assert!(!seen.has_changed().expect("sender lives"));
    }

    #[test]
    fn entering_a_new_phase_keeps_the_conditions() {
        let retry_at = Some(Instant::now());
        let status = watch::Sender::new(Status {
            reload_pending: true,
            degraded: true,
            retry_at,
            ..Status::STARTING
        });
        let mut seen = status.subscribe();

        enter(&status, Phase::Serving);

        assert!(seen.has_changed().expect("sender lives"));
        let now = *seen.borrow_and_update();
        assert_eq!(now.phase(), Phase::Serving);
        assert!(now.reload_pending());
        assert!(now.degraded());
        assert_eq!(now.retry_at(), retry_at);
    }
}

//! When to flush early: leading and trailing edge, in windows growing from [`FLUSH_WINDOW`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use crate::export::Lane;
use crate::telemetry::FLUSH_WINDOW;

/// Wakes [`drive`]: every trigger sets it, the driver takes it.
#[derive(Debug, Default)]
pub(crate) struct Wake {
    pending: AtomicBool,
    notify: Notify,
}

impl Wake {
    /// Records one trigger and wakes the driver; never blocks.
    pub(crate) fn trigger(&self) {
        self.pending.store(true, Ordering::Release);
        self.notify.notify_one();
    }

    /// Whether a trigger arrived since the last take.
    fn take(&self) -> bool {
        self.pending.swap(false, Ordering::AcqRel)
    }
}

/// Flushes `lane` whenever [`Throttle`] says so, one at a time, until aborted.
///
/// Windows grow up to `longest`. An aborted driver leaves a running flush
/// to finish on its own.
pub(crate) async fn drive(wake: Arc<Wake>, lane: Lane, longest: Duration) {
    let mut throttle = Throttle::new(longest);
    loop {
        wake.notify.notified().await;
        if !(wake.take() && throttle.trigger(Instant::now())) {
            continue;
        }
        loop {
            lane.flush().await;
            let deadline = throttle.deadline().expect("a flush opens a window");
            tokio::time::sleep_until(deadline.into()).await;
            let now = Instant::now();
            if wake.take() {
                throttle.trigger(now);
            }
            if !throttle.window_end(now) {
                break;
            }
        }
    }
}

/// Flush decisions for a stream of triggers; time comes in as `now`.
///
/// A trigger after quiet flushes at once and opens a window counted from
/// that flush's start; triggers inside it mark it dirty. At its end a dirty
/// window flushes again and opens the next, a clean one closes. Every flush
/// doubles the next window, from [`FLUSH_WINDOW`] up to the longest, so a
/// busy process settles at one early flush per longest window. A trigger at
/// least [`FLUSH_WINDOW`] after a clean close restarts the windows from
/// [`FLUSH_WINDOW`], so early flushes stay at most one per minute.
#[derive(Debug)]
pub(crate) struct Throttle {
    deadline: Option<Instant>,
    /// A trigger arrived inside the open window.
    dirty: bool,
    /// Length of the next window.
    window: Duration,
    longest: Duration,
    /// When the last window closed clean.
    closed: Option<Instant>,
}

impl Throttle {
    /// A quiet throttle whose windows grow up to `longest`.
    pub(crate) fn new(longest: Duration) -> Self {
        Self {
            deadline: None,
            dirty: false,
            window: FLUSH_WINDOW.min(longest),
            longest,
            closed: None,
        }
    }

    /// Takes one trigger at `now`; returns whether to flush now.
    pub(crate) fn trigger(&mut self, now: Instant) -> bool {
        if self.deadline.is_some() {
            self.dirty = true;
            return false;
        }
        if self
            .closed
            .is_some_and(|closed| now.saturating_duration_since(closed) >= FLUSH_WINDOW)
        {
            *self = Self::new(self.longest);
        }
        self.open(now);
        true
    }

    /// When the open window ends; `None` while quiet.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Takes the end of the open window at `now`; returns whether to flush again.
    ///
    /// `now` may lie past [`Self::deadline`] when the last flush outlasted the
    /// window; the next window then counts from `now`.
    pub(crate) fn window_end(&mut self, now: Instant) -> bool {
        if std::mem::take(&mut self.dirty) {
            self.open(now);
            return true;
        }
        self.deadline = None;
        self.closed = Some(now);
        false
    }

    /// Opens a window at `now` for a flush starting then, and doubles the next.
    fn open(&mut self, now: Instant) {
        self.deadline = Some(now + self.window);
        self.window = (self.window * 2).min(self.longest);
    }
}

#[cfg(test)]
mod tests {
    use opentelemetry::metrics::MeterProvider as _;

    use super::*;
    use crate::collector::{Gate, next, provider};
    use crate::instruments::SCOPE;

    const LONGEST: Duration = Duration::from_mins(5);

    #[test]
    fn trigger_during_a_flush_starts_no_second_one() {
        let (gate, entered, release) = Gate::new();
        let provider = provider(gate);
        let calls = provider.meter(SCOPE).u64_counter("dbmcp.tool.calls").build();
        let wake = Arc::new(Wake::default());
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");
        runtime.spawn(drive(Arc::clone(&wake), Lane::new(provider), LONGEST));

        calls.add(1, &[]);
        wake.trigger();
        next(&entered);
        calls.add(1, &[]);
        wake.trigger();
        wake.trigger();

        // A hang guard, not a timing claim: no second flush may start at all.
        assert!(entered.recv_timeout(Duration::from_millis(200)).is_err());
        drop(release);
    }

    #[test]
    fn trigger_inside_the_window_waits_for_its_end() {
        let start = Instant::now();
        let mut throttle = Throttle::new(LONGEST);
        assert!(throttle.trigger(start));

        assert!(!throttle.trigger(start + FLUSH_WINDOW / 2));
        assert!(throttle.window_end(start + FLUSH_WINDOW));
    }

    #[test]
    fn clean_window_closes_and_the_next_trigger_flushes_at_once() {
        let start = Instant::now();
        let mut throttle = Throttle::new(LONGEST);
        assert!(throttle.trigger(start));

        assert!(!throttle.window_end(start + FLUSH_WINDOW));
        assert_eq!(throttle.deadline(), None);
        assert!(throttle.trigger(start + FLUSH_WINDOW * 2));
    }

    #[test]
    fn flush_longer_than_the_window_is_followed_by_one_flush_at_most() {
        let start = Instant::now();
        let mut throttle = Throttle::new(LONGEST);
        assert!(throttle.trigger(start));
        assert!(!throttle.trigger(start + FLUSH_WINDOW / 2));
        assert!(!throttle.trigger(start + FLUSH_WINDOW / 2));

        // The first flush ran past the window: the follow-up starts at once
        // and opens a fresh window from there.
        let late = start + FLUSH_WINDOW + FLUSH_WINDOW / 2;
        assert!(throttle.window_end(late));
        assert_eq!(throttle.deadline(), Some(late + FLUSH_WINDOW * 2));
        assert!(!throttle.window_end(late + FLUSH_WINDOW * 2));
    }

    #[test]
    fn every_flush_doubles_the_next_window_up_to_the_longest() {
        let mut now = Instant::now();
        let mut throttle = Throttle::new(LONGEST);
        assert!(throttle.trigger(now));
        let mut windows = Vec::new();
        for _ in 0..6 {
            let deadline = throttle.deadline().expect("window open");
            windows.push(deadline - now);
            assert!(!throttle.trigger(now + Duration::from_secs(1)));
            now = deadline;
            assert!(throttle.window_end(now));
        }

        let secs: Vec<u64> = windows.iter().map(Duration::as_secs).collect();
        assert_eq!(secs, [30, 60, 120, 240, 300, 300]);
    }

    #[test]
    fn short_pause_after_a_clean_close_keeps_the_window_growing() {
        let start = Instant::now();
        let mut throttle = Throttle::new(LONGEST);
        assert!(throttle.trigger(start));
        assert!(!throttle.window_end(start + FLUSH_WINDOW));

        // A call every 35 s: only 5 s of quiet after the clean close.
        let next = start + Duration::from_secs(35);
        assert!(throttle.trigger(next));
        assert_eq!(throttle.deadline(), Some(next + Duration::from_mins(1)));
    }

    #[test]
    fn quiet_spell_restarts_the_window_at_its_shortest() {
        let mut now = Instant::now();
        let mut throttle = Throttle::new(LONGEST);
        assert!(throttle.trigger(now));
        for _ in 0..3 {
            assert!(!throttle.trigger(now + Duration::from_secs(1)));
            now = throttle.deadline().expect("window open");
            assert!(throttle.window_end(now));
        }
        let deadline = throttle.deadline().expect("window open");
        assert_eq!(deadline - now, Duration::from_mins(4));

        assert!(!throttle.window_end(deadline));
        let later = deadline + Duration::from_mins(2);
        assert!(throttle.trigger(later));
        assert_eq!(throttle.deadline(), Some(later + Duration::from_secs(30)));
    }
}

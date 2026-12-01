//! When to flush early: leading and trailing edge, in windows growing from [`FLUSH_WINDOW`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, oneshot, watch};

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

/// Runs `flush` whenever [`Throttle`] says so, one at a time, until aborted.
///
/// Windows grow up to `longest`. Each flush runs on a detached thread that
/// holds `busy` at `true` while it runs; an aborted driver leaves a running
/// one to finish on its own.
pub(crate) async fn drive<F>(wake: Arc<Wake>, flush: F, longest: Duration, busy: Arc<watch::Sender<bool>>)
where
    F: Fn() + Clone + Send + 'static,
{
    let mut throttle = Throttle::new(longest);
    loop {
        wake.notify.notified().await;
        if !(wake.take() && throttle.trigger(Instant::now())) {
            continue;
        }
        loop {
            detached(flush.clone(), &busy).await;
            if let Some(deadline) = throttle.deadline() {
                tokio::time::sleep_until(deadline.into()).await;
            }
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

/// Runs `flush` on a detached thread, `busy` set while it runs, and waits for it.
///
/// Not tokio's blocking pool: a runtime drop waits for blocking-pool tasks
/// without limit. The thread clears `busy`, so an aborted wait leaves it
/// right. Without a thread the flush is skipped.
async fn detached<F: FnOnce() + Send + 'static>(flush: F, busy: &Arc<watch::Sender<bool>>) {
    let (done, finished) = oneshot::channel();
    busy.send_replace(true);
    let cleared = Arc::clone(busy);
    let spawned = std::thread::Builder::new()
        .name("dbmcp-telemetry-flush".to_owned())
        .spawn(move || {
            flush();
            cleared.send_replace(false);
            let _ = done.send(());
        });
    if spawned.is_ok() {
        let _ = finished.await;
    } else {
        busy.send_replace(false);
    }
}

/// Flush decisions for a stream of triggers; time comes in as `now`.
///
/// A trigger after quiet flushes at once and opens a window counted from
/// that flush's start; triggers inside it mark it dirty. At its end a dirty
/// window flushes again and opens the next, a clean one closes. Every flush
/// doubles the next window, from [`FLUSH_WINDOW`] up to the longest, so a
/// busy process settles at one early flush per longest window.
#[derive(Debug)]
pub(crate) struct Throttle {
    /// When the open window ends; `None` while quiet.
    deadline: Option<Instant>,
    /// A trigger arrived inside the open window.
    dirty: bool,
    /// Length of the next window.
    window: Duration,
    /// Longest window.
    longest: Duration,
}

impl Throttle {
    /// A quiet throttle whose windows grow up to `longest`.
    pub(crate) fn new(longest: Duration) -> Self {
        Self {
            deadline: None,
            dirty: false,
            window: FLUSH_WINDOW.min(longest),
            longest,
        }
    }

    /// Takes one trigger at `now`; returns whether to flush now.
    pub(crate) fn trigger(&mut self, now: Instant) -> bool {
        if self.deadline.is_some() {
            self.dirty = true;
            return false;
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
    use std::sync::Mutex;
    use std::sync::mpsc;

    use super::*;

    /// A longest window of five minutes, ten times [`FLUSH_WINDOW`].
    const LONGEST: Duration = Duration::from_mins(5);

    #[test]
    fn trigger_during_a_flush_starts_no_second_one() {
        let (entered, flushes) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Arc::new(Mutex::new(released));
        let wake = Arc::new(Wake::default());
        let busy = Arc::new(watch::channel(false).0);
        let mut watched = busy.subscribe();
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");
        runtime.spawn(drive(
            Arc::clone(&wake),
            move || {
                let _ = entered.send(());
                let _ = released.lock().expect("release lock").recv();
            },
            LONGEST,
            busy,
        ));

        wake.trigger();
        flushes
            .recv_timeout(Duration::from_secs(10))
            .expect("a flush within 10s");
        wake.trigger();
        wake.trigger();

        // A hang guard, not a timing claim: no second flush may start at all.
        assert!(flushes.recv_timeout(Duration::from_millis(200)).is_err());
        assert!(*watched.borrow_and_update(), "busy while the flush runs");
        drop(release);
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), watched.wait_for(|busy| !*busy))
                .await
                .expect("the flush ends within 10s")
                .expect("busy sender alive");
        });
    }

    #[test]
    fn trigger_after_quiet_flushes_at_once() {
        let mut throttle = Throttle::new(LONGEST);

        assert!(throttle.trigger(Instant::now()));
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
    fn quiet_spell_keeps_the_grown_window() {
        let start = Instant::now();
        let mut throttle = Throttle::new(LONGEST);
        assert!(throttle.trigger(start));
        assert!(!throttle.window_end(start + FLUSH_WINDOW));

        let later = start + FLUSH_WINDOW * 10;
        assert!(throttle.trigger(later));
        assert_eq!(throttle.deadline(), Some(later + FLUSH_WINDOW * 2));
    }
}

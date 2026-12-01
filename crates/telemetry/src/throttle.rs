//! When to flush early: at most once per [`FLUSH_WINDOW`], leading and trailing edge.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use tokio::sync::{Notify, oneshot};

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
/// Each flush runs on a detached thread; an aborted driver leaves a running
/// one to finish on its own.
pub(crate) async fn drive<F>(wake: Arc<Wake>, flush: F)
where
    F: Fn() + Clone + Send + 'static,
{
    let mut throttle = Throttle::default();
    loop {
        wake.notify.notified().await;
        if !(wake.take() && throttle.trigger(Instant::now())) {
            continue;
        }
        loop {
            detached(flush.clone()).await;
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

/// Runs `flush` on a detached thread and waits for it.
///
/// Not tokio's blocking pool: a runtime drop waits for blocking-pool tasks
/// without limit. Without a thread the flush is skipped.
async fn detached<F: FnOnce() + Send + 'static>(flush: F) {
    let (done, finished) = oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("dbmcp-telemetry-flush".to_owned())
        .spawn(move || {
            flush();
            let _ = done.send(());
        });
    if spawned.is_ok() {
        let _ = finished.await;
    }
}

/// Flush decisions for a stream of triggers; time comes in as `now`.
///
/// A trigger after quiet flushes at once and opens a window counted from
/// that flush's start; triggers inside it mark it dirty. At its end a dirty
/// window flushes again and opens the next, a clean one closes.
#[derive(Debug, Default)]
pub(crate) struct Throttle {
    /// When the open window's flush started; `None` while quiet.
    opened: Option<Instant>,
    /// A trigger arrived inside the open window.
    dirty: bool,
}

impl Throttle {
    /// Takes one trigger at `now`; returns whether to flush now.
    pub(crate) fn trigger(&mut self, now: Instant) -> bool {
        if self.opened.is_some() {
            self.dirty = true;
            return false;
        }
        self.opened = Some(now);
        true
    }

    /// When the open window ends; `None` while quiet.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.opened.map(|opened| opened + FLUSH_WINDOW)
    }

    /// Takes the end of the open window at `now`; returns whether to flush again.
    ///
    /// `now` may lie past [`Self::deadline`] when the last flush outlasted the
    /// window; the next window then counts from `now`.
    pub(crate) fn window_end(&mut self, now: Instant) -> bool {
        if std::mem::take(&mut self.dirty) {
            self.opened = Some(now);
            return true;
        }
        self.opened = None;
        false
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn trigger_during_a_flush_starts_no_second_one() {
        let (entered, flushes) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Arc::new(Mutex::new(released));
        let wake = Arc::new(Wake::default());
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");
        runtime.spawn(drive(Arc::clone(&wake), move || {
            let _ = entered.send(());
            let _ = released.lock().expect("release lock").recv();
        }));

        wake.trigger();
        flushes
            .recv_timeout(Duration::from_secs(10))
            .expect("a flush within 10s");
        wake.trigger();
        wake.trigger();

        // A hang guard, not a timing claim: no second flush may start at all.
        assert!(flushes.recv_timeout(Duration::from_millis(200)).is_err());
        drop(release);
    }

    #[test]
    fn trigger_after_quiet_flushes_at_once() {
        let mut throttle = Throttle::default();

        assert!(throttle.trigger(Instant::now()));
    }

    #[test]
    fn trigger_inside_the_window_waits_for_its_end() {
        let start = Instant::now();
        let mut throttle = Throttle::default();
        assert!(throttle.trigger(start));

        assert!(!throttle.trigger(start + FLUSH_WINDOW / 2));
        assert!(throttle.window_end(start + FLUSH_WINDOW));
    }

    #[test]
    fn clean_window_closes_and_the_next_trigger_flushes_at_once() {
        let start = Instant::now();
        let mut throttle = Throttle::default();
        assert!(throttle.trigger(start));

        assert!(!throttle.window_end(start + FLUSH_WINDOW));
        assert_eq!(throttle.deadline(), None);
        assert!(throttle.trigger(start + FLUSH_WINDOW * 2));
    }

    #[test]
    fn flush_longer_than_the_window_is_followed_by_one_flush_at_most() {
        let start = Instant::now();
        let mut throttle = Throttle::default();
        assert!(throttle.trigger(start));
        assert!(!throttle.trigger(start + FLUSH_WINDOW / 2));
        assert!(!throttle.trigger(start + FLUSH_WINDOW / 2));

        // The first flush ran past the window: the follow-up starts at once
        // and opens a fresh window from there.
        let late = start + FLUSH_WINDOW + FLUSH_WINDOW / 2;
        assert!(throttle.window_end(late));
        assert_eq!(throttle.deadline(), Some(late + FLUSH_WINDOW));
        assert!(!throttle.window_end(late + FLUSH_WINDOW));
    }
}

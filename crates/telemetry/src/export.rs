//! The export lane: early flushes and the exit export, each bounded, off Tokio's pools.

use std::sync::Arc;
use std::time::Duration;

use opentelemetry_sdk::metrics::SdkMeterProvider;
use tokio::sync::{Mutex, oneshot};

use crate::telemetry::EXPORT_TIMEOUT;

/// Upper bound on the exit export; the SDK's own wait ignores timeouts.
pub(crate) const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

// Room for a failed exit export to log its error inside the bound.
const _: () = assert!(EXPORT_TIMEOUT.as_millis() + 500 <= SHUTDOWN_TIMEOUT.as_millis());

/// Owns the meter provider; runs early flushes and the exit export off Tokio's pools.
#[derive(Debug, Clone)]
pub(crate) struct Lane {
    provider: SdkMeterProvider,
    /// Held by the thread of a running early flush.
    flushing: Arc<Mutex<()>>,
}

impl Lane {
    /// A lane exporting through `provider`.
    pub(crate) fn new(provider: SdkMeterProvider) -> Self {
        Self {
            provider,
            flushing: Arc::default(),
        }
    }

    /// Runs one early flush on a detached thread and waits for it.
    ///
    /// The thread holds the flush lock, so a dropped wait leaves it to finish.
    pub(crate) async fn flush(&self) {
        let held = Arc::clone(&self.flushing).lock_owned().await;
        let provider = self.provider.clone();
        let flushed = detached("dbmcp-telemetry-flush", move || {
            // A failed flush is lost: its delta is already reset.
            let _ = provider.force_flush();
            drop(held);
        });
        if let Some(flushed) = flushed {
            let _ = flushed.await;
        }
    }

    /// Waits up to [`EXPORT_TIMEOUT`] for a running flush, then runs the exit export within [`SHUTDOWN_TIMEOUT`].
    ///
    /// `last` records data only the exit export may carry: it runs after
    /// the wait, so a running flush cannot collect what it records.
    pub(crate) async fn close(&self, last: impl FnOnce()) {
        let _ = tokio::time::timeout(EXPORT_TIMEOUT, self.flushing.lock()).await;
        last();
        let provider = self.provider.clone();
        let Some(finished) = detached("dbmcp-telemetry-shutdown", move || provider.shutdown().is_ok()) else {
            tracing::debug!("telemetry: exit export skipped, no thread for it");
            // The last provider drop would export without the bound.
            std::mem::forget(self.provider.clone());
            return;
        };
        // Value-free: the SDK's error text is not logged.
        match tokio::time::timeout(SHUTDOWN_TIMEOUT, finished).await {
            Ok(Ok(true)) => tracing::debug!("telemetry: exit export sent"),
            Ok(_) => tracing::debug!("telemetry: exit export failed"),
            Err(_) => tracing::debug!(
                "telemetry: exit export abandoned after {} s",
                SHUTDOWN_TIMEOUT.as_secs()
            ),
        }
    }
}

/// Runs `job` on a detached thread named `name`; `None` without a thread.
///
/// Not Tokio's blocking pool: a runtime drop waits for its tasks without limit.
fn detached<T, F>(name: &str, job: F) -> Option<oneshot::Receiver<T>>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (done, finished) = oneshot::channel();
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let _ = done.send(job());
        })
        .ok()?;
    Some(finished)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use dbmcp_types::database::Backend;
    use opentelemetry::metrics::MeterProvider as _;

    use super::*;
    use crate::collector::{self, Answer, Collector, Gate, capture, count, next, ours, provider};
    use crate::instruments::SCOPE;

    /// A provider sending to `url` as `start` builds it.
    fn otlp(url: &str) -> SdkMeterProvider {
        crate::telemetry::provider(Backend::Sqlite, &collector::config(url), None)
            .expect("provider builds")
            .0
    }

    /// Closes a lane over `provider` the way `main` does and returns how long it took.
    fn closed(provider: SdkMeterProvider) -> Duration {
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");
        let started = Instant::now();
        runtime.block_on(Lane::new(provider).close(|| ()));
        // A plain drop, as at the end of `main`: nothing may be left for it to wait on.
        drop(runtime);
        started.elapsed()
    }

    #[test]
    fn close_returns_within_the_bound_when_the_collector_hangs() {
        let logs = capture();
        let collector = Collector::start(Answer::Hang);

        let elapsed = closed(count(otlp(&collector.url())));

        assert!(
            elapsed >= EXPORT_TIMEOUT,
            "returned before the export could finish: {elapsed:?}"
        );
        assert!(
            elapsed < SHUTDOWN_TIMEOUT,
            "hit the bound instead of failing: {elapsed:?}"
        );
        assert_eq!(collector.seen().len(), 1, "the export reached the collector");
        let lines = ours(&logs);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("export request failed") && l.contains("timeout (global)")),
            "{lines:#?}"
        );
        assert!(lines.iter().any(|l| l.contains("exit export failed")), "{lines:#?}");
    }

    #[test]
    fn healthy_exit_export_logs_sent() {
        let logs = capture();
        let collector = Collector::start(Answer::status(200));

        let elapsed = closed(count(otlp(&collector.url())));

        assert!(elapsed < Duration::from_millis(500), "{elapsed:?}");
        assert_eq!(collector.seen().len(), 1);
        let lines = ours(&logs);
        assert!(lines.iter().any(|l| l.contains("exit export sent")), "{lines:#?}");
        assert!(!lines.iter().any(|l| l.contains("failed")), "{lines:#?}");
    }

    // Windows retries a refused connect for about two seconds.
    #[cfg(unix)]
    #[test]
    fn refused_exit_export_fails_fast_and_logs_the_kind_alone() {
        let logs = capture();
        // Port 9 (discard): a freed ephemeral port could be taken meanwhile.
        let url = "http://127.0.0.1:9/secret-path/v1/metrics";

        let elapsed = closed(count(otlp(url)));

        assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
        let lines = ours(&logs);
        let failures: Vec<&String> = lines.iter().filter(|l| l.contains("export request failed")).collect();
        assert_eq!(failures.len(), 2, "first try and one retry: {lines:#?}");
        assert!(
            failures.iter().all(|l| l.contains("io (connection refused)")),
            "{lines:#?}"
        );
        assert!(lines.iter().any(|l| l.contains("exit export failed")), "{lines:#?}");
        for line in &lines {
            assert!(!line.contains(":9"), "port leaked: {line}");
            assert!(!line.contains("secret-path"), "path leaked: {line}");
            assert!(!line.contains("127.0.0.1"), "host leaked: {line}");
        }
    }

    /// Answers `200` only after the shutdown bound.
    #[derive(Debug)]
    struct Slow;

    #[async_trait::async_trait]
    impl opentelemetry_http::HttpClient for Slow {
        async fn send_bytes(
            &self,
            _: http::Request<bytes::Bytes>,
        ) -> Result<http::Response<bytes::Bytes>, opentelemetry_http::HttpError> {
            std::thread::sleep(SHUTDOWN_TIMEOUT + Duration::from_secs(1));
            Ok(http::Response::builder().status(200).body(bytes::Bytes::new())?)
        }
    }

    #[test]
    fn exit_export_past_the_bound_is_logged_abandoned() {
        let logs = capture();

        let elapsed = closed(count(provider(Slow)));

        assert!(elapsed >= SHUTDOWN_TIMEOUT, "{elapsed:?}");
        assert!(elapsed < SHUTDOWN_TIMEOUT + Duration::from_millis(500), "{elapsed:?}");
        let lines = ours(&logs);
        let abandoned = format!("exit export abandoned after {} s", SHUTDOWN_TIMEOUT.as_secs());
        assert!(lines.iter().any(|l| l.contains(&abandoned)), "{lines:#?}");
    }

    #[test]
    fn exit_export_behind_a_slow_flush_gets_its_whole_bound() {
        let logs = capture();
        let (gate, entered, release) = Gate::new();
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");

        let elapsed = runtime.block_on(async {
            let provider = count(provider(gate));
            let calls = provider.meter(SCOPE).u64_counter("dbmcp.tool.calls").build();
            let lane = Lane::new(provider);
            let flushing = tokio::spawn({
                let lane = lane.clone();
                async move { lane.flush().await }
            });
            next(&entered);
            // Data the flush missed, so the exit export has something to send.
            calls.add(1, &[]);
            let started = Instant::now();
            let closing = tokio::spawn(async move { lane.close(|| ()).await });
            // The flush ends just inside the export timeout; the exit export
            // then takes longer than the bound has left from the start.
            tokio::time::sleep(EXPORT_TIMEOUT.saturating_sub(Duration::from_millis(200))).await;
            release.send(()).expect("gate open");
            next(&entered);
            tokio::time::sleep(Duration::from_secs(1)).await;
            release.send(()).expect("gate open");
            flushing.await.expect("flush runs");
            closing.await.expect("close runs");
            started.elapsed()
        });
        drop(runtime);

        assert!(elapsed < EXPORT_TIMEOUT + SHUTDOWN_TIMEOUT, "{elapsed:?}");
        let lines = ours(&logs);
        assert!(lines.iter().any(|l| l.contains("exit export sent")), "{lines:#?}");
    }

    #[test]
    fn close_records_its_last_data_only_once_a_running_flush_ends() {
        let (gate, entered, release) = Gate::new();
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");

        runtime.block_on(async {
            let provider = count(provider(gate));
            let exits = provider.meter(SCOPE).u64_counter("dbmcp.process.exits").build();
            let lane = Lane::new(provider);
            let flushing = tokio::spawn({
                let lane = lane.clone();
                async move { lane.flush().await }
            });
            next(&entered);
            let recorded = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let closing = tokio::spawn({
                let recorded = Arc::clone(&recorded);
                async move {
                    lane.close(move || {
                        recorded.store(true, std::sync::atomic::Ordering::SeqCst);
                        exits.add(1, &[]);
                    })
                    .await;
                }
            });
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(
                !recorded.load(std::sync::atomic::Ordering::SeqCst),
                "recorded while the flush could still collect it"
            );
            release.send(()).expect("gate open");
            flushing.await.expect("flush runs");
            next(&entered);
            release.send(()).expect("gate open");
            closing.await.expect("close runs");
            assert!(recorded.load(std::sync::atomic::Ordering::SeqCst), "never recorded");
        });
    }

    #[test]
    fn close_behind_a_hung_flush_stays_within_its_bound() {
        let collector = Collector::start(Answer::Hang);
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");

        let started = runtime.block_on(async {
            let lane = Lane::new(count(otlp(&collector.url())));
            tokio::spawn({
                let lane = lane.clone();
                async move { lane.flush().await }
            });
            let waited = Instant::now();
            while collector.seen().is_empty() {
                assert!(waited.elapsed() < Duration::from_secs(10), "no flush");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let started = Instant::now();
            lane.close(|| ()).await;
            started
        });
        drop(runtime);
        let elapsed = started.elapsed();

        assert!(
            elapsed < EXPORT_TIMEOUT + SHUTDOWN_TIMEOUT + Duration::from_millis(500),
            "{elapsed:?}"
        );
    }
}

//! The export lane: early flushes and the exit export, each bounded, off Tokio's pools.

use std::sync::Arc;
use std::time::Duration;

use opentelemetry_sdk::metrics::SdkMeterProvider;
use tokio::sync::{oneshot, watch};

use crate::telemetry::EXPORT_TIMEOUT;

/// Upper bound on the exit export; the SDK's own wait ignores timeouts.
///
/// Counted after any running early export ends (at most [`EXPORT_TIMEOUT`]).
/// Above [`EXPORT_TIMEOUT`], so a failed exit export usually logs its error
/// inside the bound.
pub(crate) const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

const _: () = assert!(EXPORT_TIMEOUT.as_millis() + 500 <= SHUTDOWN_TIMEOUT.as_millis());

/// Owns the meter provider and runs its early flushes and exit export.
///
/// The SDK's reader thread already runs exports one at a time; the lane
/// keeps the blocking calls on detached threads and starts the exit
/// export's bound only once a running early flush ends.
#[derive(Debug)]
pub(crate) struct Lane {
    provider: SdkMeterProvider,
    /// `true` while an early flush runs.
    busy: Arc<watch::Sender<bool>>,
}

impl Lane {
    /// A lane exporting through `provider`.
    pub(crate) fn new(provider: SdkMeterProvider) -> Self {
        Self {
            provider,
            busy: Arc::new(watch::channel(false).0),
        }
    }

    /// Runs one early flush on a detached thread and waits for it.
    ///
    /// Skipped without a thread. The thread clears the busy mark, so a
    /// dropped wait leaves the flush to finish and [`Self::close`] right.
    pub(crate) async fn flush(&self) {
        let provider = self.provider.clone();
        let busy = Arc::clone(&self.busy);
        self.busy.send_replace(true);
        let flushed = detached("dbmcp-telemetry-flush", move || {
            // A failed flush is lost: its delta is already reset.
            let _ = provider.force_flush();
            busy.send_replace(false);
        });
        if let Some(flushed) = flushed {
            let _ = flushed.await;
        } else {
            self.busy.send_replace(false);
        }
    }

    /// Exports the last delta and stops the reader, within [`EXPORT_TIMEOUT`] + [`SHUTDOWN_TIMEOUT`].
    ///
    /// Waits up to [`EXPORT_TIMEOUT`] for a running early flush, then
    /// bounds the exit export to [`SHUTDOWN_TIMEOUT`] and logs its outcome.
    pub(crate) async fn close(&self) {
        // An error means the flush thread is gone, so nothing runs.
        let mut busy = self.busy.subscribe();
        let _ = tokio::time::timeout(EXPORT_TIMEOUT, busy.wait_for(|busy| !*busy)).await;
        let provider = self.provider.clone();
        let Some(finished) = detached("dbmcp-telemetry-shutdown", move || provider.shutdown().is_ok()) else {
            tracing::debug!("telemetry: exit export skipped, no thread for it");
            // The last provider drop exports on its thread without the bound,
            // so that drop must never come.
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
/// Not Tokio's blocking pool: a runtime drop waits for its tasks without
/// limit. Process exit ends the thread.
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
    use std::sync::mpsc::Receiver;
    use std::time::Instant;

    use opentelemetry::metrics::MeterProvider as _;
    use opentelemetry_otlp::RetryPolicy;
    use opentelemetry_sdk::Resource;

    use super::*;
    use crate::collector::{self, Answer, Collector, Gate, capture, ours};
    use crate::telemetry::meter_provider;

    /// A provider exporting through `client` hourly, without retries.
    fn provider<C: opentelemetry_http::HttpClient + 'static>(client: C) -> SdkMeterProvider {
        meter_provider(
            client,
            "http://127.0.0.1:1/v1/metrics",
            Resource::builder_empty().build(),
            Duration::from_hours(1),
            RetryPolicy::disabled(),
        )
        .expect("provider builds")
    }

    /// A provider sending to `url` as `start` builds it: one retry.
    fn otlp(url: &str) -> SdkMeterProvider {
        let telemetry = dbmcp_types::telemetry::Config {
            destination: collector::own_with(url, &[], None),
            ..collector::config(url)
        };
        let client = crate::client::Client::new(&telemetry.destination, None).expect("client builds");
        meter_provider(
            client,
            telemetry.destination.endpoint(),
            Resource::builder_empty().build(),
            Duration::from_hours(1),
            RetryPolicy::recommended().with_max_retries(1),
        )
        .expect("provider builds")
    }

    /// Counts one `dbmcp.process.starts` on `provider`.
    fn count(provider: SdkMeterProvider) -> SdkMeterProvider {
        provider
            .meter("dbmcp")
            .u64_counter("dbmcp.process.starts")
            .build()
            .add(1, &[]);
        provider
    }

    /// Closes a lane over `provider` the way `main` does and returns how long it took.
    fn closed(provider: SdkMeterProvider) -> Duration {
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");
        let started = Instant::now();
        runtime.block_on(Lane::new(provider).close());
        // A plain drop, as at the end of `main`: nothing may be left for it to wait on.
        drop(runtime);
        started.elapsed()
    }

    /// Waits up to 10 s for the next body the gate lets in.
    fn next(entered: &Receiver<Vec<u8>>) -> Vec<u8> {
        entered
            .recv_timeout(Duration::from_secs(10))
            .expect("an export within 10s")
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
            let calls = provider.meter("dbmcp").u64_counter("dbmcp.tool.calls").build();
            let lane = Arc::new(Lane::new(provider));
            let flushing = tokio::spawn({
                let lane = Arc::clone(&lane);
                async move { lane.flush().await }
            });
            next(&entered);
            // Data the flush missed, so the exit export has something to send.
            calls.add(1, &[]);
            let started = Instant::now();
            let closing = tokio::spawn({
                let lane = Arc::clone(&lane);
                async move { lane.close().await }
            });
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
    fn close_behind_a_hung_flush_stays_within_its_bound() {
        let collector = Collector::start(Answer::Hang);
        let runtime = tokio::runtime::Runtime::new().expect("runtime builds");

        let started = runtime.block_on(async {
            let lane = Arc::new(Lane::new(count(otlp(&collector.url()))));
            tokio::spawn({
                let lane = Arc::clone(&lane);
                async move { lane.flush().await }
            });
            let waited = Instant::now();
            while collector.seen().is_empty() {
                assert!(waited.elapsed() < Duration::from_secs(10), "no flush");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let started = Instant::now();
            lane.close().await;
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

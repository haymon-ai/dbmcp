//! [`Observers`]: the call observer the app serves with.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::task::Poll;

use dbmcp_mcp::{Before, Call, CallObserver, CallRecord, Refusal};
use tracing::warn;

use crate::extension::Plugged;
use crate::metrics::Metrics;

/// Tells the app's [`Metrics`], then each extension's observer in plug-in
/// order, about every call and handshake; asks each before every call until
/// one refuses it.
pub(crate) struct Observers(Box<[(&'static str, Arc<dyn CallObserver>)]>);

impl Observers {
    pub(crate) fn new(metrics: Metrics, extensions: &[Box<dyn Plugged>]) -> Self {
        let metrics: (&'static str, Arc<dyn CallObserver>) = ("metrics", Arc::new(metrics));
        let plugged = extensions.iter().filter_map(|extension| extension.observer());
        Self(std::iter::once(metrics).chain(plugged).collect())
    }

    /// Runs `notify` on each observer in turn; a panic skips that observer only.
    ///
    /// The payload may quote values, so it is dropped unread.
    fn each(&self, notify: impl Fn(&dyn CallObserver)) {
        for (name, observer) in &*self.0 {
            if catch_unwind(AssertUnwindSafe(|| notify(&**observer))).is_err() {
                warn!("the call observer of {name} panicked");
            }
        }
    }
}

/// Refuses a call whose `before` stage panicked; as dbmcp answers a panic.
const PANICKED: Refusal = Refusal::new("internal error");

/// Awaits `observer`'s `before` stage; a panic refuses the call with [`PANICKED`].
///
/// The payload may quote values, so it is dropped unread.
async fn guarded(name: &str, observer: &dyn CallObserver, call: &Call<'_>) -> Result<(), Refusal> {
    let caught = match catch_unwind(AssertUnwindSafe(|| observer.before(call))) {
        Ok(mut before) => {
            std::future::poll_fn(
                |context| match catch_unwind(AssertUnwindSafe(|| before.as_mut().poll(context))) {
                    Ok(Poll::Ready(passed)) => Poll::Ready(Some(passed)),
                    Ok(Poll::Pending) => Poll::Pending,
                    Err(_) => Poll::Ready(None),
                },
            )
            .await
        }
        Err(_) => None,
    };
    caught.unwrap_or_else(|| {
        warn!("the call observer of {name} panicked before a call");
        Err(PANICKED)
    })
}

impl CallObserver for Observers {
    fn before<'a>(&'a self, call: &'a Call<'a>) -> Before<'a> {
        Box::pin(async move {
            for (name, observer) in &*self.0 {
                guarded(name, &**observer, call).await?;
            }
            Ok(())
        })
    }

    fn on_call(&self, record: &CallRecord<'_>) {
        self.each(|observer| observer.on_call(record));
    }

    fn on_initialized(&self) {
        self.each(CallObserver::on_initialized);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use dbmcp_mcp::{Before, Call, CallObserver, CallRecord, Refusal};

    use super::Observers;
    use crate::Extension;
    use crate::extension::plug;
    use crate::metrics::Metrics;

    type Seen = Arc<Mutex<Vec<&'static str>>>;

    struct Named(&'static str, Seen);

    impl CallObserver for Named {
        fn on_call(&self, _: &CallRecord<'_>) {}

        fn on_initialized(&self) {
            self.1.lock().expect("seen lock").push(self.0);
        }
    }

    struct Panicking;

    impl CallObserver for Panicking {
        fn on_call(&self, _: &CallRecord<'_>) {}

        fn on_initialized(&self) {
            panic!("the observer broke");
        }
    }

    #[derive(Debug)]
    struct Observing(Option<&'static str>, Seen);

    impl Extension for Observing {
        type Config = ();

        fn observer(&self) -> Option<Arc<dyn CallObserver>> {
            Some(match self.0 {
                Some(name) => Arc::new(Named(name, Arc::clone(&self.1))),
                None => Arc::new(Panicking),
            })
        }
    }

    #[derive(Debug)]
    struct Silent;

    impl Extension for Silent {
        type Config = ();
    }

    /// What a [`Gate`]'s `before` does once it noted its name.
    #[derive(Debug, Clone, Copy)]
    enum Act {
        Pass,
        Refuse,
        Panic,
    }

    /// Observer whose `before` notes its name, then acts.
    #[derive(Debug)]
    struct Gate(&'static str, Act, Seen);

    impl CallObserver for Gate {
        fn before<'a>(&'a self, _: &'a Call<'a>) -> Before<'a> {
            Box::pin(async move {
                self.2.lock().expect("seen lock").push(self.0);
                match self.1 {
                    Act::Pass => Ok(()),
                    Act::Refuse => Err(Refusal::new("refused by the gate")),
                    Act::Panic => panic!("the gate broke"),
                }
            })
        }

        fn on_call(&self, _: &CallRecord<'_>) {}
    }

    impl Extension for Gate {
        type Config = ();

        fn observer(&self) -> Option<Arc<dyn CallObserver>> {
            Some(Arc::new(Self(self.0, self.1, Arc::clone(&self.2))))
        }
    }

    async fn before(gates: &[(&'static str, Act)]) -> (Result<(), Refusal>, Vec<&'static str>) {
        let seen = Seen::default();
        let plugged: Vec<_> = gates
            .iter()
            .map(|&(name, act)| plug(Gate(name, act, Arc::clone(&seen))))
            .collect();
        let observers = Observers::new(Metrics::new([]), &plugged);
        let caller = axum::http::Extensions::new();

        let passed = observers.before(&Call::new("default", "read", &caller)).await;

        let seen = seen.lock().expect("seen lock").clone();
        (passed, seen)
    }

    #[tokio::test]
    async fn before_asks_each_extension_in_plug_in_order_until_one_refuses() {
        assert_eq!(
            before(&[("first", Act::Pass), ("second", Act::Pass)]).await,
            (Ok(()), vec!["first", "second"])
        );
        assert_eq!(
            before(&[("first", Act::Pass), ("second", Act::Refuse), ("third", Act::Pass)]).await,
            (Err(Refusal::new("refused by the gate")), vec!["first", "second"])
        );
    }

    #[tokio::test]
    async fn a_panicking_before_refuses_the_call_and_asks_no_later_extension() {
        let (passed, seen) = before(&[("first", Act::Panic), ("second", Act::Pass)]).await;

        assert_eq!(passed, Err(Refusal::new("internal error")));
        assert_eq!(seen, ["first"]);
    }

    #[test]
    fn extensions_observe_in_plug_in_order_past_a_panicking_one() {
        let seen = Seen::default();
        let observers = Observers::new(
            Metrics::new([]),
            &[
                plug(Observing(Some("first"), Arc::clone(&seen))),
                plug(Silent),
                plug(Observing(None, Arc::clone(&seen))),
                plug(Observing(Some("last"), Arc::clone(&seen))),
            ],
        );

        observers.on_initialized();

        assert_eq!(*seen.lock().expect("seen lock"), ["first", "last"]);
    }
}

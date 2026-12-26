//! [`Observers`]: the call observer the app serves with.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use dbmcp_mcp::{CallObserver, CallRecord};
use tracing::warn;

use crate::extension::Plugged;
use crate::metrics::Metrics;

/// Tells the app's [`Metrics`], then each extension's observer in plug-in
/// order, about every call and handshake.
pub(crate) struct Observers(Arc<[(&'static str, Arc<dyn CallObserver>)]>);

impl Observers {
    /// `metrics` first, then the observer of each of `extensions` that has one.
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

impl CallObserver for Observers {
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

    use dbmcp_mcp::{CallObserver, CallRecord};

    use super::Observers;
    use crate::Extension;
    use crate::extension::plug;
    use crate::metrics::Metrics;

    /// Each observer's name, in the order they saw a handshake.
    type Seen = Arc<Mutex<Vec<&'static str>>>;

    #[derive(Debug)]
    struct Named(&'static str, Seen);

    impl CallObserver for Named {
        fn on_call(&self, _: &CallRecord<'_>) {}

        fn on_initialized(&self) {
            self.1.lock().expect("seen lock").push(self.0);
        }
    }

    #[derive(Debug)]
    struct Panicking;

    impl CallObserver for Panicking {
        fn on_call(&self, _: &CallRecord<'_>) {}

        fn on_initialized(&self) {
            panic!("the observer broke");
        }
    }

    /// An extension observing with `name`, or panicking when `name` is `None`.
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

    #[test]
    fn extensions_observe_in_plug_in_order() {
        let seen = Seen::default();
        let observers = Observers::new(
            Metrics::new([]),
            &[
                plug(Observing(Some("first"), Arc::clone(&seen))),
                plug(Silent),
                plug(Observing(Some("second"), Arc::clone(&seen))),
            ],
        );

        observers.on_initialized();

        assert_eq!(*seen.lock().expect("seen lock"), ["first", "second"]);
    }

    #[test]
    fn a_panicking_observer_leaves_the_others_observing() {
        let seen = Seen::default();
        let observers = Observers::new(
            Metrics::new([]),
            &[
                plug(Observing(Some("first"), Arc::clone(&seen))),
                plug(Observing(None, Arc::clone(&seen))),
                plug(Observing(Some("last"), Arc::clone(&seen))),
            ],
        );

        observers.on_initialized();
        observers.on_initialized();

        assert_eq!(*seen.lock().expect("seen lock"), ["first", "last", "first", "last"]);
    }
}

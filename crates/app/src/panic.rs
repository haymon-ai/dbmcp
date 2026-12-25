//! Panic hook: reports where a panic happened, never its message.
//!
//! A panic message may quote database values (a dependency's `Debug` of its
//! input), and stderr reaches the MCP client's logs. The hook keeps the
//! message off stderr; the payload then unwinds to whoever catches it, and
//! no catcher prints it: the redactor drops it (`catch_unwind`, and the
//! `JoinError` of its blocking task), so does `ErrorKind::Task`, rmcp's log
//! is filtered off (`logging`), and `resume_unwind` (`reload::blocking`)
//! does not run the hook again.

use std::io::Write as _;
use std::panic::{Location, PanicHookInfo, set_hook};

/// Replaces the default hook with one that writes a value-free line to stderr.
pub(crate) fn hook() {
    set_hook(Box::new(|info: &PanicHookInfo<'_>| {
        // `eprintln!` panics when stderr is gone; inside the hook that aborts at once.
        let _ = writeln!(std::io::stderr().lock(), "{}", line(info.location()));
    }));
}

/// The line the hook writes: fixed text and the source location.
fn line(location: Option<&Location<'_>>) -> String {
    match location {
        Some(location) => format!("internal error: panicked at {}:{}", location.file(), location.line()),
        None => "internal error: panicked".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::panic::Location;

    use super::line;

    #[test]
    fn the_line_names_the_location_only() {
        let location = Location::caller();

        assert_eq!(
            line(Some(location)),
            format!("internal error: panicked at {}:{}", location.file(), location.line())
        );
        assert_eq!(line(None), "internal error: panicked");
    }
}

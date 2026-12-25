//! Panic hook: reports where a panic happened, never its message.
//!
//! A panic message may quote database values (a dependency's `Debug` of its
//! input), and stderr reaches the MCP client's logs. The release profile
//! aborts after the hook, so this line is all a panic leaves behind.

use std::io::Write as _;
use std::panic::{Location, PanicHookInfo};

/// Replaces the default hook with one that writes a value-free line to stderr.
pub(crate) fn install() {
    std::panic::set_hook(Box::new(|info: &PanicHookInfo<'_>| {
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

//! The client's line for a rejected command line.
//!
//! clap's own text quotes values and positional tokens, so it stays on
//! stderr; [`arguments`] builds a value-free line for the MCP client.

/// Renders a clap error as one line, never echoing an argument's value.
///
/// The line is built from clap's error kind and the flag's name alone;
/// clap's own text quotes values and positional tokens, so it stays on stderr.
pub(crate) fn arguments(error: &clap::Error) -> String {
    use clap::error::{ContextKind, ContextValue, ErrorKind as Clap};

    let context = |kind| match error.get(kind) {
        Some(ContextValue::String(text)) => Some(text.as_str()),
        _ => None,
    };
    let flag = context(ContextKind::InvalidArg).and_then(flag_name);
    let quoted = flag.map_or_default(|flag| format!(" '{flag}'"));
    let mut line = match error.kind() {
        Clap::UnknownArgument if flag.is_none() => {
            "unexpected argument found; dbmcp takes no positional arguments".to_owned()
        }
        Clap::UnknownArgument => format!("unexpected argument{quoted} found"),
        Clap::InvalidValue if context(ContextKind::InvalidValue).is_some_and(str::is_empty) => {
            format!("a value is required for{quoted} but none was supplied")
        }
        Clap::InvalidValue | Clap::ValueValidation => format!("invalid value for{quoted}"),
        Clap::TooManyValues | Clap::NoEquals => format!("unexpected value for{quoted}"),
        Clap::ArgumentConflict => format!("argument{quoted} cannot be used with another argument"),
        Clap::InvalidUtf8 => "an argument is not valid UTF-8".to_owned(),
        _ => "invalid command line".to_owned(),
    };
    // clap suggests only dbmcp's own flags, so the tip echoes no input.
    if let Some(suggested) = context(ContextKind::SuggestedArg).and_then(flag_name) {
        line.push_str("; tip: a similar argument exists: '");
        line.push_str(suggested);
        line.push('\'');
    }
    line
}

/// Returns the flag name in clap's rendering of an argument, if it is one.
///
/// Drops `=value` and clap's ` <PATH>` placeholder; anything but a plain
/// `--name` or `-n` is `None`, so a value never passes as a name.
fn flag_name(arg: &str) -> Option<&str> {
    let name = arg.split([' ', '=']).next()?;
    let body = name.strip_prefix("--").or_else(|| name.strip_prefix('-'))?;
    let plain = !body.is_empty()
        && body.len() <= 40
        && body.starts_with(|c: char| c.is_ascii_alphanumeric())
        && body.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    plain.then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positional_argument_is_never_echoed() {
        assert_eq!(
            clap_line(&["dbmcp", "MARKER-positional"]),
            "unexpected argument found; dbmcp takes no positional arguments"
        );
    }

    fn clap_line(args: &[&str]) -> String {
        let error = crate::cli::command("dbmcp", "0.0.0", "")
            .try_get_matches_from(args)
            .expect_err("arguments are rejected");
        arguments(&error)
    }

    #[test]
    fn argument_values_are_never_echoed() {
        for args in [
            &["dbmcp", "--help=MARKER-value"][..],
            &["dbmcp", "--version=MARKER-value"],
            &["dbmcp", "-- MARKER-value"],
            &["dbmcp", "--config-file=a", "MARKER-value"],
            &["dbmcp", "-xMARKER-value"],
            &["dbmcp", "--password=MARKER-value"],
        ] {
            let line = clap_line(args);
            assert!(!line.contains("MARKER"), "{args:?}: {line}");
            assert!(!line.contains("For more information"), "{args:?}: {line}");
        }
    }

    #[test]
    fn missing_value_names_the_flag() {
        assert_eq!(
            clap_line(&["dbmcp", "--config-file"]),
            "a value is required for '--config-file' but none was supplied"
        );
    }

    #[test]
    fn flag_names_are_plain() {
        assert_eq!(flag_name("--config-file <PATH>"), Some("--config-file"));
        assert_eq!(flag_name("--help=secret"), Some("--help"));
        assert_eq!(flag_name("-x"), Some("-x"));
        for arg in ["--", "-- X", "stdio", "--a/b", "---x", "-"] {
            assert_eq!(flag_name(arg), None, "{arg}");
        }
    }

    #[test]
    fn unknown_flag_keeps_name_and_tip() {
        let line = clap_line(&["dbmcp", "--config-filex", "a"]);
        assert!(line.starts_with("unexpected argument '--config-filex' found"), "{line}");
        assert!(line.contains("tip:"), "{line}");
        assert!(!line.contains("Usage"), "{line}");
    }
}

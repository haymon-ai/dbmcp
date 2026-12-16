//! Command-line entry.
//!
//! Contains [`parse`]: builds the clap command for the binary's name and
//! version, parses [`Arguments`] and returns the loader inputs.

use clap::{CommandFactory, FromArgMatches};
use dbmcp_config::LoadOptions;

use crate::args::Arguments;
use crate::error::{Error, ErrorKind};

/// Builds the clap command for the binary named `bin` at `version`.
pub(crate) fn command(bin: &'static str, version: &'static str) -> clap::Command {
    Arguments::command().name(bin).version(version)
}

/// Parses the process's CLI arguments into the loader inputs.
///
/// Returns `None` when clap printed `--help` or `--version`: nothing to run.
///
/// # Errors
///
/// Returns an error if the command-line arguments are invalid or the
/// process environment cannot be read.
///
/// `bin` and `version` are the installed binary's name and version, used
/// in `--help` and `--version`.
pub fn parse(bin: &'static str, version: &'static str) -> Result<Option<LoadOptions>, Error> {
    let parsed = command(bin, version)
        .try_get_matches()
        .and_then(|mut matches| Arguments::from_arg_matches_mut(&mut matches));
    let arguments = match parsed {
        Ok(arguments) => arguments,
        // `--help` and `--version` arrive as clap errors that print to stdout.
        // Print failures (e.g. a closed pipe) are ignored, as `clap::Error::exit` does.
        Err(error) if !error.use_stderr() => {
            let _ = error.print();
            return Ok(None);
        }
        Err(error) => return Err(ErrorKind::Arguments(error).into()),
    };
    Ok(Some(arguments.load_options().map_err(ErrorKind::from)?))
}

#[cfg(test)]
mod tests {
    use super::command;

    #[test]
    fn command_uses_given_name_and_version() {
        let cmd = command("dbmcp", "1.2.3");
        assert_eq!(cmd.get_name(), "dbmcp");
        assert_eq!(cmd.get_version(), Some("1.2.3"));
    }
}

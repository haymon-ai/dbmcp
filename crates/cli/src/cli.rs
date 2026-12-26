//! The clap command, its conversion into [`LoadOptions`], and [`parse`], which does both.

use clap::{ArgMatches, CommandFactory, FromArgMatches};
use dbmcp_config::LoadOptions;

use crate::args::Arguments;
use crate::error::{Error, ErrorKind};

/// Builds the clap command for the binary named `name` at `version`, described by `about` if set.
///
/// A build adds its own arguments and subcommands, then passes the matches to
/// [`load_options`]. clap reports a clash with a dbmcp flag in debug builds only,
/// so call [`clap::Command::debug_assert`] on the extended command in a test.
///
/// ```
/// use clap::{Arg, Command};
///
/// let matches = dbmcp_cli::command("my-build", "1.0.0", None)
///     .arg(Arg::new("store").long("store"))
///     .subcommand(Command::new("check"))
///     .get_matches_from(["my-build", "--config-file", "dbmcp.yaml", "--store", "a.db", "check"]);
///
/// let options = dbmcp_cli::load_options(&matches)?;
///
/// assert_eq!(options.config_files, ["dbmcp.yaml"].map(std::path::PathBuf::from));
/// assert_eq!(matches.get_one::<String>("store").map(String::as_str), Some("a.db"));
/// # Ok::<(), dbmcp_cli::Error>(())
/// ```
#[must_use]
pub fn command(name: &'static str, version: &'static str, about: Option<&'static str>) -> clap::Command {
    Arguments::command().name(name).version(version).about(about)
}

/// Builds the loader inputs from the matches of a [`command`] and the process.
///
/// Pass the top-level matches, not a subcommand's: those lack the dbmcp flags,
/// so a debug build panics and a release build loads no config file.
///
/// # Errors
///
/// Returns an error if the process environment cannot be read.
pub fn load_options(matches: &ArgMatches) -> Result<LoadOptions, Error> {
    let arguments = Arguments::from_arg_matches(matches).map_err(ErrorKind::Arguments)?;
    Ok(arguments.load_options().map_err(ErrorKind::from)?)
}

/// Parses the process's CLI arguments into the loader inputs.
///
/// Returns `None` when clap printed `--help` or `--version`: nothing to run.
///
/// # Errors
///
/// Returns an error if the command-line arguments are invalid or the
/// process environment cannot be read.
pub fn parse(
    name: &'static str,
    version: &'static str,
    about: Option<&'static str>,
) -> Result<Option<LoadOptions>, Error> {
    match command(name, version, about).try_get_matches() {
        Ok(matches) => load_options(&matches).map(Some),
        // `--help` and `--version` arrive as clap errors that print to stdout.
        // Print failures (e.g. a closed pipe) are ignored, as `clap::Error::exit` does.
        Err(error) if !error.use_stderr() => {
            let _ = error.print();
            Ok(None)
        }
        Err(error) => Err(ErrorKind::Arguments(error).into()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::{Arg, ArgMatches, Args as _, Command};

    use super::{command, load_options};

    #[test]
    fn command_uses_given_name_version_and_about() {
        let cmd = command("dbmcp", "1.2.3", Some("A test server."));
        assert_eq!(cmd.get_name(), "dbmcp");
        assert_eq!(cmd.get_version(), Some("1.2.3"));
        assert_eq!(
            cmd.get_about().map(ToString::to_string).as_deref(),
            Some("A test server.")
        );
    }

    /// Parses `args` with the command a build extended by `--store` and `check`.
    fn extended(args: &[&str]) -> Result<ArgMatches, clap::Error> {
        command("dbmcp-build", "1.2.3", None)
            .arg(Arg::new("store").long("store"))
            .subcommand(Command::new("check"))
            .try_get_matches_from(std::iter::once("dbmcp-build").chain(args.iter().copied()))
    }

    #[test]
    fn a_build_reads_its_own_arguments_beside_the_load_options() {
        let matches = extended(&["--store", "a.db", "--config-file", "dbmcp.yaml", "check"]).expect("valid");

        let options = load_options(&matches).expect("the environment is readable");

        assert_eq!(options.config_files, [PathBuf::from("dbmcp.yaml")]);
        assert_eq!(matches.get_one::<String>("store").map(String::as_str), Some("a.db"));
        assert_eq!(matches.subcommand_name(), Some("check"));
    }

    #[test]
    fn a_load_flag_after_a_subcommand_is_refused() {
        let error = extended(&["check", "--config-file", "dbmcp.yaml"]).expect_err("refused");

        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
    }

    #[test]
    fn a_build_may_name_its_own_struct_arguments() {
        #[derive(clap::Args)]
        struct Arguments {
            #[arg(long)]
            store: Option<String>,
        }

        Arguments::augment_args(command("dbmcp-build", "1.2.3", None)).debug_assert();
    }
}

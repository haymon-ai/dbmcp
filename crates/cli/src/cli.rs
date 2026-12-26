//! The clap command and its conversion into [`LoadOptions`].

use clap::{Arg, ArgAction, ArgMatches, CommandFactory, FromArgMatches};
use dbmcp_config::LoadOptions;

use crate::args::Arguments;
use crate::error::{Error, ErrorKind};

/// What the command line asks for.
#[derive(Debug)]
pub enum Invocation {
    /// Serve the config.
    Serve(LoadOptions),
    /// Check the config, then exit (`--check`).
    Check(LoadOptions),
}

/// Builds the clap command for the binary `name` at `version`.
///
/// It has no `--check`, which only [`parse`] knows: [`load_options`] could not
/// return it, and a build that missed it would serve.
///
/// A build may add its own arguments and subcommands. clap reports a clash with a
/// dbmcp flag in debug builds only, so test with [`clap::Command::debug_assert`].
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
/// assert_eq!(matches.subcommand_name(), Some("check"));
/// # Ok::<(), dbmcp_cli::Error>(())
/// ```
#[must_use]
pub fn command(name: &'static str, version: &'static str, about: Option<&'static str>) -> clap::Command {
    Arguments::command().name(name).version(version).about(about)
}

/// Builds the loader inputs from the matches of a [`command`] and the process.
///
/// Pass the top-level matches: a subcommand's lack the dbmcp flags.
///
/// # Errors
///
/// Returns an error if the process environment cannot be read.
pub fn load_options(matches: &ArgMatches) -> Result<LoadOptions, Error> {
    let arguments = Arguments::from_arg_matches(matches).map_err(ErrorKind::Arguments)?;
    Ok(arguments.load_options().map_err(ErrorKind::from)?)
}

/// Parses the process's CLI arguments.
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
) -> Result<Option<Invocation>, Error> {
    let check = Arg::new("check")
        .long("check")
        .action(ArgAction::SetTrue)
        .help("Check the config, then exit; connects to no database");
    match command(name, version, about).arg(check).try_get_matches() {
        Ok(matches) => {
            let options = load_options(&matches)?;
            Ok(Some(if matches.get_flag("check") {
                Invocation::Check(options)
            } else {
                Invocation::Serve(options)
            }))
        }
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
    use clap::{Args as _, Command};

    use super::command;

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

    #[test]
    fn a_load_flag_after_a_subcommand_is_refused() {
        let error = command("dbmcp-build", "1.2.3", None)
            .subcommand(Command::new("check"))
            .try_get_matches_from(["dbmcp-build", "check", "--config-file", "dbmcp.yaml"])
            .expect_err("refused");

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

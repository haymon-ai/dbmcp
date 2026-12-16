//! The [`App`] builder and its entry point, [`App::run`].

use std::process::ExitCode;

use bon::Builder;
use dbmcp_config::LoadOptions;
use dbmcp_types::LogLevel;
use tracing::warn;

use crate::answer;
use crate::error::{Error, ErrorKind};
use crate::{lifecycle, logging};

/// One dbmcp process, composed in code.
///
/// A binary names and describes itself, then calls [`App::run`] from
/// `main`, passing its own `env!("CARGO_PKG_NAME")`, `env!("CARGO_PKG_VERSION")`,
/// `env!("CARGO_PKG_DESCRIPTION")` and `env!("CARGO_PKG_HOMEPAGE")`:
///
/// ```no_run
/// use dbmcp_app::App;
///
/// fn main() -> std::process::ExitCode {
///     App::builder("dbmcp", "1.0.0")
///         .description("The privacy first MCP server for SQL databases.")
///         .homepage("https://dbmcp.haymon.ai")
///         .build()
///         .run()
/// }
/// ```
///
/// Protection settings (read-only, privacy, TLS, SSH host keys) come only
/// from the config. No member here changes them.
#[derive(Builder, Debug)]
pub struct App {
    /// The binary's name, for `--help`, `--version` and the MCP `serverInfo.name`:
    /// the caller's `env!("CARGO_PKG_NAME")`.
    #[builder(start_fn)]
    pub(crate) name: &'static str,

    /// The binary's version, for `--version`: the caller's `env!("CARGO_PKG_VERSION")`.
    #[builder(start_fn)]
    pub(crate) version: &'static str,

    /// The server's description, for `--help` and the MCP handshake: the caller's `env!("CARGO_PKG_DESCRIPTION")`.
    pub(crate) description: &'static str,

    /// The server's website in the MCP handshake: the caller's `env!("CARGO_PKG_HOMEPAGE")`.
    pub(crate) homepage: &'static str,
}

impl App {
    /// Runs the whole process until shutdown.
    ///
    /// Parses the command line, starts the Tokio runtime, loads the config
    /// and serves.
    ///
    /// Call it from a synchronous `main`, outside any runtime. A failure is
    /// reported here (stderr, and the stdio handshake when a client waits),
    /// so the returned code is all the binary has left to do. A global
    /// tracing subscriber that is already installed is kept.
    ///
    /// # Panics
    ///
    /// Panics if the Tokio runtime cannot be built.
    pub fn run(self) -> ExitCode {
        let options = match dbmcp_cli::parse(self.name, self.version, self.description) {
            Ok(Some(options)) => options,
            Ok(None) => return ExitCode::SUCCESS,
            Err(error) => {
                let (class, problem) = error.client_report();
                answer::report_early(class, problem, &error.to_string());
                return error.exit_code();
            }
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("failed to build the Tokio runtime");
        let result = runtime.block_on(self.start(&options));
        // Tokio cannot cancel its blocking stdin read, so a signal-ended stdio
        // session would otherwise hang here until stdin closes.
        runtime.shutdown_background();
        match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                answer::report(&error);
                ExitCode::FAILURE
            }
        }
    }

    /// Loads the config, starts tracing, then serves until shutdown.
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration cannot be loaded or fails
    /// validation, and every error of [`lifecycle::serve`].
    async fn start(self, options: &LoadOptions) -> Result<(), Error> {
        let loaded = dbmcp_config::load(options);
        // The log level is a setting, so logging starts once loading is done;
        // a failed load logs its warnings at the default level.
        let (log_level, warnings) = match &loaded {
            Ok(loaded) => (loaded.log_level, &loaded.warnings),
            Err(error) => (LogLevel::default(), &error.warnings),
        };
        logging::init(log_level);
        for warning in warnings {
            warn!("{warning}");
        }
        let config = loaded.map_err(ErrorKind::from)?.config;
        Ok(lifecycle::serve(&self, &config).await?)
    }
}

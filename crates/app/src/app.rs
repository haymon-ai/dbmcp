//! The [`App`] builder and its entry point, [`App::run`].

use std::process::ExitCode;

use bon::Builder;
use dbmcp_config::LoadOptions;
use dbmcp_types::LogLevel;
use tracing::warn;

use crate::answer::{self, Answer};
use crate::error::ErrorKind;
use crate::{lifecycle, logging};

/// One dbmcp process, named by the binary's Cargo metadata.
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
#[derive(Builder, Debug)]
pub struct App {
    /// For `--help`, `--version` and `serverInfo`.
    #[builder(start_fn)]
    pub(crate) name: &'static str,

    /// For `--version` and `serverInfo`.
    #[builder(start_fn)]
    pub(crate) version: &'static str,

    /// For `--help` and `serverInfo`.
    pub(crate) description: &'static str,

    /// For `serverInfo`.
    pub(crate) homepage: &'static str,
}

impl App {
    /// Runs the process until shutdown; call it from a synchronous `main`.
    ///
    /// It reports a failure itself (stderr, stdio handshake), so only the exit code is left.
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
                Answer::new(&error, None).send();
                ExitCode::FAILURE
            }
        }
    }

    /// Loads the config, starts tracing, then serves.
    async fn start(self, options: &LoadOptions) -> Result<(), ErrorKind> {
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
        let config = loaded?.config;
        lifecycle::serve(&self, &config).await
    }
}

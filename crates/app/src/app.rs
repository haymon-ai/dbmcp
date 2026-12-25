//! The [`App`] builder and its entry point, [`App::run`].

use std::process::ExitCode;
use std::sync::Arc;

use bon::Builder;
use dbmcp_config::{Document, LoadOptions, load_with};
use dbmcp_types::LogLevel;
use tokio::sync::watch;
use tracing::warn;

use crate::answer::{self, Answer};
use crate::error::ErrorKind;
use crate::extension::{self, Extension, Plugged};
use crate::reload::{Start, Watched};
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
#[builder(state_mod = builder)]
pub struct App {
    /// For `--help`, `--version` and `serverInfo`.
    #[builder(start_fn)]
    pub(crate) name: &'static str,

    /// For `--version` and `serverInfo`.
    #[builder(start_fn)]
    pub(crate) version: &'static str,

    /// In plug-in order.
    #[builder(field)]
    pub(crate) extensions: Vec<Box<dyn Plugged>>,

    /// For `--help` and `serverInfo`.
    pub(crate) description: &'static str,

    /// For `serverInfo`.
    pub(crate) homepage: &'static str,

    /// YAML read after the config files; each send reloads the config unless `hot_reload` is off.
    pub(crate) documents: Option<watch::Receiver<Vec<Document>>>,
}

impl<S: builder::State> AppBuilder<S> {
    /// Plugs in `extension`; call it once per extension.
    pub fn extension(mut self, extension: impl Extension) -> Self {
        self.extensions.push(extension::plug(extension));
        self
    }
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

    async fn start(mut self, options: &LoadOptions) -> Result<(), ErrorKind> {
        let start = self.prepare(options)?;
        lifecycle::serve(&self, start).await
    }

    /// Loads the config, starts tracing, then checks and initialises the extensions.
    fn prepare(&mut self, options: &LoadOptions) -> Result<Start, ErrorKind> {
        let schemas: Vec<_> = self.extensions.iter().map(|extension| extension.schema()).collect();
        let mut options = options.clone();
        if let Some(documents) = &mut self.documents {
            options.documents.clone_from(&documents.borrow_and_update());
        }
        let loaded = load_with(&options, &schemas);
        // The log level is a setting, so logging starts once loading is done;
        // a failed load logs its warnings at the default level.
        let (log_level, warnings) = match &loaded {
            Ok((loaded, _)) => (loaded.log_level, &loaded.warnings),
            Err(error) => (LogLevel::default(), &error.warnings),
        };
        logging::init(log_level);
        for warning in warnings {
            warn!("{warning}");
        }
        let (loaded, sections) = loaded?;
        // Read now, so an edit made after the load is seen.
        let watched = Watched::new(&loaded.files);
        let findings: Vec<String> = self
            .extensions
            .iter_mut()
            .filter_map(|extension| extension.check(&sections).err())
            .collect();
        let transport = loaded.config.transport;
        let warnings = loaded.warnings;
        let refused = |class, problems| ErrorKind::Extension {
            class,
            problems,
            transport,
            warnings: warnings.clone(),
        };
        if !findings.is_empty() {
            return Err(refused("invalid settings", findings));
        }
        let live = watch::Sender::new(Arc::new(loaded.config));
        for extension in &mut self.extensions {
            extension
                .init(live.subscribe())
                .map_err(|reason| refused("extension", vec![reason]))?;
        }
        Ok(Start {
            options,
            fragments: schemas,
            live,
            log_level: loaded.log_level,
            sections,
            watched,
            documents: self.documents.take(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Mutex;

    use dbmcp_config::Configuration;
    use dbmcp_types::Config;
    use schemars::JsonSchema;
    use serde::Deserialize;
    use tempfile::TempDir;

    use super::*;
    use crate::ExtensionInit;

    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Greeting {
        greeting: Option<GreetingSection>,
    }

    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct GreetingSection {
        text: Option<String>,
    }

    impl Configuration for Greeting {
        fn validate(&self, errors: &mut Vec<String>) {
            if self.greeting.as_ref().and_then(|section| section.text.as_deref()) == Some("") {
                errors.push("greeting.text: must not be empty".to_owned());
            }
        }
    }

    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Farewell {
        farewell: Option<u8>,
    }

    impl Configuration for Farewell {
        fn validate(&self, errors: &mut Vec<String>) {
            if self.farewell == Some(0) {
                errors.push("farewell: must not be zero".to_owned());
            }
        }
    }

    #[derive(Debug)]
    struct Parting;

    impl Extension for Parting {
        type Config = Farewell;
    }

    #[derive(Debug, Default)]
    struct Greeter {
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl Extension for Greeter {
        type Config = Greeting;

        fn init(&mut self, init: ExtensionInit<Greeting>) -> Result<(), String> {
            let text = init
                .config
                .greeting
                .and_then(|section| section.text)
                .unwrap_or_default();
            self.seen.lock().expect("lock").push(text);
            Ok(())
        }
    }

    #[derive(Debug)]
    struct Refuser;

    impl Extension for Refuser {
        type Config = ();

        fn init(&mut self, _: ExtensionInit<()>) -> Result<(), String> {
            Err("refuser: needs the http transport".to_owned())
        }
    }

    #[derive(Debug)]
    struct Witness(&'static str, Arc<Mutex<Vec<String>>>);

    impl Extension for Witness {
        type Config = ();

        fn init(&mut self, _: ExtensionInit<()>) -> Result<(), String> {
            self.1.lock().expect("lock").push(self.0.to_owned());
            Ok(())
        }
    }

    /// Keeps its live receiver.
    #[derive(Debug, Default)]
    struct Listener(Arc<Mutex<Option<watch::Receiver<Arc<Config>>>>>);

    impl Extension for Listener {
        type Config = ();

        fn init(&mut self, init: ExtensionInit<()>) -> Result<(), String> {
            *self.0.lock().expect("lock") = Some(init.live);
            Ok(())
        }
    }

    /// Prepares `app` from `yaml` beside an in-memory SQLite source.
    /// Returns the live config's sender.
    fn prepare(app: &mut App, yaml: &str) -> Result<watch::Sender<Arc<Config>>, ErrorKind> {
        let dir = TempDir::new().expect("temp dir");
        let file = dir.path().join("dbmcp.yaml");
        let base = "database:\n  backend: sqlite\n  name: \":memory:\"\n";
        fs::write(&file, format!("{base}{yaml}")).expect("write config");
        app.prepare(&LoadOptions {
            config_files: vec![file],
            working_dir: dir.path().to_path_buf(),
            ..LoadOptions::default()
        })
        .map(|start| start.live)
    }

    fn app() -> AppBuilder<builder::SetDescription<builder::SetHomepage>> {
        App::builder("dbmcp", "0.0.0")
            .homepage("https://example.invalid")
            .description("test")
    }

    #[test]
    fn an_extension_gets_its_own_section() {
        let greeter = Greeter::default();
        let seen = Arc::clone(&greeter.seen);
        let mut app = app().extension(greeter).build();

        prepare(&mut app, "greeting:\n  text: hello\n").expect("prepares");

        assert_eq!(*seen.lock().expect("lock"), ["hello"]);
    }

    #[test]
    fn an_extension_gets_the_live_config() {
        let listener = Listener::default();
        let live = Arc::clone(&listener.0);
        let mut app = app().extension(listener).build();

        let sender = prepare(&mut app, "").expect("prepares");

        let live = live.lock().expect("lock").take().expect("init ran");
        assert!(live.same_channel(&sender.subscribe()));
    }

    #[test]
    fn every_refused_section_fails_the_start_at_once() {
        let greeter = Greeter::default();
        let seen = Arc::clone(&greeter.seen);
        let mut app = app().extension(greeter).extension(Parting).build();

        let error = prepare(&mut app, "greeting:\n  text: \"\"\nfarewell: 0\n").expect_err("refused");

        assert_eq!(
            error.to_string(),
            "invalid settings: greeting.text: must not be empty; farewell: must not be zero"
        );
        assert!(seen.lock().expect("lock").is_empty(), "no extension initialises");
    }

    #[test]
    fn a_refused_init_fails_the_start_in_plug_in_order() {
        let seen = Arc::default();
        let mut app = app()
            .extension(Witness("first", Arc::clone(&seen)))
            .extension(Refuser)
            .extension(Witness("last", Arc::clone(&seen)))
            .build();

        let error = prepare(&mut app, "").expect_err("refused");

        assert_eq!(error.to_string(), "extension: refuser: needs the http transport");
        assert_eq!(*seen.lock().expect("lock"), ["first"]);
    }

    #[test]
    fn a_refused_extension_keeps_the_load_warnings() {
        let mut app = app().extension(Refuser).build();

        let error = prepare(&mut app, "  user: ${DBMCP_TEST_UNSET_VARIABLE}\n");

        let Err(ErrorKind::Extension { warnings, .. }) = error else {
            panic!("an extension refusal: {error:?}");
        };
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("DBMCP_TEST_UNSET_VARIABLE")),
            "{warnings:?}"
        );
    }
}

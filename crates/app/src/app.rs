//! [`App`] and its entry points.

use std::any::type_name;
use std::fmt;
use std::io::Write as _;
use std::panic::AssertUnwindSafe;
use std::process::ExitCode;
use std::sync::Arc;

use dbmcp_cli::Invocation;
use dbmcp_config::{Document, LoadOptions, Loaded, Sections};
use dbmcp_types::{LogLevel, Transport};
use futures_util::FutureExt as _;
use tokio::runtime::Runtime;
use tokio::sync::watch;
use tracing::warn;

use crate::announcer::Announcer;
use crate::answer;
use crate::catalog::{Catalog, Setup};
use crate::check::{self, CheckError, Drafts};
use crate::contributions::{Contributions, Contributor};
use crate::error::ErrorKind;
use crate::extension::{self, Checker, Extension, ExtensionInit, Plugged};
use crate::follower::Feed;
use crate::hub::Hub;
use crate::lifecycle::Seed;
use crate::panic;
use crate::phase::Status;
use crate::reload::{Start, Watched};
use crate::spare::Spare;
use crate::storage::{Storage, Stored};
use crate::{lifecycle, logging};

/// One dbmcp process, named by the binary's Cargo metadata.
///
/// ```no_run
/// use dbmcp_app::App;
///
/// fn main() -> std::process::ExitCode {
///     App::new("dbmcp", "1.0.0")
///         .description("The privacy first MCP server for SQL databases.")
///         .homepage("https://dbmcp.haymon.ai")
///         .run()
/// }
/// ```
#[derive(Debug)]
#[must_use]
pub struct App {
    pub(crate) name: &'static str,

    pub(crate) version: &'static str,

    pub(crate) description: Option<&'static str>,

    pub(crate) homepage: Option<&'static str>,

    pub(crate) storage: Option<Box<dyn Storage>>,

    /// Read before the storage's first load; a start on the fallback keeps it.
    revision: Option<i64>,

    catalog: Option<Attached>,

    /// In plug-in order; empty once a start moved them into [`Start::extensions`].
    extensions: Vec<Box<dyn Plugged>>,

    pub(crate) status: watch::Sender<Status>,
}

impl App {
    /// An app named `name` at `version`.
    pub fn new(name: &'static str, version: &'static str) -> Self {
        Self {
            name,
            version,
            description: None,
            homepage: None,
            storage: None,
            revision: None,
            catalog: None,
            extensions: Vec::new(),
            status: watch::Sender::new(Status::STARTING),
        }
    }

    /// For `--help` and `serverInfo`.
    pub fn description(mut self, description: &'static str) -> Self {
        self.description = Some(description);
        self
    }

    /// For `serverInfo`.
    pub fn homepage(mut self, homepage: &'static str) -> Self {
        self.homepage = Some(homepage);
        self
    }

    /// Loads YAML read after the config files from `storage`; each change
    /// reloads the config unless `hotreload` is off.
    pub fn storage(mut self, storage: impl Storage) -> Self {
        self.storage = Some(Box::new(storage));
        self
    }

    /// Serves the sources of `catalog`.
    ///
    /// A config file may then set no source setting but `privacy.model`, and one from the
    /// environment is ignored with a warning. The catalog is followed even with `hotreload` off.
    /// Telemetry counts the start with the sources whose settings are valid.
    ///
    /// A source's tunnel and privacy are set up at its first call, so a bad key shows only
    /// then. `/readyz` answers whether the last read of the catalog succeeded.
    pub fn catalog(mut self, catalog: impl Catalog) -> Self {
        self.catalog = Some(Attached(Arc::new(catalog)));
        self
    }

    /// Plugs in `extension`.
    ///
    /// # Panics
    ///
    /// Panics if an extension of the same type is plugged in already.
    pub fn extension<E: Extension>(mut self, extension: E) -> Self {
        let name = type_name::<E>();
        assert!(
            self.extensions.iter().all(|plugged| plugged.name() != name),
            "`{name}` is plugged in twice"
        );
        self.extensions.push(extension::plug(extension));
        self
    }

    /// The config schema for editors, with every plugged extension's sections in order.
    ///
    /// # Panics
    ///
    /// Panics as [`dbmcp_config::schema`] does.
    #[must_use]
    pub fn config_schema(&self, id: &str, title: &str) -> serde_json::Value {
        dbmcp_config::schema(id, title, &self.fragments())
    }

    fn fragments(&self) -> Vec<serde_json::Value> {
        self.extensions.iter().map(|extension| extension.schema()).collect()
    }

    /// Checks the config of `options` without serving it.
    ///
    /// Loads it with the [`storage`](App::storage)'s documents and runs each
    /// extension's [`Configuration::validate`](crate::Configuration::validate) and
    /// [`Configuration::validate_with`](crate::Configuration::validate_with).
    /// It runs no [`Extension::init`], connects to nothing and loads no NER model,
    /// so a start can still fail on those. It refuses a model whose files are
    /// missing, and a non-loopback bind no extension's sections authenticate.
    ///
    /// Warnings are returned in [`Loaded::warnings`], not logged. A [`catalog`](App::catalog) is not read.
    ///
    /// # Errors
    ///
    /// Why the config would be refused.
    ///
    /// # Panics
    ///
    /// Panics outside a Tokio runtime, or if a `validate` or `validate_with` does.
    pub async fn check(&self, mut options: LoadOptions) -> Result<(Loaded, Sections), CheckError> {
        let documents = match &self.storage {
            Some(storage) => storage.load().await.map_err(CheckError::Storage)?,
            None => std::mem::take(&mut options.documents),
        };
        options.catalog = self.catalog.is_some();
        Drafts::new(options, self.fragments(), self.checkers())
            .check(documents)
            .await
    }

    fn checkers(&self) -> Vec<Checker> {
        self.extensions.iter().map(|extension| extension.checker()).collect()
    }

    /// Parses the command line, then runs the process as [`App::run_with`] does.
    ///
    /// With `--check` it prints the result of [`App::check`] instead.
    ///
    /// # Panics
    ///
    /// Panics if the Tokio runtime cannot be built.
    pub fn run(self) -> ExitCode {
        panic::hook();
        match dbmcp_cli::parse(self.name, self.version, self.description) {
            Ok(Some(Invocation::Serve(options))) => self.run_with(options),
            Ok(Some(Invocation::Check(options))) => {
                let runtime = runtime();
                let checked = runtime.block_on(self.check(options));
                runtime.shutdown_background();
                check::report(&checked)
            }
            Ok(None) => ExitCode::SUCCESS,
            // No client waits for a check's answer.
            Err(error) if std::env::args_os().any(|arg| arg == "--check") => {
                let _ = writeln!(std::io::stderr(), "{error}");
                error.exit_code()
            }
            Err(error) => {
                let (class, problem) = error.client_report();
                answer::report_early(class, problem, &error.to_string());
                error.exit_code()
            }
        }
    }

    /// Runs the process from `options` until shutdown; call it from a synchronous `main`.
    ///
    /// For a build that extends [`command`](crate::command); it reports its own parse and
    /// [`load_options`](crate::load_options) failures, which a stdio client never sees.
    /// A [`storage`](App::storage) replaces [`LoadOptions::documents`].
    ///
    /// It reports a failure itself (stderr, stdio handshake), so only the exit code is left.
    /// A panic is reported by its location only: its message may quote values.
    ///
    /// # Panics
    ///
    /// Panics if the Tokio runtime cannot be built.
    pub fn run_with(self, options: LoadOptions) -> ExitCode {
        let runtime = runtime();
        let code = runtime.block_on(self.serve(options));
        // Tokio cannot cancel its blocking stdin read, so a signal-ended stdio
        // session would otherwise hang here until stdin closes.
        runtime.shutdown_background();
        code
    }

    /// Runs the process as [`App::run_with`] does, in the caller's Tokio runtime.
    ///
    /// End that runtime with [`Runtime::shutdown_background`], or a signal-ended stdio session
    /// hangs until stdin closes. A dropped future stops at once: no drain, close or flush.
    ///
    /// A tracing subscriber the caller installed is kept; it must turn off the `rmcp`,
    /// `sqlparser`, `sqlx::query` and `sqlx::postgres::notice` targets, which log user SQL,
    /// values and client strings.
    ///
    /// # Panics
    ///
    /// Panics outside a Tokio runtime.
    pub async fn serve(mut self, options: LoadOptions) -> ExitCode {
        panic::hook();
        // The future owns the app, so a storage, catalog or extension drops inside the runtime.
        // The lifecycle answered a failure itself.
        match lifecycle::run(&mut self, options).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        }
    }

    /// The storage's fallback documents; `None` without a storage or a fallback.
    ///
    /// A panic in it counts as `None`; its payload may quote values, so it is dropped unread.
    pub(crate) async fn fallback(&self) -> Option<Vec<Document>> {
        let storage = self.storage.as_ref()?;
        // Called inside the future, so a panic before it returns its future is caught too.
        AssertUnwindSafe(async { storage.fallback().await })
            .catch_unwind()
            .await
            .ok()
            .flatten()
    }

    /// Loads the storage and the config, then starts tracing.
    ///
    /// `left`: why the newest stored documents failed; the storage's fallback is then in `options`.
    pub(crate) async fn load(
        &mut self,
        mut options: LoadOptions,
        left: Option<&'static str>,
    ) -> Result<Initialise, ErrorKind> {
        options.catalog = self.catalog.is_some();
        if left.is_none()
            && let Some(storage) = &self.storage
        {
            // Before the load, so a change during it is seen at the next poll.
            self.revision = storage.revision().await.ok();
            options.documents = storage.load().await.map_err(ErrorKind::Storage)?;
        }
        let documents = std::mem::take(&mut options.documents);
        let drafts = Drafts::new(options, self.fragments(), self.checkers());
        let loaded = drafts.read(documents.clone(), true).await;
        // The log level is a setting, so logging starts once loading is done;
        // a failed load logs its warnings at the default level.
        let (log_level, warnings) = match &loaded {
            Ok((loaded, _)) => (loaded.log_level, &loaded.warnings),
            Err(error) => (LogLevel::default(), &error.warnings),
        };
        logging::init(log_level);
        if let Some(left) = left {
            warn!(
                left,
                "the newest stored config failed to start; starting with the storage's fallback"
            );
        }
        for warning in warnings {
            warn!("{warning}");
        }
        let (loaded, sections) = loaded?;
        // Read now, so an edit made after the load is seen.
        let watched = Watched::new(&loaded.files);
        Ok(Initialise {
            drafts,
            documents,
            loaded,
            sections,
            watched,
            left,
        })
    }

    /// Checks the extensions' sections, then initialises the extensions in
    /// plug-in order and reads what they contribute.
    pub(crate) async fn initialise(&mut self, init: Initialise) -> Result<(Start, Seed, Contributions), ErrorKind> {
        let Initialise {
            drafts,
            documents,
            loaded,
            sections,
            watched,
            left,
        } = init;
        let (loaded, sections) = drafts.judge(loaded, sections).await?;
        let warnings = loaded.warnings;
        let refused = |class, problems| ErrorKind::Refused {
            class,
            problems,
            warnings: warnings.clone(),
        };
        let unkept: Vec<String> = self
            .extensions
            .iter_mut()
            .filter_map(|extension| extension.check(&sections, &loaded.config).err())
            .collect();
        if !unkept.is_empty() {
            return Err(refused("invalid settings", unkept));
        }
        let live = watch::Sender::new(Arc::new(loaded.config));
        let spare = Spare::new(
            loaded.entries.model(),
            self.catalog.is_some(),
            !loaded.broken.is_empty(),
        );
        let entries = watch::Sender::new(Arc::new(loaded.entries));
        let reloads = watch::Sender::new(None);
        let (announcer, tool_changes) = Announcer::new();
        let init = || ExtensionInit {
            config: (),
            global: live.borrow().clone(),
            live: live.subscribe(),
            drafts: drafts.clone(),
            entries: entries.subscribe(),
            announcer: announcer.clone(),
        };
        let mut hub = Hub::default();
        let mut contributors = Vec::with_capacity(self.extensions.len());
        for extension in &mut self.extensions {
            let name = extension.name();
            // The payload may quote values, so it is dropped unread; the name tells which one.
            let contributor = AssertUnwindSafe(extension.init(init(), &mut hub))
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Err(format!("`{name}` panicked in init")))
                .map_err(|reason| refused("extension", vec![reason]))?;
            contributors.push(contributor);
        }
        let contributions: Contributions = contributors.into_iter().map(Contributor::read).collect();
        let seed = Seed {
            spare,
            broken: loaded.broken,
            feed: self.catalog.take().map(|Attached(catalog)| Feed {
                catalog,
                setup: Setup::FirstCall,
            }),
            entries,
            tool_changes,
        };
        let start = Start {
            drafts,
            live,
            reloads,
            log_level: loaded.log_level,
            sections,
            extensions: std::mem::take(&mut self.extensions),
            watched,
            stored: Stored::new(self.storage.take(), documents, self.revision).fell_back(left),
        };
        Ok((start, seed, contributions))
    }
}

/// What [`App::catalog`] was given; a [`Catalog`] need not implement `Debug`.
struct Attached(Arc<dyn Catalog>);

impl fmt::Debug for Attached {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Attached").finish_non_exhaustive()
    }
}

/// What [`App::load`] read, for [`App::initialise`].
pub(crate) struct Initialise {
    drafts: Drafts,
    documents: Vec<Document>,
    loaded: Loaded,
    sections: Sections,
    watched: Watched,
    left: Option<&'static str>,
}

impl Initialise {
    pub(crate) const fn transport(&self) -> Transport {
        self.loaded.config.transport
    }
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to build the Tokio runtime")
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
    use crate::phase::Phase;
    use crate::storage::BoxFuture;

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

        async fn init(&mut self, init: ExtensionInit<Greeting>, _: &mut Hub) -> Result<(), String> {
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

        async fn init(&mut self, _: ExtensionInit<()>, _: &mut Hub) -> Result<(), String> {
            Err("refuser: needs the http transport".to_owned())
        }
    }

    #[derive(Debug)]
    struct Witness(&'static str, Arc<Mutex<Vec<String>>>);

    impl Extension for Witness {
        type Config = ();

        async fn init(&mut self, _: ExtensionInit<()>, _: &mut Hub) -> Result<(), String> {
            self.1.lock().expect("lock").push(self.0.to_owned());
            Ok(())
        }
    }

    #[derive(Debug, Default)]
    struct Listener(Arc<Mutex<Option<ExtensionInit<()>>>>);

    impl Extension for Listener {
        type Config = ();

        async fn init(&mut self, init: ExtensionInit<()>, _: &mut Hub) -> Result<(), String> {
            *self.0.lock().expect("lock") = Some(init);
            Ok(())
        }
    }

    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Webhook {
        webhook: Option<bool>,
    }

    impl Configuration for Webhook {
        fn validate_with(&self, global: &Config, errors: &mut Vec<String>) {
            if self.webhook.is_some() && global.transport != Transport::Http {
                errors.push("webhook: needs transport: http".to_owned());
            }
        }
    }

    #[derive(Debug)]
    struct Webhooks;

    impl Extension for Webhooks {
        type Config = Webhook;
    }

    const WEBHOOK: &str = "webhook: true\n";

    const HTTP_WEBHOOK: &str = "transport: http\nwebhook: true\n";

    #[test]
    fn config_schema_names_each_extensions_sections_in_plug_in_order() {
        let app = App::new("ee", "1.0.0").extension(Parting).extension(Greeter::default());
        let schema = app.config_schema("https://example.com/ee.schema.json", "ee config file");
        let names: Vec<&String> = schema["properties"].as_object().expect("properties").keys().collect();
        assert_eq!(names[names.len() - 2..], ["farewell", "greeting"]);
    }

    #[test]
    fn a_failed_start_ends_in_the_failed_phase() {
        let mut app = app();
        let status = app.status.subscribe();
        let mut options = LoadOptions::default();
        options.config_files = vec!["/nonexistent/dbmcp.yaml".into()];

        let ended = runtime().block_on(lifecycle::run(&mut app, options));

        assert!(ended.is_err());
        assert_eq!(status.borrow().phase(), Phase::Failed);
    }

    fn prepare(app: &mut App, yaml: &str) -> Result<watch::Sender<Arc<Config>>, ErrorKind> {
        start(app, yaml).map(|start| start.live)
    }

    const SQLITE: &str = "database:\n  backend: sqlite\n  name: ':memory:'\n";

    fn start(app: &mut App, yaml: &str) -> Result<Start, ErrorKind> {
        let dir = TempDir::new().expect("temp dir");
        let file = dir.path().join("dbmcp.yaml");
        fs::write(&file, format!("{SQLITE}{yaml}")).expect("write config");
        let mut options = LoadOptions::default();
        options.config_files = vec![file];
        options.working_dir = dir.path().to_path_buf();
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("runtime builds")
            .block_on(load_and_initialise(app, options))
            .map(|(start, _)| start)
    }

    async fn load_and_initialise(app: &mut App, options: LoadOptions) -> Result<(Start, Seed), ErrorKind> {
        let init = app.load(options, None).await?;
        let (start, seed, _) = app.initialise(init).await?;
        Ok((start, seed))
    }

    fn app() -> App {
        App::new("dbmcp", "0.0.0")
            .homepage("https://example.invalid")
            .description("test")
    }

    fn stored(id: &str) -> watch::Receiver<Vec<Document>> {
        let text = format!("sources:\n  {id}:\n    database:\n      backend: sqlite\n      name: ':memory:'\n");
        watch::Sender::new(vec![Document::new("stored.yaml", text)]).subscribe()
    }

    #[test]
    fn a_storage_adds_its_documents_to_the_start_config() {
        let mut app = app().storage(stored("crm"));

        let live = prepare(&mut app, "").expect("the start succeeds");

        let ids: Vec<_> = live.borrow().sources.iter().map(|source| source.id.clone()).collect();
        assert_eq!(ids, ["crm"]);
    }

    const BROKEN: &str = "    database:\n      port: abc\n";

    #[test]
    fn a_start_serves_beside_a_broken_source_that_a_check_refuses() {
        let yaml = format!(
            "sources:\n  sales:\n    database:\n      backend: sqlite\n      name: ':memory:'\n  hr:\n{BROKEN}"
        );
        let mut options = LoadOptions::default();
        options.documents = vec![Document::new("dbmcp.yaml", yaml)];

        let error = runtime()
            .block_on(app().check(options.clone()))
            .expect_err("a check is strict");
        assert!(error.to_string().contains("sources.hr.database.port"), "{error}");

        let (start, seed) = runtime()
            .block_on(load_and_initialise(&mut app(), options))
            .expect("the start goes on");
        assert_eq!(start.live.borrow().sources.len(), 1);
        assert_eq!(seed.broken[0].id, "hr");
    }

    #[test]
    fn a_config_whose_every_source_is_broken_fails_the_start_with_its_warnings() {
        let yaml =
            format!("database:\n  user: ${{DBMCP_TEST_UNSET_VARIABLE}}\nsources:\n  hr:\n{BROKEN}  crm:\n{BROKEN}");
        let mut options = LoadOptions::default();
        options.documents = vec![Document::new("dbmcp.yaml", yaml)];

        let started = runtime().block_on(load_and_initialise(&mut app(), options));

        let Err(ErrorKind::Refused {
            class,
            problems,
            warnings,
        }) = started
        else {
            panic!("no source is valid");
        };
        assert_eq!(class, "invalid settings");
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(warnings[0].reason.contains("DBMCP_TEST_UNSET_VARIABLE"), "{warnings:?}");
    }

    #[tokio::test]
    async fn an_entry_can_be_checked_without_serving_or_reading_the_catalog() {
        let app = app().catalog(crate::follower::tests::Fake::default());
        let mut options = LoadOptions::default();
        options.documents = vec![Document::new("dbmcp.yaml", "privacy:\n  model: /nonexistent/ner\n")];
        let error = app
            .check(options.clone())
            .await
            .expect_err("a catalog's sources need the model");
        assert!(matches!(error, CheckError::Model { .. }), "{error:?}");

        let model = model_files();
        let yaml = format!("privacy:\n  model: '{}'\n", model.path().display());
        options.documents = vec![Document::new("dbmcp.yaml", yaml)];

        let (loaded, _) = app.check(options.clone()).await.expect("the config is valid");
        let entries = loaded.entries;
        let checked = |entry| entries.check("crm", &entry, &std::collections::BTreeMap::new());

        let (source, _) =
            checked(serde_json::json!({ "database": { "backend": "sqlite", "name": ":memory:" } })).expect("valid");
        assert!(source.privacy.expect("on by default").model.is_some());
        checked(serde_json::json!({ "database": { "port": "x" } })).expect_err("invalid");

        options.documents = vec![Document::new("dbmcp.yaml", SQLITE)];
        let error = app.check(options).await.expect_err("sources belong in the catalog");
        assert!(error.to_string().contains("database.backend"), "{error}");
    }

    fn model_files() -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        crate::check::model_files(dir.path());
        dir
    }

    #[test]
    fn a_check_refuses_a_model_the_start_would_load_whose_files_are_missing() {
        let error = checked(&app(), "privacy:\n  model: /nonexistent/ner\n").expect_err("the full mode loads it");
        assert!(
            error
                .to_string()
                .starts_with("privacy.model: NER model load failed: config.json: "),
            "{error}"
        );

        checked(&app(), "privacy:\n  mode: none\n  model: /nonexistent/ner\n").expect("no model is loaded");
        let model = model_files();
        checked(&app(), &format!("privacy:\n  model: '{}'\n", model.path().display())).expect("every file is there");
    }

    #[derive(Debug)]
    struct Unreachable;

    impl Storage for Unreachable {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            Box::pin(async { Err("store unreachable".to_owned()) })
        }

        fn revision(&self) -> BoxFuture<'_, Result<i64, String>> {
            Box::pin(async { Err("store unreachable".to_owned()) })
        }
    }

    /// Records the order of its `revision` and `load` calls.
    #[derive(Debug, Default)]
    struct Ordered(Arc<Mutex<Vec<&'static str>>>);

    impl Storage for Ordered {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            self.0.lock().expect("calls lock").push("load");
            Box::pin(async { Ok(Vec::new()) })
        }

        fn revision(&self) -> BoxFuture<'_, Result<i64, String>> {
            self.0.lock().expect("calls lock").push("revision");
            Box::pin(async { Ok(1) })
        }
    }

    #[test]
    fn a_start_reads_the_revision_before_the_documents() {
        let storage = Ordered::default();
        let calls = Arc::clone(&storage.0);
        let mut app = app().storage(storage);

        let start = start(&mut app, "").expect("starts");

        assert_eq!(*calls.lock().expect("calls lock"), ["revision", "load"]);
        assert_eq!(start.stored.revision(), Some(1));
    }

    #[test]
    fn a_failed_storage_load_fails_the_start() {
        let witness = Arc::new(Mutex::new(Vec::new()));
        let mut app = app()
            .storage(Unreachable)
            .extension(Witness("first", Arc::clone(&witness)));

        let error = prepare(&mut app, "").expect_err("the start fails");

        assert!(
            matches!(&error, ErrorKind::Storage(reason) if reason == "store unreachable"),
            "{error:?}"
        );
        assert!(witness.lock().expect("lock").is_empty(), "no extension initialised");
    }

    #[test]
    fn an_extension_gets_its_own_section() {
        let greeter = Greeter::default();
        let seen = Arc::clone(&greeter.seen);
        let mut app = app().extension(greeter);

        prepare(&mut app, "greeting:\n  text: hello\n").expect("prepares");

        assert_eq!(*seen.lock().expect("lock"), ["hello"]);
    }

    #[test]
    fn an_extension_gets_the_live_config() {
        let listener = Listener::default();
        let kept = Arc::clone(&listener.0);
        let mut app = app().extension(listener);

        let live = prepare(&mut app, "").expect("prepares");

        let init = kept.lock().expect("lock").take().expect("init ran");
        assert!(init.live.same_channel(&live.subscribe()));
    }

    /// Set for the child that runs [`the_lifecycle_serves_then_stops_on_a_signal`].
    #[cfg(unix)]
    const LIFECYCLE_CHILD: &str = "DBMCP_APP_LIFECYCLE_CHILD";

    /// Only a signal stops a start cleanly, so the test runs again as a child that signals itself.
    #[cfg(unix)]
    #[test]
    fn the_lifecycle_serves_then_stops_on_a_signal() {
        use std::process::Command;
        use std::time::Duration;

        if std::env::var_os(LIFECYCLE_CHILD).is_none() {
            let output = dbmcp_testing::process::rerun("app::tests::the_lifecycle_serves_then_stops_on_a_signal")
                .env(LIFECYCLE_CHILD, "1")
                .env("DO_NOT_TRACK", "1")
                .output()
                .expect("child runs");
            dbmcp_testing::process::assert_one_passed(&output);
            return;
        }
        let mut app = app();
        let status = app.status.subscribe();
        let yaml = format!("transport: http\nhttp:\n  port: 0\n{SQLITE}");
        let mut options = LoadOptions::default();
        options.documents = vec![Document::new("dbmcp.yaml", yaml)];
        let mut serving = status.clone();
        let stop = async {
            serving
                .wait_for(|now| now.phase().serves())
                .await
                .expect("the app lives");
            let signalled = Command::new("kill")
                .args(["-TERM", &std::process::id().to_string()])
                .status()
                .expect("kill runs");
            assert!(signalled.success());
        };

        let (ended, ()) = runtime().block_on(async {
            tokio::time::timeout(Duration::from_secs(20), async {
                tokio::join!(lifecycle::run(&mut app, options), stop)
            })
            .await
            .expect("the app stops in time")
        });

        assert!(ended.is_ok(), "the start ends cleanly");
        assert_eq!(status.borrow().phase(), Phase::Stopped);
    }

    #[test]
    fn run_with_starts_from_the_given_options() {
        let greeter = Greeter::default();
        let seen = Arc::clone(&greeter.seen);
        let mut options = LoadOptions::default();
        // Over HTTP a failed start leaves stdin and stdout alone.
        let yaml = "transport: http\ndatabase:\n  backend: sqlite\n  name: ':memory:'\ngreeting:\n  text: hello\n";
        options.documents = vec![Document::new("dbmcp.yaml", yaml)];

        let code = app().extension(greeter).extension(Refuser).run_with(options);

        assert_eq!(code, ExitCode::FAILURE);
        assert_eq!(*seen.lock().expect("lock"), ["hello"]);
    }

    #[test]
    fn serve_runs_in_the_callers_runtime() {
        let mut options = LoadOptions::default();
        options.documents = vec![Document::new("dbmcp.yaml", format!("transport: http\n{SQLITE}"))];
        // A runtime built inside this one would panic.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime builds");

        let code = runtime.block_on(app().extension(Refuser).serve(options));

        assert_eq!(code, ExitCode::FAILURE);
    }

    #[test]
    fn every_refused_section_fails_the_start_at_once() {
        let greeter = Greeter::default();
        let seen = Arc::clone(&greeter.seen);
        let mut app = app().extension(greeter).extension(Parting);

        let error = prepare(&mut app, "greeting:\n  text: \"\"\nfarewell: 0\n").expect_err("refused");

        assert_eq!(
            error.to_string(),
            "invalid settings: greeting.text: must not be empty; farewell: must not be zero"
        );
        assert!(seen.lock().expect("lock").is_empty(), "no extension initialises");
    }

    #[test]
    fn a_section_refused_by_the_global_config_fails_the_start() {
        let seen = Arc::default();
        let mut witnessed = app()
            .extension(Witness("witness", Arc::clone(&seen)))
            .extension(Webhooks);

        let error = prepare(&mut witnessed, WEBHOOK).expect_err("refused");

        assert_eq!(error.to_string(), "invalid settings: webhook: needs transport: http");
        assert!(seen.lock().expect("lock").is_empty(), "no extension initialises");
        prepare(&mut app().extension(Webhooks), HTTP_WEBHOOK).expect("http serves it");
    }

    #[test]
    fn a_refused_init_fails_the_start_in_plug_in_order() {
        let seen = Arc::default();
        let last = Listener::default();
        let kept = Arc::clone(&last.0);
        let mut app = app()
            .extension(Witness("first", Arc::clone(&seen)))
            .extension(Refuser)
            .extension(last);

        let error = prepare(&mut app, "").expect_err("refused");

        assert_eq!(error.to_string(), "extension: refuser: needs the http transport");
        assert_eq!(*seen.lock().expect("lock"), ["first"]);
        assert!(kept.lock().expect("lock").is_none(), "no later extension initialises");
    }

    #[test]
    fn a_refused_extension_keeps_the_load_warnings() {
        let mut app = app().extension(Refuser);

        let error = prepare(&mut app, "  user: ${DBMCP_TEST_UNSET_VARIABLE}\n");

        let Err(ErrorKind::Refused { warnings, .. }) = error else {
            panic!("an extension refusal: {error:?}");
        };
        assert!(
            warnings
                .iter()
                .any(|warning| warning.reason.contains("DBMCP_TEST_UNSET_VARIABLE")),
            "{warnings:?}"
        );
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Badge(u8);

    #[derive(Debug)]
    struct Issuer;

    impl Extension for Issuer {
        type Config = ();

        async fn init(&mut self, _: ExtensionInit<()>, hub: &mut Hub) -> Result<(), String> {
            tokio::task::yield_now().await;
            hub.provide(Badge(7))
        }
    }

    #[derive(Debug)]
    struct Forger;

    impl Extension for Forger {
        type Config = ();

        async fn init(&mut self, _: ExtensionInit<()>, hub: &mut Hub) -> Result<(), String> {
            hub.provide(Badge(8))
        }
    }

    #[derive(Debug, Default)]
    struct Gate(Arc<Mutex<Option<Badge>>>);

    impl Extension for Gate {
        type Config = ();

        async fn init(&mut self, _: ExtensionInit<()>, hub: &mut Hub) -> Result<(), String> {
            let badge = hub.require::<Badge>()?;
            *self.0.lock().expect("lock") = Some(badge);
            Ok(())
        }
    }

    #[test]
    fn an_extension_gets_what_an_earlier_one_provides() {
        let gate = Gate::default();
        let kept = Arc::clone(&gate.0);
        let mut app = app().extension(Issuer).extension(gate);

        prepare(&mut app, "").expect("prepares");

        assert_eq!(*kept.lock().expect("lock"), Some(Badge(7)));
    }

    #[derive(Debug)]
    struct Faulty;

    impl Extension for Faulty {
        type Config = ();

        async fn init(&mut self, _: ExtensionInit<()>, _: &mut Hub) -> Result<(), String> {
            tokio::task::yield_now().await;
            panic!("faulty");
        }
    }

    #[test]
    fn a_panicking_init_fails_the_start_naming_the_extension() {
        let seen = Arc::default();
        let mut app = app().extension(Faulty).extension(Witness("last", Arc::clone(&seen)));

        let error = prepare(&mut app, "").expect_err("refused");

        assert_eq!(
            error.to_string(),
            "extension: `dbmcp_app::app::tests::Faulty` panicked in init"
        );
        assert!(seen.lock().expect("lock").is_empty(), "no later extension initialises");
    }

    #[test]
    fn a_missing_requirement_fails_the_start_and_runs_no_later_init() {
        let seen = Arc::default();
        let mut app = app()
            .extension(Gate::default())
            .extension(Witness("last", Arc::clone(&seen)))
            .extension(Issuer);

        let error = prepare(&mut app, "").expect_err("refused");

        assert_eq!(
            error.to_string(),
            "extension: `dbmcp_app::app::tests::Gate` requires `dbmcp_app::app::tests::Badge`; \
             plug its provider in before `dbmcp_app::app::tests::Gate`"
        );
        assert!(seen.lock().expect("lock").is_empty());
    }

    #[derive(Debug, Default)]
    struct Usher(Arc<Mutex<Vec<Option<Badge>>>>);

    impl Extension for Usher {
        type Config = ();

        async fn init(&mut self, _: ExtensionInit<()>, hub: &mut Hub) -> Result<(), String> {
            self.0.lock().expect("lock").push(hub.get::<Badge>());
            hub.provide(Badge(3))?;
            self.0.lock().expect("lock").push(hub.get::<Badge>());
            Ok(())
        }
    }

    #[test]
    fn an_extension_starts_without_a_type_it_only_asks_for() {
        let usher = Usher::default();
        let kept = Arc::clone(&usher.0);
        let mut app = app().extension(usher);

        prepare(&mut app, "").expect("prepares");

        assert_eq!(*kept.lock().expect("lock"), [None, Some(Badge(3))]);
    }

    #[test]
    #[should_panic(expected = "`dbmcp_app::app::tests::Refuser` is plugged in twice")]
    fn an_extension_plugged_in_twice_panics_naming_it() {
        let _ = app().extension(Refuser).extension(Parting).extension(Refuser);
    }

    #[test]
    fn a_type_provided_twice_fails_the_start_naming_both_extensions() {
        let mut app = app().extension(Issuer).extension(Forger);

        let error = prepare(&mut app, "").expect_err("refused");

        assert_eq!(
            error.to_string(),
            "extension: `dbmcp_app::app::tests::Forger` provides `dbmcp_app::app::tests::Badge`, \
             which `dbmcp_app::app::tests::Issuer` already provides"
        );
    }

    #[derive(Debug, Default)]
    struct Doorman {
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl Extension for Doorman {
        type Config = Greeting;

        async fn init(&mut self, _: ExtensionInit<Greeting>, _: &mut Hub) -> Result<(), String> {
            self.seen.lock().expect("lock").push("init".to_owned());
            Ok(())
        }

        fn authenticates(config: &Greeting) -> bool {
            config.greeting.is_some()
        }
    }

    const EXPOSED: &str = "transport: http\nhttp:\n  host: 0.0.0.0\n";

    #[test]
    fn an_extension_that_authenticates_may_serve_an_exposed_bind() {
        let mut app = app().extension(Parting).extension(Doorman::default());

        prepare(&mut app, &format!("{EXPOSED}greeting:\n  text: hello\n")).expect("prepares");
    }

    #[test]
    fn an_exposed_bind_no_extension_authenticates_is_refused_before_any_init() {
        let doorman = Doorman::default();
        let seen = Arc::clone(&doorman.seen);
        for mut app in [app(), app().extension(Parting), app().extension(doorman)] {
            let error = prepare(&mut app, EXPOSED).expect_err("refused");

            assert!(matches!(error, ErrorKind::Config(_)), "{error:?}");
            assert!(
                error
                    .to_string()
                    .contains("refusing to bind non-loopback host '0.0.0.0' without authentication"),
                "{error}"
            );
        }
        assert!(seen.lock().expect("lock").is_empty());
    }

    fn checked(app: &App, yaml: &str) -> Result<(Loaded, Sections), CheckError> {
        let mut options = LoadOptions::default();
        options.documents = vec![Document::new("dbmcp.yaml", format!("{SQLITE}{yaml}"))];
        runtime().block_on(app.check(options))
    }

    #[test]
    fn a_check_initialises_no_extension() {
        let greeter = Greeter::default();
        let seen = Arc::clone(&greeter.seen);
        let app = app().extension(greeter).extension(Refuser);

        checked(&app, "greeting:\n  text: hello\n").expect("valid");

        assert!(seen.lock().expect("lock").is_empty());
    }

    #[test]
    fn a_check_reports_every_refused_section_and_the_warnings() {
        let app = app().extension(Greeter::default()).extension(Parting);

        let error = checked(
            &app,
            "  user: ${DBMCP_TEST_UNSET_VARIABLE}\ngreeting:\n  text: \"\"\nfarewell: 0\n",
        )
        .expect_err("refused");

        assert_eq!(
            error.to_string(),
            "invalid settings: greeting.text: must not be empty; farewell: must not be zero"
        );
        assert!(
            error.warnings()[0].reason.contains("DBMCP_TEST_UNSET_VARIABLE"),
            "{error:?}"
        );
    }

    #[test]
    fn a_check_refuses_a_section_the_global_config_refuses() {
        let app = app().extension(Webhooks);

        let error = checked(&app, WEBHOOK).expect_err("refused");

        assert_eq!(error.to_string(), "invalid settings: webhook: needs transport: http");
        checked(&app, HTTP_WEBHOOK).expect("http serves it");
    }

    #[test]
    fn a_draft_check_refuses_a_section_the_global_config_refuses() {
        let mut app = app().extension(Webhooks);
        let mut options = LoadOptions::default();
        options.documents = vec![Document::new("dbmcp.yaml", format!("{SQLITE}{HTTP_WEBHOOK}"))];
        let draft = |yaml| vec![Document::new("dbmcp.yaml", format!("{SQLITE}{yaml}"))];

        let (refused, accepted) = runtime().block_on(async {
            let (start, _) = load_and_initialise(&mut app, options).await.expect("prepares");
            (
                start.drafts.check(draft(WEBHOOK)).await,
                start.drafts.check(draft(HTTP_WEBHOOK)).await,
            )
        });

        let error = refused.expect_err("stdio refuses it");
        assert_eq!(error.to_string(), "invalid settings: webhook: needs transport: http");
        accepted.expect("http serves it");
    }

    #[test]
    fn a_check_reads_the_storage() {
        let (loaded, _) = checked(&app().storage(stored("crm")), "").expect("valid");
        assert_eq!(loaded.config.sources[0].id, "crm");

        let error = checked(&app().storage(Unreachable), "").expect_err("refused");
        assert!(matches!(&error, CheckError::Storage(reason) if reason == "store unreachable"));
    }

    #[test]
    fn a_check_refuses_an_exposed_bind_unless_an_extensions_sections_authenticate() {
        for app in [app(), app().extension(Doorman::default())] {
            let error = checked(&app, EXPOSED).expect_err("nothing authenticates");
            assert!(
                matches!(&error, CheckError::Load(_)) && error.to_string().contains("refusing to bind"),
                "{error:?}"
            );
        }

        let app = app().extension(Doorman::default());
        let (loaded, _) = checked(&app, &format!("{EXPOSED}greeting:\n  text: hello\n")).expect("valid");
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(loaded.unauthenticated.is_none());
    }

    #[test]
    fn a_draft_or_reload_to_an_exposed_bind_is_refused_unless_its_own_sections_authenticate() {
        const GREETING: &str = "greeting:\n  text: hello\n";
        for (started, drafted, passes) in [("", "", false), (GREETING, GREETING, true), (GREETING, "", false)] {
            let mut app = app().extension(Doorman::default());
            let mut options = LoadOptions::default();
            options.documents = vec![Document::new("dbmcp.yaml", format!("{SQLITE}{started}"))];
            let draft = Document::new("dbmcp.yaml", format!("{SQLITE}{EXPOSED}{drafted}"));

            let checked = runtime().block_on(async {
                let (start, _) = load_and_initialise(&mut app, options).await.expect("prepares");
                start.drafts.check(vec![draft]).await
            });

            match checked {
                Ok((loaded, _)) => assert!(passes && loaded.warnings.is_empty(), "{:?}", loaded.warnings),
                Err(error) => {
                    assert!(!passes && error.to_string().contains("refusing to bind"), "{error}");
                }
            }
        }
    }

    #[test]
    fn drafts_debug_hides_the_environment() {
        let mut options = LoadOptions::default();
        options
            .environment
            .insert("DBMCP_DB_PASSWORD".to_owned(), "s3cret".to_owned());

        assert_eq!(
            format!("{:?}", Drafts::new(options, Vec::new(), Vec::new())),
            "Drafts { .. }"
        );
    }
}

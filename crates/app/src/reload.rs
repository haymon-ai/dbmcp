//! [`Reloader`]: reloads the config and swaps in the sources that changed.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use dbmcp_config::{LoadError, LoadOptions, Loaded, Sections, load_with};
use dbmcp_mcp::{RemountError, Server, Slot};
use dbmcp_policy::{Process, RedactorInitError};
use dbmcp_ssh::TunnelHandle;
use dbmcp_types::{Config, LogLevel, Source, telemetry};
use secrecy::{ExposeSecret as _, SecretString};
use sha2::{Digest as _, Sha256};
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::error::{ErrorKind, named};
use crate::lifecycle::CLOSE_TIMEOUT;
use crate::metrics::Metrics;
use crate::sources;

/// How often [`Reloader::watch`] reads the config and env files.
pub(crate) const INTERVAL: Duration = Duration::from_secs(2);

/// What the start loaded, and how: the reloader loads the same way and compares.
pub(crate) struct Start {
    pub(crate) options: LoadOptions,
    /// The extensions' schema fragments.
    pub(crate) fragments: Vec<serde_json::Value>,
    pub(crate) loaded: Loaded,
    pub(crate) sections: Sections,
}

/// Reloads the config with the start options and swaps in the sources that changed.
pub(crate) struct Reloader {
    options: LoadOptions,
    fragments: Vec<serde_json::Value>,
    config: Config,
    log_level: LogLevel,
    sections: Sections,
    watched: Watched,
    process: Arc<Process>,
    server: Server,
    metrics: Metrics,
    /// Kept until the pools that connect through them close.
    tunnels: BTreeMap<String, TunnelHandle>,
}

/// The source ids a reload added, rebuilt, kept and removed, in config order.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Reloaded {
    pub(crate) added: Vec<String>,
    pub(crate) changed: Vec<String>,
    pub(crate) kept: Vec<String>,
    pub(crate) removed: Vec<String>,
}

/// Why a reload left the running sources as they were.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Refused {
    #[error(transparent)]
    Load(#[from] LoadError),
    /// The changed settings that only a restart applies; names only.
    #[error("{} changed; only a restart applies it", .0.join(", "))]
    Restart(Vec<&'static str>),
    #[error("{}{error}", named(id.as_deref()))]
    Ssh {
        id: Option<Box<str>>,
        error: Box<dbmcp_ssh::SshError>,
    },
    #[error(transparent)]
    Privacy(RedactorInitError),
    #[error(transparent)]
    Remount(RemountError),
}

impl From<ErrorKind> for Refused {
    fn from(kind: ErrorKind) -> Self {
        match kind {
            ErrorKind::Ssh { id, error } => Self::Ssh { id, error },
            ErrorKind::Privacy(error) => Self::Privacy(error),
            other => unreachable!("building a source fails only on SSH or privacy: {other}"),
        }
    }
}

impl Reloader {
    /// Takes over the sources `start` built, and the `tunnels` their pools connect through.
    pub(crate) fn new(
        start: Start,
        process: Arc<Process>,
        server: Server,
        metrics: Metrics,
        tunnels: BTreeMap<String, TunnelHandle>,
    ) -> Self {
        let Start {
            options,
            fragments,
            loaded,
            sections,
        } = start;
        Self {
            options,
            fragments,
            config: loaded.config,
            log_level: loaded.log_level,
            sections,
            watched: Watched::new(&loaded.files),
            process,
            server,
            metrics,
            tunnels,
        }
    }

    /// Reloads every [`INTERVAL`] in which a file the last load read changed, until `stop`.
    ///
    /// A refused reload keeps the running sources until the next edit.
    /// Returns the reloader, whose tunnels must outlive the server's pools.
    pub(crate) async fn watch(mut self, stop: CancellationToken) -> Self {
        let mut ticks = tokio::time::interval(INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = stop.cancelled() => return self,
                _ = ticks.tick() => {}
            }
            if !self.watched.changed() {
                continue;
            }
            // A reload stopped midway closes the pools it replaced ungracefully.
            let reloaded = tokio::select! {
                () = stop.cancelled() => None,
                reloaded = self.reload() => Some(reloaded),
            };
            let Some(reloaded) = reloaded else {
                return self;
            };
            match reloaded {
                Ok(reloaded) => info!(
                    added = ?reloaded.added,
                    changed = ?reloaded.changed,
                    removed = ?reloaded.removed,
                    "Config reloaded."
                ),
                Err(refused) => {
                    warn!("config reload refused, keeping the running sources: {refused}");
                    self.watched.note();
                }
            }
        }
    }

    /// Loads the config again and swaps in the sources that changed.
    ///
    /// All or nothing: every changed source builds before the swap. Removed
    /// and replaced sources close within [`CLOSE_TIMEOUT`], then their tunnels.
    ///
    /// # Errors
    ///
    /// [`Refused`] when the load fails, a restart-only setting changed, or a source fails to build.
    pub(crate) async fn reload(&mut self) -> Result<Reloaded, Refused> {
        let (loaded, sections) = load_with(&self.options, &self.fragments)?;
        for warning in &loaded.warnings {
            warn!("{warning}");
        }
        let restart = self.restart_only(&loaded, &sections);
        if !restart.is_empty() {
            return Err(Refused::Restart(restart));
        }

        let old = &self.config.sources;
        let new = &loaded.config.sources;
        let named = new.len() > 1;
        // Errors and log lines name a source only beside others.
        let regrouped = named != (old.len() > 1);
        let mut reloaded = Reloaded::default();
        let mut slots = Vec::with_capacity(new.len());
        let mut built = Vec::new();
        for source in new {
            let running = old.iter().find(|running| running.id == source.id);
            if let Some(running) = running.filter(|running| !regrouped && fingerprint(running) == fingerprint(source)) {
                slots.push(Slot::Keep(running.id.clone()));
                reloaded.kept.push(running.id.clone());
                continue;
            }
            let (mount, tunnel, check) = sources::source(&self.process, source, named).await?;
            slots.push(Slot::Mount(mount));
            built.push((source, tunnel, check));
            if running.is_some() {
                reloaded.changed.push(source.id.clone());
            } else {
                reloaded.added.push(source.id.clone());
            }
        }
        reloaded.removed = old
            .iter()
            .filter(|running| new.iter().all(|source| source.id != running.id))
            .map(|running| running.id.clone())
            .collect();

        let removed = self.server.remount(slots).map_err(Refused::Remount)?;
        let mut closing = Vec::new();
        for id in reloaded.changed.iter().chain(&reloaded.removed) {
            closing.extend(self.tunnels.remove(id));
            self.metrics.remove(id);
        }
        for (source, tunnel, check) in built {
            self.tunnels.extend(tunnel.map(|tunnel| (source.id.clone(), tunnel)));
            self.metrics.insert(source.id.clone(), source.database.backend, check);
        }
        if tokio::time::timeout(CLOSE_TIMEOUT, removed.close()).await.is_err() {
            warn!("replaced connection pools still busy {CLOSE_TIMEOUT:?} after the reload; leaving them");
        }
        drop(closing);

        self.config = loaded.config;
        self.log_level = loaded.log_level;
        self.sections = sections;
        self.watched = Watched::new(&loaded.files);
        Ok(reloaded)
    }

    /// The settings `loaded` and `sections` change that only a restart applies.
    fn restart_only(&self, loaded: &Loaded, sections: &Sections) -> Vec<&'static str> {
        let (old, new) = (&self.config, &loaded.config);
        let changes = [
            ("transport", old.transport != new.transport),
            (
                "http",
                digest(&old.http, [auth_token(old)]) != digest(&new.http, [auth_token(new)]),
            ),
            (
                "telemetry",
                digest(&old.telemetry, headers(old)) != digest(&new.telemetry, headers(new)),
            ),
            ("log_level", self.log_level != loaded.log_level),
            ("hot_reload", old.hot_reload != new.hot_reload),
            ("extension sections", self.sections != *sections),
        ];
        changes
            .into_iter()
            .filter_map(|(key, changed)| changed.then_some(key))
            .collect()
    }
}

/// The contents of the files a load read, to tell when one changes.
struct Watched(Vec<(PathBuf, Option<[u8; 32]>)>);

impl Watched {
    /// Notes what `files` hold now.
    fn new(files: &[PathBuf]) -> Self {
        Self(files.iter().map(|path| (path.clone(), contents(path))).collect())
    }

    /// Whether a file's bytes changed since noted, or it can no longer be read.
    ///
    /// Compares contents, not timestamps: a same-size edit within one
    /// timestamp tick still counts.
    fn changed(&self) -> bool {
        self.0.iter().any(|(path, noted)| contents(path) != *noted)
    }

    /// Notes what the files hold now.
    fn note(&mut self) {
        for (path, noted) in &mut self.0 {
            *noted = contents(path);
        }
    }
}

/// A SHA-256 of `path`'s bytes; `None` when it cannot be read.
fn contents(path: &Path) -> Option<[u8; 32]> {
    std::fs::read(path).ok().map(|bytes| Sha256::digest(bytes).into())
}

/// `config`'s HTTP bearer token.
fn auth_token(config: &Config) -> Option<&SecretString> {
    config.http.as_ref().and_then(|http| http.auth_token.as_ref())
}

/// The values of `config`'s telemetry headers, in key order.
fn headers(config: &Config) -> Vec<Option<&SecretString>> {
    match &config.telemetry {
        Ok(telemetry::Config {
            destination: telemetry::Destination::Own { headers, .. },
            ..
        }) => headers.values().map(Some).collect(),
        _ => Vec::new(),
    }
}

/// A SHA-256 over `configured`'s settings, its secrets included; equal settings hash equal.
pub(crate) fn fingerprint(configured: &Source) -> [u8; 32] {
    let ssh = configured.ssh.as_ref();
    digest(
        configured,
        [
            configured.database.password.as_ref(),
            ssh.and_then(|ssh| ssh.password.as_ref()),
            ssh.and_then(|ssh| ssh.key_passphrase.as_ref()),
            configured.privacy.as_ref().and_then(|privacy| privacy.key.as_ref()),
        ],
    )
}

/// A SHA-256 over `value`'s `Debug`, which hides secrets, and the `secrets` themselves.
fn digest<'a>(value: &impl Debug, secrets: impl IntoIterator<Item = Option<&'a SecretString>>) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(format!("{value:?}"));
    for secret in secrets {
        // Length-prefixed, so no two secret lists hash the same bytes.
        let bytes = secret.map_or(&[][..], |secret| secret.expose_secret().as_bytes());
        hasher.update([u8::from(secret.is_some())]);
        hasher.update(bytes.len().to_le_bytes());
        hasher.update(bytes);
    }
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::{Body, to_bytes};
    use axum::http::{Method, Request, header};
    use dbmcp_config::{LoadOptions, load_with};
    use dbmcp_mcp::Server;
    use dbmcp_policy::Process;
    use dbmcp_types::http;
    use rmcp::model::Implementation;
    use serde_json::Value;
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt as _;

    use dbmcp_policy::RedactorInitError;
    use dbmcp_types::{Source, database, privacy, ssh};

    use super::{INTERVAL, Refused, Reloaded, Reloader, Start, Watched, fingerprint};
    use crate::metrics::Metrics;
    use crate::sources;

    /// A running server over `dbmcp.yaml` in a temp dir, and its reloader.
    struct Fixture {
        dir: TempDir,
        server: Server,
        reloader: Reloader,
    }

    impl Fixture {
        async fn start(yaml: &str) -> Self {
            let dir = tempfile::tempdir().expect("temp dir");
            std::fs::write(dir.path().join("dbmcp.yaml"), yaml).expect("write config");
            let options = LoadOptions {
                config_files: vec!["dbmcp.yaml".into()],
                working_dir: dir.path().to_path_buf(),
                ..LoadOptions::default()
            };
            let (loaded, sections) = load_with(&options, &[]).expect("config loads");
            let process = Arc::new(
                Process::new(
                    loaded
                        .config
                        .sources
                        .iter()
                        .filter_map(|source| source.privacy.as_ref()),
                )
                .expect("process builds"),
            );
            let (mounts, tunnels, checks) = sources::build(&process, &loaded.config.sources)
                .await
                .expect("sources build");
            let metrics = Metrics::new(
                loaded
                    .config
                    .sources
                    .iter()
                    .zip(checks)
                    .map(|(source, check)| (source.id.clone(), (source.database.backend, check))),
            );
            let server = Server::new(Implementation::new("test", "0"), metrics.clone(), mounts);
            let start = Start {
                options,
                fragments: Vec::new(),
                loaded,
                sections,
            };
            let reloader = Reloader::new(start, process, server.clone(), metrics, tunnels);
            Self { dir, server, reloader }
        }

        async fn reload(&mut self, yaml: &str) -> Result<Reloaded, super::Refused> {
            std::fs::write(self.dir.path().join("dbmcp.yaml"), yaml).expect("write config");
            self.reloader.reload().await
        }

        async fn tools(&self) -> Vec<String> {
            tools(&self.server).await
        }
    }

    /// `server`'s tool names, sorted.
    async fn tools(server: &Server) -> Vec<String> {
        let server = server.clone();
        let config = http::Config {
            host: http::Config::DEFAULT_HOST.into(),
            port: http::Config::DEFAULT_PORT,
            allowed_origins: http::Config::default_allowed_origins(),
            allowed_hosts: http::Config::default_allowed_hosts(),
            auth_token: None,
            allow_unauthenticated: true,
        };
        let router = crate::http::router(move || server.clone(), &config, &CancellationToken::new());
        let request = Request::builder()
            .method(Method::POST)
            .uri("/mcp/")
            .header(header::HOST, "localhost")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(Body::from(
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#,
            ))
            .expect("build request");
        let response = router.oneshot(request).await.expect("oneshot");
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.expect("body bytes");
        let reply: Value = serde_json::from_slice(&bytes).expect("JSON-RPC reply");
        let mut names: Vec<String> = reply["result"]["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name").to_owned())
            .collect();
        names.sort_unstable();
        names
    }

    /// `sources:` YAML for in-memory SQLite sources `ids`.
    fn sqlite(ids: &[&str]) -> String {
        let entries = ids
            .iter()
            .map(|id| format!("  {id}:\n    database:\n      backend: sqlite\n      name: ':memory:'\n"))
            .collect::<Vec<_>>()
            .concat();
        format!("sources:\n{entries}")
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|&id| id.to_owned()).collect()
    }

    /// `database`, `privacy` and `ssh` under the default id.
    fn configured(database: database::Config, privacy: Option<privacy::Config>, ssh: Option<ssh::Config>) -> Source {
        Source {
            id: Source::DEFAULT_ID.to_owned(),
            database,
            privacy,
            ssh,
        }
    }

    fn sqlite_memory() -> database::Config {
        database::Config {
            backend: database::Backend::Sqlite,
            name: Some(":memory:".into()),
            ..database::Config::default()
        }
    }

    /// A source carrying every secret, each set to `value`.
    fn secrets(value: &str) -> [Source; 4] {
        let secret = || Some(value.to_owned().into());
        let bastion = || ssh::Config {
            host: "bastion".into(),
            port: ssh::Config::DEFAULT_PORT,
            user: "ops".into(),
            password: None,
            key: None,
            key_passphrase: None,
            known_hosts: None,
            strict_host_key_checking: ssh::StrictHostKeyChecking::Yes,
            keepalive_interval: std::time::Duration::from_secs(ssh::Config::DEFAULT_KEEPALIVE_INTERVAL_SECS),
            local_port: None,
        };
        let mut database = sqlite_memory();
        database.password = secret();
        let password = configured(database, None, None);
        let ssh_password = configured(
            sqlite_memory(),
            None,
            Some(ssh::Config {
                password: secret(),
                ..bastion()
            }),
        );
        let passphrase = configured(
            sqlite_memory(),
            None,
            Some(ssh::Config {
                key_passphrase: secret(),
                ..bastion()
            }),
        );
        let key = configured(
            sqlite_memory(),
            Some(privacy::Config {
                key: secret(),
                ..privacy::Config::default()
            }),
            None,
        );
        [password, ssh_password, passphrase, key]
    }

    #[test]
    fn a_changed_secret_changes_the_fingerprint() {
        for (old, new) in secrets("old-secret").iter().zip(&secrets("new-secret")) {
            assert_eq!(format!("{old:?}"), format!("{new:?}"), "secrets never show in Debug");
            assert_ne!(fingerprint(old), fingerprint(new), "{old:?}");
        }
    }

    #[test]
    fn a_config_loaded_twice_has_the_same_fingerprints() {
        let dir = tempfile::tempdir().expect("temp dir");
        let rules = (0..16)
            .map(|n| format!("    r{n}:\n      columns: [main.main.t.c{n}]\n      entity: EMAIL_ADDRESS\n"))
            .collect::<Vec<_>>()
            .concat();
        std::fs::write(
            dir.path().join("dbmcp.yaml"),
            format!("database:\n  backend: sqlite\n  name: ':memory:'\nprivacy:\n  rules:\n{rules}"),
        )
        .expect("write config");
        let load = || {
            dbmcp_config::load(&dbmcp_config::LoadOptions {
                config_files: vec!["dbmcp.yaml".into()],
                working_dir: dir.path().to_path_buf(),
                ..dbmcp_config::LoadOptions::default()
            })
            .expect("config loads")
            .config
        };
        let (first, second) = (load(), load());

        assert_eq!(fingerprint(&first.sources[0]), fingerprint(&second.sources[0]));
    }

    #[tokio::test]
    async fn an_added_source_is_mounted_beside_the_kept_ones() {
        let mut fixture = Fixture::start(&sqlite(&["sales", "crm"])).await;

        let reloaded = fixture
            .reload(&sqlite(&["sales", "crm", "hr"]))
            .await
            .expect("reload applies");

        assert_eq!(
            reloaded,
            Reloaded {
                added: ids(&["hr"]),
                kept: ids(&["sales", "crm"]),
                ..Reloaded::default()
            }
        );
        assert!(fixture.tools().await.contains(&"hr_read".to_owned()));
    }

    #[tokio::test]
    async fn a_removed_source_is_unmounted_and_unmetered() {
        let mut fixture = Fixture::start(&sqlite(&["sales", "crm", "hr"])).await;

        let reloaded = fixture
            .reload(&sqlite(&["sales", "crm"]))
            .await
            .expect("reload applies");

        assert_eq!(reloaded.removed, ids(&["hr"]));
        assert!(!fixture.tools().await.contains(&"hr_read".to_owned()));
        assert!(fixture.reloader.metrics.source("hr").is_none());
        assert!(fixture.reloader.metrics.source("sales").is_some());
    }

    #[tokio::test]
    async fn only_the_changed_source_is_rebuilt() {
        let mut fixture = Fixture::start(&sqlite(&["sales", "crm"])).await;
        let edited = sqlite(&["sales", "crm"]).replacen("':memory:'\n", "':memory:'\n      readonly: false\n", 1);

        let reloaded = fixture.reload(&edited).await.expect("reload applies");

        assert_eq!(
            reloaded,
            Reloaded {
                changed: ids(&["sales"]),
                kept: ids(&["crm"]),
                ..Reloaded::default()
            }
        );
        assert!(fixture.tools().await.contains(&"sales_write".to_owned()));
    }

    #[tokio::test]
    async fn a_second_source_renames_the_first_ones_tools() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        assert!(fixture.tools().await.contains(&"read".to_owned()));

        let reloaded = fixture
            .reload(&sqlite(&["sales", "crm"]))
            .await
            .expect("reload applies");

        assert_eq!(
            reloaded.changed,
            ids(&["sales"]),
            "rebuilt to name its id beside others"
        );
        let tools = fixture.tools().await;
        assert!(
            tools.contains(&"sales_read".to_owned()) && tools.contains(&"crm_read".to_owned()),
            "{tools:?}"
        );
    }

    #[tokio::test]
    async fn a_broken_file_keeps_the_running_sources_until_fixed() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;

        let refused = fixture
            .reload("sources: [\n")
            .await
            .expect_err("a broken file is refused");
        assert!(matches!(refused, Refused::Load(_)), "{refused:?}");
        assert_eq!(fixture.tools().await, ["explain", "objects", "read"]);

        fixture
            .reload(&sqlite(&["sales", "crm"]))
            .await
            .expect("the fixed file applies");
        assert!(fixture.tools().await.contains(&"crm_read".to_owned()));
    }

    #[tokio::test]
    async fn a_restart_only_change_refuses_the_whole_reload() {
        let cases = [
            ("transport: http\n", vec!["transport", "http"]),
            ("log_level: debug\n", vec!["log_level"]),
            ("hot_reload: false\n", vec!["hot_reload"]),
            ("telemetry:\n  mode: log\n", vec!["telemetry"]),
        ];
        for (setting, keys) in cases {
            let mut fixture = Fixture::start(&sqlite(&["sales"])).await;

            let refused = fixture
                .reload(&format!("{setting}{}", sqlite(&["sales", "crm"])))
                .await
                .expect_err(setting);

            assert!(
                matches!(&refused, Refused::Restart(changed) if *changed == keys),
                "{refused:?}"
            );
            assert_eq!(fixture.tools().await, ["explain", "objects", "read"], "{setting}");
        }
    }

    #[tokio::test]
    async fn a_source_needing_an_ner_model_not_loaded_at_start_keeps_the_running_sources() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        let model = fixture.dir.path().join("ner");
        std::fs::create_dir(&model).expect("model dir");
        let needs_model = format!(
            "privacy:\n  mode: full\n  model: {}\n{}",
            model.display(),
            sqlite(&["sales", "crm"])
        );

        let refused = fixture
            .reload(&needs_model)
            .await
            .expect_err("the model needs a restart");

        assert!(
            matches!(refused, Refused::Privacy(RedactorInitError::ModelNotLoaded)),
            "{refused:?}"
        );
        assert_eq!(fixture.tools().await, ["explain", "objects", "read"]);
    }

    #[test]
    fn only_new_contents_count_as_a_change() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("dbmcp.yaml");
        std::fs::write(&path, "abcd").expect("write");
        let watched = Watched::new(std::slice::from_ref(&path));
        assert!(!watched.changed(), "nothing changed yet");

        std::fs::write(&path, "abcd").expect("rewrite");
        assert!(!watched.changed(), "the same bytes again are no change");

        std::fs::write(&path, "abce").expect("edit");
        assert!(watched.changed(), "a same-size edit is a change");

        std::fs::remove_file(&path).expect("remove");
        assert!(watched.changed(), "a removed file is a change");
    }

    #[tokio::test(start_paused = true)]
    async fn the_watch_reloads_an_edit_and_stops_on_request() {
        let Fixture { dir, server, reloader } = Fixture::start(&sqlite(&["sales"])).await;
        let stop = CancellationToken::new();
        let watch = tokio::spawn(reloader.watch(stop.clone()));

        std::fs::write(dir.path().join("dbmcp.yaml"), sqlite(&["sales", "crm"])).expect("edit config");
        for _ in 0..3 {
            tokio::time::sleep(INTERVAL).await;
            if tools(&server).await.contains(&"crm_read".to_owned()) {
                break;
            }
        }
        assert!(
            tools(&server).await.contains(&"crm_read".to_owned()),
            "reloaded within an interval or two"
        );

        stop.cancel();
        tokio::time::timeout(INTERVAL, watch)
            .await
            .expect("the watch stops at once")
            .expect("the watch ends cleanly");
    }
}

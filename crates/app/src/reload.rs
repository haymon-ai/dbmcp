//! [`Reloader`]: reloads the config and swaps in the sources that changed.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use dbmcp_config::{Document, LoadError, LoadOptions, Loaded, Sections, load_with};
use dbmcp_mcp::{RemountError, Server, Slot};
use dbmcp_policy::{Process, RedactorInitError};
use dbmcp_ssh::TunnelHandle;
use dbmcp_types::{Config, LogLevel, Source, telemetry};
use secrecy::{ExposeSecret as _, SecretString};
use sha2::{Digest as _, Sha256};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::error::{ErrorKind, named};
use crate::metrics::Metrics;
use crate::sources;

/// How often [`Reloader::watch`] reads the config and env files.
const INTERVAL: Duration = Duration::from_secs(2);

/// What the last load read, and how to load again.
pub(crate) struct Start {
    pub(crate) options: LoadOptions,
    pub(crate) fragments: Vec<serde_json::Value>,
    pub(crate) live: watch::Sender<Arc<Config>>,
    pub(crate) log_level: LogLevel,
    pub(crate) sections: Sections,
    pub(crate) watched: Watched,
    /// Each send reloads.
    pub(crate) documents: Option<watch::Receiver<Vec<Document>>>,
}

/// Reloads the config with the start options and swaps in the sources that changed.
pub(crate) struct Reloader {
    start: Start,
    process: Arc<Process>,
    server: Server,
    metrics: Metrics,
    /// Held until their pools close; a rebuilt source may share one.
    tunnels: BTreeMap<String, Arc<TunnelHandle>>,
    /// Replaced sources closing, then dropping their tunnels.
    closing: JoinSet<()>,
}

/// Source ids per outcome, in config order.
#[derive(Debug, Default, PartialEq, Eq)]
struct Reloaded {
    added: Vec<String>,
    changed: Vec<String>,
    kept: Vec<String>,
    removed: Vec<String>,
}

/// Why a reload left the running sources as they were.
#[derive(Debug, thiserror::Error)]
enum Refused {
    #[error(transparent)]
    Load(#[from] LoadError),
    #[error("{} changed; only a restart applies it", .0.join(", "))]
    Restart(Vec<&'static str>),
    #[error("{}{error}", named(id.as_deref()))]
    Ssh {
        id: Option<Box<str>>,
        error: Box<dbmcp_ssh::SshError>,
    },
    #[error("{}ssh.local_port {port} is held by a running SSH tunnel; only a restart frees it", named(id.as_deref()))]
    Port { id: Option<Box<str>>, port: u16 },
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
    /// Takes over `start`'s sources and their `tunnels`.
    pub(crate) fn new(
        start: Start,
        process: Arc<Process>,
        server: Server,
        metrics: Metrics,
        tunnels: BTreeMap<String, Arc<TunnelHandle>>,
    ) -> Self {
        Self {
            start,
            process,
            server,
            metrics,
            tunnels,
            closing: JoinSet::new(),
        }
    }

    /// Waits for replaced sources to close. Unbounded: the caller times it out.
    pub(crate) async fn closed(&mut self) {
        while self.closing.join_next().await.is_some() {}
    }

    /// Reloads when a watched file changed, checked each [`INTERVAL`], or documents are sent, until `stop`.
    ///
    /// Returns the reloader: its tunnels must outlive the server's pools.
    pub(crate) async fn watch(mut self, stop: CancellationToken) -> Self {
        let mut ticks = tokio::time::interval(INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let documents = &mut self.start.documents;
            tokio::select! {
                () = stop.cancelled() => return self,
                _ = ticks.tick() => {
                    let Some(seen) = self.start.watched.changed() else {
                        continue;
                    };
                    self.start.watched = seen;
                }
                sent = async { documents.as_mut()?.changed().await.ok() }, if documents.is_some() => {
                    let Some(documents) = self.start.documents.as_mut().filter(|_| sent.is_some()) else {
                        // The build dropped its sender.
                        self.start.documents = None;
                        continue;
                    };
                    self.start.options.documents.clone_from(&documents.borrow_and_update());
                }
            }
            let reloaded = tokio::select! {
                () = stop.cancelled() => return self,
                reloaded = self.reload() => reloaded,
            };
            match reloaded {
                Ok(reloaded) => info!(
                    added = ?reloaded.added,
                    changed = ?reloaded.changed,
                    removed = ?reloaded.removed,
                    "Config reloaded."
                ),
                Err(refused) => warn!("config reload refused, keeping the running sources: {refused}"),
            }
        }
    }

    /// Loads the config again and swaps in the changed sources, all or nothing.
    ///
    /// On error the watched contents read before the load stay, so an edit
    /// made during it is seen at the next tick.
    async fn reload(&mut self) -> Result<Reloaded, Refused> {
        let (loaded, sections) = load_with(&self.start.options, &self.start.fragments)?;
        for warning in &loaded.warnings {
            warn!("{warning}");
        }
        let restart = self.restart_only(&loaded, &sections);
        if !restart.is_empty() {
            return Err(Refused::Restart(restart));
        }

        let old = self.start.live.borrow().clone();
        let old = &old.sources;
        let new = &loaded.config.sources;
        // Errors and log lines name a source only beside others.
        let named = new.len() > 1;
        let regrouped = named != (old.len() > 1);
        let kept = |running: &Source, source: &Source| {
            !regrouped && running.id == source.id && fingerprint(running) == fingerprint(source)
        };
        // Tunnels of replaced or removed sources.
        let mut reusable: Vec<([u8; 32], Arc<TunnelHandle>)> = old
            .iter()
            .filter(|running| !new.iter().any(|source| kept(running, source)))
            .filter_map(|running| Some((tunnel(running)?, Arc::clone(self.tunnels.get(&running.id)?))))
            .collect();
        let mut steps = Vec::with_capacity(new.len());
        for source in new {
            if old.iter().any(|running| kept(running, source)) {
                steps.push((source, Step::Keep));
                continue;
            }
            let reused = tunnel(source)
                .and_then(|settings| reusable.iter().position(|(running, _)| *running == settings))
                .map(|at| reusable.swap_remove(at).1);
            if reused.is_none()
                && let Some(port) = source.ssh.as_ref().and_then(|ssh| ssh.local_port)
                && self.tunnels.values().any(|running| running.local_addr().port() == port)
            {
                let id = named.then(|| source.id.as_str().into());
                return Err(Refused::Port { id, port });
            }
            steps.push((source, Step::Build(reused)));
        }

        let mut reloaded = Reloaded::default();
        let mut slots = Vec::with_capacity(new.len());
        let mut built = Vec::new();
        for (source, step) in steps {
            let Step::Build(reused) = step else {
                slots.push(Slot::Keep(source.id.clone()));
                reloaded.kept.push(source.id.clone());
                continue;
            };
            let (mount, tunnel, check) = sources::source(&self.process, source, named, reused).await?;
            slots.push(Slot::Mount(mount));
            built.push((source, tunnel, check));
            if old.iter().any(|running| running.id == source.id) {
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
        let mut tunnels = Vec::new();
        for id in reloaded.changed.iter().chain(&reloaded.removed) {
            tunnels.extend(self.tunnels.remove(id));
            self.metrics.remove(id);
        }
        for (source, tunnel, check) in built {
            self.tunnels.extend(tunnel.map(|tunnel| (source.id.clone(), tunnel)));
            self.metrics.insert(source.id.clone(), source.database.backend, check);
        }
        while self.closing.try_join_next().is_some() {}
        self.closing.spawn(async move {
            removed.close().await;
            drop(tunnels);
        });

        self.start.watched = self.start.watched.follow(&loaded.files);
        self.start.live.send_replace(Arc::new(loaded.config));
        self.start.log_level = loaded.log_level;
        self.start.sections = sections;
        Ok(reloaded)
    }

    /// Restart-only settings that differ in `loaded` and `sections`.
    fn restart_only(&self, loaded: &Loaded, sections: &Sections) -> Vec<&'static str> {
        let old = self.start.live.borrow();
        let (old, new) = (&**old, &loaded.config);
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
            ("log_level", self.start.log_level != loaded.log_level),
            ("hot_reload", old.hot_reload != new.hot_reload),
            ("extension sections", self.start.sections != *sections),
        ];
        changes
            .into_iter()
            .filter_map(|(key, changed)| changed.then_some(key))
            .collect()
    }
}

/// What a reload does with one source: keep it, or build it, through a reused tunnel if any.
enum Step {
    Keep,
    Build(Option<Arc<TunnelHandle>>),
}

/// SHA-256 of each file a load read; `None` when unreadable.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Watched(Vec<(PathBuf, Option<[u8; 32]>)>);

impl Watched {
    /// Reads what `files` hold now.
    pub(crate) fn new(files: &[PathBuf]) -> Self {
        Self(files.iter().map(|path| (path.clone(), contents(path))).collect())
    }

    /// Whether no file is watched.
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The files' contents now, if any changed or became unreadable.
    ///
    /// Compares contents, not timestamps: a same-size edit within one
    /// timestamp tick still counts.
    fn changed(&self) -> Option<Self> {
        let now = Self(self.0.iter().map(|(path, _)| (path.clone(), contents(path))).collect());
        (now != *self).then_some(now)
    }

    /// `files`, reusing the contents already read here.
    fn follow(&self, files: &[PathBuf]) -> Self {
        let read = |path: &PathBuf| {
            self.0
                .iter()
                .find(|(seen, _)| seen == path)
                .map_or_else(|| contents(path), |(_, noted)| *noted)
        };
        Self(files.iter().map(|path| (path.clone(), read(path))).collect())
    }
}

fn contents(path: &Path) -> Option<[u8; 32]> {
    std::fs::read(path).ok().map(|bytes| Sha256::digest(bytes).into())
}

fn auth_token(config: &Config) -> Option<&SecretString> {
    config.http.as_ref().and_then(|http| http.auth_token.as_ref())
}

/// Telemetry header values, in key order.
fn headers(config: &Config) -> Vec<Option<&SecretString>> {
    match &config.telemetry {
        Ok(telemetry::Config {
            destination: telemetry::Destination::Own { headers, .. },
            ..
        }) => headers.values().map(Some).collect(),
        _ => Vec::new(),
    }
}

/// SHA-256 over `configured`'s settings and secrets.
fn fingerprint(configured: &Source) -> [u8; 32] {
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

/// SHA-256 over what `configured`'s SSH tunnel starts from; `None` without SSH.
fn tunnel(configured: &Source) -> Option<[u8; 32]> {
    let ssh = configured.ssh.as_ref()?;
    let database = &configured.database;
    Some(digest(
        &(ssh, &database.host, database.port),
        [ssh.password.as_ref(), ssh.key_passphrase.as_ref()],
    ))
}

/// SHA-256 over `value`'s `Debug`, which hides secrets, plus the `secrets`.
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
    use dbmcp_config::{Document, LoadOptions, load, load_with};
    use dbmcp_mcp::Server;
    use dbmcp_policy::{Process, RedactorInitError};
    use dbmcp_types::{Source, database, http, privacy, ssh};
    use rmcp::model::Implementation;
    use serde_json::Value;
    use tempfile::TempDir;
    use tokio::sync::watch;
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt as _;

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
            let configured = &loaded.config.sources;
            let process = Arc::new(
                Process::new(configured.iter().filter_map(|source| source.privacy.as_ref())).expect("process builds"),
            );
            let (mounts, tunnels, checks) = sources::build(&process, configured).await.expect("sources build");
            let metrics = Metrics::new(
                configured
                    .iter()
                    .zip(checks)
                    .map(|(source, check)| (source.id.clone(), (source.database.backend, check))),
            );
            let server = Server::new(Implementation::new("test", "0"), metrics.clone(), mounts);
            let start = Start {
                options,
                fragments: Vec::new(),
                watched: Watched::new(&loaded.files),
                live: watch::Sender::new(Arc::new(loaded.config)),
                log_level: loaded.log_level,
                sections,
                documents: None,
            };
            let reloader = Reloader::new(start, process, server.clone(), metrics, tunnels);
            Self { dir, server, reloader }
        }

        async fn reload(&mut self, yaml: &str) -> Result<Reloaded, Refused> {
            std::fs::write(self.dir.path().join("dbmcp.yaml"), yaml).expect("write config");
            if let Some(seen) = self.reloader.start.watched.changed() {
                self.reloader.start.watched = seen;
            }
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
        let config = || {
            load(&LoadOptions {
                config_files: vec!["dbmcp.yaml".into()],
                working_dir: dir.path().to_path_buf(),
                ..LoadOptions::default()
            })
            .expect("config loads")
            .config
        };
        let (first, second) = (config(), config());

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
    async fn extensions_see_applied_reloads_only() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        let mut live = fixture.reloader.start.live.subscribe();
        let model = fixture.dir.path().join("ner");
        std::fs::create_dir(&model).expect("model dir");
        let needs_model = format!(
            "privacy:\n  mode: full\n  model: {}\n{}",
            model.display(),
            sqlite(&["sales", "crm", "hr"])
        );

        fixture
            .reload(&sqlite(&["sales", "crm"]))
            .await
            .expect("reload applies");
        assert!(live.has_changed().expect("sender alive"));
        let ids_seen = live
            .borrow_and_update()
            .sources
            .iter()
            .map(|source| source.id.clone())
            .collect::<Vec<_>>();
        assert_eq!(ids_seen, ids(&["sales", "crm"]));

        // Fails after the load, while building a source.
        fixture.reload(&needs_model).await.expect_err("a source fails to build");
        assert!(!live.has_changed().expect("sender alive"), "nothing sent");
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
        assert!(watched.changed().is_none(), "nothing changed yet");

        std::fs::write(&path, "abcd").expect("rewrite");
        assert!(watched.changed().is_none(), "the same bytes again are no change");

        std::fs::write(&path, "abce").expect("edit");
        assert!(watched.changed().is_some(), "a same-size edit is a change");

        std::fs::remove_file(&path).expect("remove");
        assert!(watched.changed().is_some(), "a removed file is a change");
    }

    #[test]
    fn a_reload_keeps_what_it_read_before_loading() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (old, new) = (dir.path().join("old.yaml"), dir.path().join("new.yaml"));
        std::fs::write(&old, "before").expect("write");
        let seen = Watched::new(std::slice::from_ref(&old));

        std::fs::write(&old, "during").expect("edit during the load");
        std::fs::write(&new, "first read").expect("write");
        let followed = seen.follow(&[old.clone(), new.clone()]);

        assert!(
            followed.changed().is_some(),
            "the edit during the load is still a change"
        );
        std::fs::write(&old, "before").expect("undo");
        assert!(
            followed.changed().is_none(),
            "a file first read by the load is read after it"
        );
    }

    /// `sources:` YAML for a PostgreSQL source `sales` through an SSH tunnel on
    /// `port` as `user`, beside SQLite sources `others`.
    fn tunnelled(port: u16, user: &str, others: &[&str]) -> String {
        let sales = format!(
            "  sales:\n    database:\n      backend: postgres\n      host: db.internal\n    ssh:\n      \
             host: bastion.invalid\n      user: {user}\n      password: secret\n      strict_host_key_checking: no\n      local_port: {port}\n"
        );
        let rest = sqlite(others).replacen("sources:\n", "", 1);
        format!("sources:\n{sales}{rest}")
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("free port")
            .port()
    }

    #[tokio::test]
    async fn a_rebuilt_source_keeps_its_tunnel_on_a_fixed_port() {
        let port = free_port();
        let mut fixture = Fixture::start(&tunnelled(port, "ops", &[])).await;

        let reloaded = fixture
            .reload(&tunnelled(port, "ops", &["crm"]))
            .await
            .expect("the tunnel is reused, not bound again");

        assert_eq!(reloaded.changed, ids(&["sales"]));
        assert!(fixture.tools().await.contains(&"sales_read".to_owned()));
    }

    #[tokio::test]
    async fn a_new_tunnel_on_a_port_still_held_is_refused() {
        let port = free_port();
        let mut fixture = Fixture::start(&tunnelled(port, "ops", &[])).await;

        let refused = fixture
            .reload(&tunnelled(port, "admin", &[]))
            .await
            .expect_err("the port is still held");

        assert!(
            matches!(refused, Refused::Port { port: held, .. } if held == port),
            "{refused:?}"
        );
        assert_eq!(fixture.tools().await, ["explain", "objects", "read"]);
    }

    #[tokio::test]
    async fn a_removed_tunnel_stops_once_its_source_closed() {
        let port = free_port();
        let mut fixture = Fixture::start(&tunnelled(port, "ops", &["crm"])).await;

        fixture.reload(&sqlite(&["crm"])).await.expect("reload applies");
        assert!(fixture.reloader.tunnels.is_empty());
        fixture.reloader.closed().await;

        // The aborted accept loop lets go of its listener when next polled.
        for _ in 0..100 {
            if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("port {port} still held after the removed source closed");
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

    #[tokio::test(start_paused = true)]
    async fn sent_documents_reload_the_unchanged_files() {
        let Fixture {
            dir: _dir,
            server,
            mut reloader,
        } = Fixture::start(&sqlite(&["sales"])).await;
        let documents = watch::Sender::new(Vec::new());
        reloader.start.documents = Some(documents.subscribe());
        let stop = CancellationToken::new();
        tokio::spawn(reloader.watch(stop.clone()));

        documents.send_replace(vec![Document {
            name: "settings".into(),
            text: sqlite(&["sales", "crm"]),
        }]);
        for _ in 0..3 {
            tokio::time::sleep(INTERVAL).await;
            if tools(&server).await.contains(&"crm_read".to_owned()) {
                break;
            }
        }
        assert!(tools(&server).await.contains(&"crm_read".to_owned()));
        stop.cancel();
    }
}

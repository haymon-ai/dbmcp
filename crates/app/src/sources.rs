//! [`Sources`]: what the server serves, each source set up and failing on its own.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Debug;
use std::hash::Hash;
use std::sync::Arc;
use std::time::Duration;

use dbmcp_config::Broken;
use dbmcp_mcp::{Facts, Mount, Server, Slot, valid_id};
use dbmcp_policy::Process;
use dbmcp_source::{Mode, Timeout};
use dbmcp_sql::support::Check;
use dbmcp_types::{Source, database, privacy, ssh};
use futures_util::{StreamExt as _, stream};
use secrecy::{ExposeSecret as _, SecretString};
use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::warn;

use crate::catalog::{Listed, Setup};
use crate::error::{Cause, ErrorKind, Unserved};
use crate::late::{self, Opener, SharedTunnel};
use crate::metrics::Metrics;

/// How long a pinged database may take to answer without `database.connection_timeout`.
const PING_TIMEOUT: Duration = Duration::from_secs(10);

/// How many sources are set up at once at the start; each compiles its privacy patterns.
const SET_UPS: usize = 16;

pub(crate) struct Sources {
    setup: Setup,
    process: Arc<Process>,
    server: Server,
    metrics: Metrics,
    /// In the order the tools are listed, with fingerprints.
    listed: Vec<(Listed, [u8; 32])>,
    /// By key.
    mounted: HashMap<String, Mounted>,
    /// Reasons, by key.
    broken: BTreeMap<String, String>,
    closing: TaskTracker,
    /// Cancelled once every source replaced so far has closed.
    closed: CancellationToken,
}

#[derive(Clone)]
struct Mounted {
    id: String,
    fingerprint: [u8; 32],
    /// The digest of how it connects; `None` if broken.
    connection: Option<[u8; 32]>,
    /// `ssh.local_port`.
    port: Option<u16>,
    /// With the digest of its settings.
    tunnel: Option<([u8; 32], SharedTunnel)>,
}

/// How each source fared in one [remount](Sources::apply): keys in the order the tools are listed.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Remounted {
    pub(crate) added: Vec<String>,
    /// Its settings differ, so it is set up again.
    pub(crate) changed: Vec<String>,
    /// The same settings, so it keeps its connections.
    pub(crate) kept: Vec<String>,
    pub(crate) removed: Vec<String>,
}

impl Remounted {
    fn between(before: &[(String, [u8; 32])], after: &[(String, [u8; 32])]) -> Self {
        let mut remounted = Self::default();
        let mut left: HashMap<&str, &[u8; 32]> = before.iter().map(|(key, old)| (&**key, old)).collect();
        for (key, fingerprint) in after {
            let keys = match left.remove(&**key) {
                None => &mut remounted.added,
                Some(old) if old == fingerprint => &mut remounted.kept,
                Some(_) => &mut remounted.changed,
            };
            keys.push(key.clone());
        }
        let removed = before.iter().map(|(key, _)| key);
        remounted.removed = removed.filter(|key| left.contains_key(&***key)).cloned().collect();
        remounted
    }
}

struct Fresh {
    id: String,
    /// It binds a fixed port, which a replaced source may still hold.
    binds: bool,
    /// It connects in a new way, so its database is tried once.
    probes: bool,
    opener: Arc<dyn Opener>,
}

enum Fate<'a> {
    Serves(&'a Source),
    /// Its tools are not listed; a call is refused.
    Broken(String),
    /// Its id cannot be mounted.
    Left(String),
}

impl Sources {
    /// `server` must hold no sources yet.
    pub(crate) fn new(setup: Setup, process: Arc<Process>, server: Server, metrics: Metrics) -> Self {
        let closed = CancellationToken::new();
        closed.cancel();
        Self {
            setup,
            process,
            server,
            metrics,
            listed: Vec::new(),
            mounted: HashMap::new(),
            broken: BTreeMap::new(),
            closing: TaskTracker::new(),
            closed,
        }
    }

    /// Serves the `sources` of a config beside its `broken` entries.
    pub(crate) async fn configured(
        sources: &[Source],
        broken: Vec<Broken>,
        process: Arc<Process>,
        server: Server,
        metrics: Metrics,
    ) -> Result<Self, ErrorKind> {
        let mut configured = Self::new(Setup::Start, process, server, metrics);
        let Err(mut reasons) = configured.first(listed(sources, broken)).await else {
            return Ok(configured);
        };
        Err(match reasons.pop() {
            // The only source needs no name.
            Some(Unserved {
                cause: Cause::SetUp(error),
                ..
            }) if reasons.is_empty() => ErrorKind::Source(error),
            last => {
                reasons.extend(last);
                ErrorKind::Unserved {
                    catalog: false,
                    reasons,
                }
            }
        })
    }

    /// Serves `listed` in place of what it holds and sets up each source; fails with every
    /// reason if there are sources and none serves. Called once, before [`apply`](Self::apply).
    pub(crate) async fn first(&mut self, listed: Vec<Listed>) -> Result<(), Vec<Unserved>> {
        let fresh = self.update(listed, None);
        self.start(fresh).await
    }

    /// Applies the `changed` sources and drops the `gone` keys, or all others if `None`;
    /// sets up each new one in the background, where a failure is only logged.
    pub(crate) fn apply(&mut self, changed: Vec<Listed>, gone: Option<Vec<String>>) -> Remounted {
        let before = self.fingerprints();
        let fresh = self.update(changed, gone);
        self.follow_up(fresh);
        Remounted::between(&before, &self.fingerprints())
    }

    /// Applies the `changed` sources and drops the `gone` keys, or all others if `None`; returns what to set up.
    fn update(&mut self, changed: Vec<Listed>, gone: Option<Vec<String>>) -> Vec<Fresh> {
        match gone {
            Some(gone) => {
                let gone: HashSet<String> = gone.into_iter().collect();
                self.listed.retain(|(listed, _)| !gone.contains(&listed.key));
            }
            None => self.listed.clear(),
        }
        let listed = self.listed.iter().enumerate();
        let mut places: HashMap<String, usize> =
            listed.map(|(place, (listed, _))| (listed.key.clone(), place)).collect();
        for listed in changed {
            let listed = self.taken(listed);
            if let Some(place) = places.get(&listed.0.key) {
                self.listed[*place] = listed;
            } else {
                places.insert(listed.0.key.clone(), self.listed.len());
                self.listed.push(listed);
            }
        }
        self.remount()
    }

    pub(crate) fn count(&self) -> usize {
        self.listed.len()
    }

    /// Sets up each `fresh` source; fails with every reason if there are sources and none serves.
    async fn start(&self, fresh: Vec<Fresh>) -> Result<(), Vec<Unserved>> {
        if self.setup == Setup::FirstCall || self.listed.is_empty() {
            return Ok(());
        }
        let all = fresh.len();
        let mut failed = Vec::new();
        let mut ended = stream::iter(fresh)
            .map(|Fresh { id, opener, .. }| async move { (id, opener.set_up().await) })
            .buffered(SET_UPS);
        while let Some((id, set_up)) = ended.next().await {
            if let Err(error) = set_up {
                failed.push((id, error));
            }
        }
        if failed.len() < all {
            for (id, error) in &failed {
                late::unopened(id, error);
            }
            return Ok(());
        }
        let broken = self.listed.iter().filter_map(|(listed, _)| {
            Some(Unserved {
                id: listed.id.as_str().into(),
                cause: Cause::Invalid(self.broken.get(&listed.key)?.clone()),
            })
        });
        let mut reasons: Vec<Unserved> = broken.collect();
        reasons.extend(failed.into_iter().map(|(id, error)| Unserved {
            id: id.into(),
            cause: Cause::SetUp(error),
        }));
        Err(reasons)
    }

    /// Sets up each `fresh` source in the background; a failure is only logged.
    fn follow_up(&self, fresh: Vec<Fresh>) {
        if self.setup == Setup::FirstCall {
            return;
        }
        for Fresh {
            id,
            binds,
            probes,
            opener,
        } in fresh
        {
            let closed = self.closed.clone();
            tokio::spawn(async move {
                if binds {
                    closed.cancelled().await;
                }
                if probes {
                    opener.probe().await;
                } else if let Err(error) = opener.set_up().await {
                    late::unopened(&id, &error);
                }
            });
        }
    }

    /// Each source's key and the fingerprint of its settings, in order.
    fn fingerprints(&self) -> Vec<(String, [u8; 32])> {
        self.listed
            .iter()
            .map(|(listed, fingerprint)| (listed.key.clone(), *fingerprint))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn tunnel(&self, id: &str) -> Option<SharedTunnel> {
        self.mounted
            .get(id)?
            .tunnel
            .as_ref()
            .map(|(_, tunnel)| Arc::clone(tunnel))
    }

    pub(crate) fn broken(&self) -> &BTreeMap<String, String> {
        &self.broken
    }

    /// Ids of the broken sources, sorted.
    pub(crate) fn broken_ids(&self) -> Vec<String> {
        let broken = self.listed.iter().map(|(listed, _)| listed);
        let mut ids: Vec<String> = broken
            .filter(|listed| self.broken.contains_key(&listed.key))
            .map(|listed| listed.id.clone())
            .collect();
        ids.sort_unstable();
        ids
    }

    pub(crate) fn closing(&self) -> TaskTracker {
        self.closing.clone()
    }

    /// Broken if it needs a model this process did not load.
    fn taken(&self, mut listed: Listed) -> (Listed, [u8; 32]) {
        if let Ok(source) = &mut listed.source {
            source.id.clone_from(&listed.id);
            if source
                .privacy
                .as_ref()
                .is_some_and(|privacy| !self.process.loaded(privacy))
            {
                listed.source = Err("privacy.model: not the one loaded at the start".to_owned());
            }
        }
        let secrets = listed.source.iter().flat_map(Source::secrets);
        let fingerprint = digest(&listed, secrets);
        (listed, fingerprint)
    }

    /// Serves what is listed; a source that did not change keeps its connections.
    fn remount(&mut self) -> Vec<Fresh> {
        let mut slots = Vec::with_capacity(self.listed.len());
        let mut mounted = HashMap::with_capacity(self.listed.len());
        let (mut fresh, mut metered) = (Vec::new(), Vec::new());
        let (mut broken, mut new) = (BTreeMap::new(), Vec::new());
        let mut kept = 0;
        for ((listed, fingerprint), fate) in self.listed.iter().zip(self.fates()) {
            let Listed { key, id, labels, .. } = listed;
            let serving = match fate {
                Fate::Serves(source) => Some(source),
                Fate::Broken(reason) => {
                    broken.insert(key.clone(), reason);
                    None
                }
                Fate::Left(reason) => {
                    broken.insert(key.clone(), reason);
                    continue;
                }
            };
            let old = self.mounted.get(key);
            if let Some(old) = old
                && old.fingerprint == *fingerprint
                && old.connection.is_none() == serving.is_none()
            {
                kept += 1;
                slots.push(Slot::Keep(id.clone()));
                mounted.insert(key.clone(), old.clone());
                continue;
            }
            let settings = serving.and_then(tunnel);
            // Reused, so a running call on the old source cannot hold the port against the new one.
            let running = old
                .and_then(|old| old.tunnel.clone())
                .filter(|(running, _)| Some(*running) == settings);
            let connection = serving.map(connection);
            let connected = old.is_some_and(|old| old.connection == connection && old.id == *id);
            let port = serving.and_then(port);
            let binds = running.is_none() && port.is_some();
            let next = Mounted {
                id: id.clone(),
                fingerprint: *fingerprint,
                connection,
                port,
                tunnel: running.or_else(|| Some((settings?, SharedTunnel::default()))),
            };
            new.push(key.clone());
            let mount = match serving {
                None => Mount::broken(id),
                Some(source) => {
                    let check = self.check(id, connected);
                    let tunnel = next.tunnel.as_ref().map_or_default(|(_, tunnel)| Arc::clone(tunnel));
                    let process = Arc::clone(&self.process);
                    let (mount, opener) = late::mount(source.clone(), process, Arc::clone(&check), tunnel);
                    metered.push((id.clone(), source.database.backend, check));
                    fresh.push(Fresh {
                        id: id.clone(),
                        binds,
                        probes: !connected,
                        opener,
                    });
                    mount
                }
            };
            slots.push(Slot::Mount(mount.with_facts(Facts {
                key: key.clone(),
                backend: serving.map(|source| source.database.backend.as_str()),
                labels: labels.clone(),
            })));
            mounted.insert(key.clone(), next);
        }
        match self.server.remount(slots) {
            Ok(removed) => {
                let serving: HashSet<&str> = mounted
                    .values()
                    .filter(|now| now.connection.is_some())
                    .map(|now| &*now.id)
                    .collect();
                for old in self.mounted.values().filter(|old| !serving.contains(&*old.id)) {
                    self.metrics.remove(&old.id);
                }
                for (id, backend, check) in metered {
                    self.metrics.insert(id, backend, check);
                }
                if kept < std::mem::replace(&mut self.mounted, mounted).len() {
                    let closed = CancellationToken::new();
                    let earlier = std::mem::replace(&mut self.closed, closed.clone());
                    self.closing.spawn(async move {
                        let _closed = closed.drop_guard();
                        removed.close().await;
                        earlier.cancelled().await;
                    });
                }
            }
            Err(error) => {
                fresh.clear();
                broken.extend(new.into_iter().map(|key| (key, error.to_string())));
            }
        }
        self.report(broken);
        fresh
    }

    /// The settled check of the running `id` if its database is still the same, else a new one.
    fn check(&self, id: &str, connected: bool) -> Arc<Check> {
        let running = self.metrics.source(id).map(|(_, check)| check);
        running
            .filter(|check| connected && check.settled())
            .unwrap_or_else(|| Arc::new(Check::new(Some(id.into()))))
    }

    fn fates(&self) -> Vec<Fate<'_>> {
        let held = |at: usize| self.mounted.get(&self.listed[at].0.key);
        let id = |at: usize| Some(&*self.listed[at].0.id).filter(|id| valid_id(id));
        let all = 0..self.listed.len();
        let ids = claim(all.clone(), id, |at, id| held(at).is_some_and(|old| old.id == id));
        let port = |at: usize| self.listed[at].0.source.as_ref().ok().and_then(port);
        let ports = claim(
            all.clone().filter(|at| id(*at).is_some_and(|id| ids[id] == *at)),
            port,
            |at, port| held(at).is_some_and(|old| old.port == Some(port)),
        );
        all.map(|at| {
            let Some(id) = id(at) else {
                return Fate::Left("id: must be 1 to 32 letters, digits or dashes".to_owned());
            };
            if ids[id] != at {
                return Fate::Left("id: also used by another source".to_owned());
            }
            let source = match &self.listed[at].0.source {
                Ok(source) => source,
                Err(reason) => return Fate::Broken(reason.clone()),
            };
            match port(at).map(|port| ports[&port]) {
                Some(holder) if holder != at => Fate::Broken(format!(
                    "ssh.local_port: also used by source `{}`",
                    self.listed[holder].0.id
                )),
                _ => Fate::Serves(source),
            }
        })
        .collect()
    }

    /// Logs each new reason once.
    fn report(&mut self, broken: BTreeMap<String, String>) {
        let before = std::mem::replace(&mut self.broken, broken);
        for (listed, _) in &self.listed {
            if let Some(reason) = self.broken.get(&listed.key)
                && before.get(&listed.key) != Some(reason)
            {
                warn!(source = %listed.id, "a source does not serve: {reason}");
            }
        }
    }
}

/// Each source and `broken` entry of a config, whose ids are their keys.
pub(crate) fn listed(sources: &[Source], broken: Vec<Broken>) -> Vec<Listed> {
    let list = |id: String, source| Listed {
        key: id.clone(),
        id,
        labels: BTreeMap::new(),
        source,
    };
    let sources = sources.iter().map(|source| list(source.id.clone(), Ok(source.clone())));
    let broken = broken
        .into_iter()
        .map(|entry| list(entry.id, Err(entry.problems.join("; "))));
    sources.chain(broken).collect()
}

/// SHA-256 over what `configured`'s connect depends on: its SSH tunnel and every
/// database setting but pool, timeout, mode and result limits.
fn connection(configured: &Source) -> [u8; 32] {
    let database::Config {
        backend,
        host,
        port,
        tunnel: _,
        user,
        password,
        name,
        charset,
        ssl,
        ssl_ca,
        ssl_cert,
        ssl_key,
        ssl_verify_cert,
        ssl_verify_identity,
        readonly: _,
        max_pool_size: _,
        connection_timeout: _,
        query_timeout: _,
        max_query_timeout: _,
        page_size: _,
        max_cell_chars: _,
        max_response_chars: _,
    } = &configured.database;
    let ssh = &configured.ssh;
    let secrets = std::iter::once(password.as_ref()).chain(ssh.iter().flat_map(ssh::Config::secrets));
    digest(
        &(
            ssh,
            backend,
            host,
            port,
            user,
            name,
            charset,
            (ssl, ssl_verify_cert, ssl_verify_identity),
            ssl_ca,
            ssl_cert,
            ssl_key,
        ),
        secrets,
    )
}

/// SHA-256 over what `configured`'s SSH tunnel starts from; `None` without SSH.
fn tunnel(configured: &Source) -> Option<[u8; 32]> {
    let ssh = configured.ssh.as_ref()?;
    let database = &configured.database;
    Some(digest(&(ssh, &database.host, database.port), ssh.secrets()))
}

/// SHA-256 over `value`'s `Debug`, which hides secrets, plus the `secrets`.
pub(crate) fn digest<'a>(value: &impl Debug, secrets: impl IntoIterator<Item = Option<&'a SecretString>>) -> [u8; 32] {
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

fn port(source: &Source) -> Option<u16> {
    source.ssh.as_ref()?.local_port
}

/// The source that `has` it already wins, else the first.
fn claim<T: Copy + Eq + Hash>(
    sources: impl Iterator<Item = usize>,
    wants: impl Fn(usize) -> Option<T>,
    has: impl Fn(usize, T) -> bool,
) -> HashMap<T, usize> {
    let mut claims = HashMap::new();
    for (at, wanted) in sources.filter_map(|at| Some((at, wants(at)?))) {
        if has(at, wanted) {
            claims.insert(wanted, at);
        } else {
            claims.entry(wanted).or_insert(at);
        }
    }
    claims
}

pub(crate) fn ping_limit(configured: &Source) -> Duration {
    configured
        .database
        .connection_timeout
        .map_or(PING_TIMEOUT, Duration::from_secs)
}

/// Told from the settings alone, so a source can be listed before its [`Privacy`] is built.
pub(crate) fn mode(configured: &Source) -> Mode {
    let database = &configured.database;
    let privacy = configured.privacy.as_ref();
    let rules = privacy.is_some_and(|privacy| !privacy.rules.is_empty());
    Mode {
        readonly: database.readonly,
        pinned: database.name.is_some(),
        rules,
        masking: rules || privacy.is_some_and(|privacy| privacy.mode == privacy::Mode::Full),
        timeout: Timeout::offered(database.query_timeout, database.max_query_timeout),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use axum::body::{Body, to_bytes};
    use axum::http::{Method, Request, header};
    use dbmcp_config::{Document, LoadOptions};
    use dbmcp_types::http;
    use rmcp::model::Implementation;
    use serde_json::Value;
    use tower::ServiceExt as _;

    use dbmcp_policy::Privacy;

    use super::*;

    pub(crate) fn configured(
        database: database::Config,
        privacy: Option<privacy::Config>,
        ssh: Option<ssh::Config>,
    ) -> Source {
        Source {
            id: Source::DEFAULT_ID.to_owned(),
            database,
            privacy,
            ssh,
        }
    }

    pub(crate) fn sqlite_memory() -> database::Config {
        database::Config {
            backend: database::Backend::Sqlite,
            name: Some(":memory:".into()),
            readonly: true,
            ..database::Config::default()
        }
    }

    pub(crate) fn http_config() -> http::Config {
        http::Config {
            host: http::Config::DEFAULT_HOST.into(),
            port: http::Config::DEFAULT_PORT,
            allowed_origins: http::Config::default_allowed_origins(),
            allowed_hosts: http::Config::default_allowed_hosts(),
            auth_token: None,
            allow_unauthenticated: false,
        }
    }

    pub(crate) async fn call(router: &axum::Router, method: &str, params: &str) -> Value {
        let body = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{params}}}"#);
        let request = Request::builder()
            .method(Method::POST)
            .uri("/mcp/")
            .header(header::HOST, "localhost")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(Body::from(body))
            .expect("build request");
        let response = router.clone().oneshot(request).await.expect("oneshot");
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.expect("body bytes");
        let reply: Value = serde_json::from_slice(&bytes).expect("JSON-RPC reply");
        reply["result"].clone()
    }

    #[test]
    fn the_mode_matches_the_built_privacy() {
        let process = Process::new([]).expect("process builds");
        let rules = "  rules:\n    ssn: { columns: [users.ssn], entity: US_SSN }\n";
        for privacy_mode in ["none", "rules", "full"] {
            for rest in ["", rules, "  categories: [financial]\n"] {
                let yaml = format!(
                    "database:\n  backend: sqlite\n  name: ':memory:'\nprivacy:\n  mode: {privacy_mode}\n{rest}"
                );
                let mut options = LoadOptions::default();
                options.documents = vec![Document::new("test", yaml.as_str())];
                let config = dbmcp_config::load(&options).expect("loads").config;
                let section = config.sources[0].privacy.as_ref();

                let privacy = Privacy::new(&process, section).expect("privacy builds");
                let told = mode(&config.sources[0]);

                assert_eq!(
                    (told.rules, told.masking),
                    (privacy.ruled().is_some(), privacy.masks()),
                    "{yaml}"
                );
            }
        }
    }

    pub(crate) async fn served(sources: &[Source]) -> (Sources, Server, Metrics) {
        let process = Arc::new(Process::new([]).expect("process builds"));
        let metrics = Metrics::default();
        let server = Server::new(Implementation::new("test", "0"), metrics.clone(), Vec::new());
        let configured = Sources::configured(sources, Vec::new(), process, server.clone(), metrics.clone()).await;
        (configured.expect("a source is set up"), server, metrics)
    }

    #[tokio::test]
    async fn each_source_settles_its_own_version_check() {
        let mut replica = configured(sqlite_memory(), None, None);
        replica.id = "replica".to_owned();
        let (_, server, metrics) = served(&[configured(sqlite_memory(), None, None), replica]).await;
        let settled = || {
            let check = |id| metrics.source(id).expect("metered").1.settled();
            [check(Source::DEFAULT_ID), check("replica")]
        };
        assert_eq!(settled(), [false, false], "a start connects to nothing");

        assert!(server.ping().await);

        assert!(settled().contains(&true));
    }

    #[tokio::test]
    async fn a_configured_source_is_served_with_its_instructions_and_mode() {
        let (_, server, _) = served(&[configured(sqlite_memory(), None, None)]).await;
        let router = crate::http::router(move || server.clone(), &http_config(), &CancellationToken::new());

        let initialized = call(
            &router,
            "initialize",
            r#"{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}"#,
        )
        .await;
        let instructions = initialized["instructions"].as_str().expect("instructions");
        assert!(instructions.contains("This server is read-only."), "{instructions}");

        let listed = call(&router, "tools/list", "{}").await;
        let mut names: Vec<&str> = listed["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name"))
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["explain", "objects", "read"]);
    }

    fn fingerprint(source: &Source) -> [u8; 32] {
        digest(source, source.secrets())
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

    pub(crate) async fn tools(server: &Server) -> Vec<String> {
        let server = server.clone();
        let router = crate::http::router(move || server.clone(), &http_config(), &CancellationToken::new());
        let reply = call(&router, "tools/list", "{}").await;
        let mut names: Vec<String> = reply["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name").to_owned())
            .collect();
        names.sort_unstable();
        names
    }

    #[test]
    fn a_changed_secret_changes_the_fingerprint() {
        for (old, new) in secrets("old-secret").iter().zip(&secrets("new-secret")) {
            assert_eq!(format!("{old:?}"), format!("{new:?}"), "secrets never show in Debug");
            assert_ne!(fingerprint(old), fingerprint(new), "{old:?}");
        }
    }

    #[test]
    fn credentials_count_as_how_a_source_connects_and_pool_settings_do_not() {
        let running = configured(sqlite_memory(), None, None);
        let edited = |edit: fn(&mut database::Config)| {
            let mut database = sqlite_memory();
            edit(&mut database);
            connection(&configured(database, None, None))
        };

        assert_ne!(connection(&running), edited(|db| db.user = "other".into()));
        assert_ne!(
            connection(&running),
            edited(|db| db.password = Some("new".to_owned().into()))
        );
        assert_ne!(connection(&running), edited(|db| db.ssl = true));
        assert_ne!(connection(&running), edited(|db| db.ssl_verify_identity = false));
        assert_eq!(connection(&running), edited(|db| db.max_pool_size = 2));
        assert_eq!(connection(&running), edited(|db| db.connection_timeout = Some(1)));
    }

    #[test]
    fn a_remount_tells_each_outcome_in_listed_order() {
        let list = |entries: &[(&str, u8)]| -> Vec<(String, [u8; 32])> {
            entries
                .iter()
                .map(|&(key, print)| (key.to_owned(), [print; 32]))
                .collect()
        };
        let before = list(&[("e", 1), ("d", 1), ("c", 1), ("b", 1), ("a", 1)]);
        let after = list(&[("z", 1), ("b", 1), ("d", 2), ("y", 1), ("a", 1)]);

        let keys = |keys: [&str; 2]| keys.map(str::to_owned).to_vec();
        assert_eq!(
            Remounted::between(&before, &after),
            Remounted {
                added: keys(["z", "y"]),
                changed: vec!["d".to_owned()],
                kept: keys(["b", "a"]),
                removed: keys(["e", "c"]),
            }
        );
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
            let mut options = LoadOptions::default();
            options.config_files = vec!["dbmcp.yaml".into()];
            options.working_dir = dir.path().to_path_buf();
            dbmcp_config::load(&options).expect("config loads").config
        };
        let (first, second) = (config(), config());

        assert_eq!(fingerprint(&first.sources[0]), fingerprint(&second.sources[0]));
    }

    fn sqlite(id: &str) -> Source {
        Source {
            id: id.to_owned(),
            ..configured(sqlite_memory(), None, None)
        }
    }

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|&key| key.to_owned()).collect()
    }

    #[tokio::test]
    async fn an_added_source_is_mounted_beside_the_kept_ones() {
        let (mut sources, server, _) = served(&[sqlite("sales"), sqlite("crm")]).await;

        let remounted = sources.apply(
            listed(&[sqlite("sales"), sqlite("crm"), sqlite("hr")], Vec::new()),
            None,
        );

        assert_eq!(
            remounted,
            Remounted {
                added: keys(&["hr"]),
                kept: keys(&["sales", "crm"]),
                ..Remounted::default()
            }
        );
        assert!(tools(&server).await.contains(&"hr_read".to_owned()));
    }

    #[tokio::test]
    async fn a_removed_source_is_unmounted_and_unmetered() {
        let (mut sources, server, metrics) = served(&[sqlite("sales"), sqlite("crm"), sqlite("hr")]).await;

        let remounted = sources.apply(listed(&[sqlite("sales"), sqlite("crm")], Vec::new()), None);

        assert_eq!(remounted.removed, keys(&["hr"]));
        assert!(!tools(&server).await.contains(&"hr_read".to_owned()));
        assert!(metrics.source("hr").is_none());
        assert!(metrics.source("sales").is_some());
    }

    #[tokio::test]
    async fn only_the_changed_source_is_rebuilt() {
        let (mut sources, server, _) = served(&[sqlite("sales"), sqlite("crm")]).await;
        let mut writable = sqlite("sales");
        writable.database.readonly = false;

        let remounted = sources.apply(listed(&[writable, sqlite("crm")], Vec::new()), None);

        assert_eq!(
            remounted,
            Remounted {
                changed: keys(&["sales"]),
                kept: keys(&["crm"]),
                ..Remounted::default()
            }
        );
        assert!(tools(&server).await.contains(&"sales_write".to_owned()));
    }

    #[tokio::test]
    async fn a_second_source_renames_the_first_ones_tools() {
        let (mut sources, server, _) = served(&[sqlite("sales")]).await;
        assert!(tools(&server).await.contains(&"read".to_owned()));

        let remounted = sources.apply(listed(&[sqlite("sales"), sqlite("crm")], Vec::new()), None);

        assert_eq!(remounted.kept, keys(&["sales"]), "a new name keeps its connections");
        let tools = tools(&server).await;
        assert!(
            tools.contains(&"sales_read".to_owned()) && tools.contains(&"crm_read".to_owned()),
            "{tools:?}"
        );
    }

    #[tokio::test]
    async fn a_delta_leaves_the_sources_it_does_not_name() {
        let (mut sources, server, _) = served(&[sqlite("sales"), sqlite("crm"), sqlite("hr")]).await;
        let mut writable = sqlite("crm");
        writable.database.readonly = false;

        let remounted = sources.apply(listed(&[writable], Vec::new()), Some(keys(&["hr"])));

        assert_eq!(
            remounted,
            Remounted {
                changed: keys(&["crm"]),
                kept: keys(&["sales"]),
                removed: keys(&["hr"]),
                ..Remounted::default()
            }
        );
        let tools = tools(&server).await;
        assert!(tools.contains(&"sales_read".to_owned()), "{tools:?}");
        assert!(tools.contains(&"crm_write".to_owned()), "{tools:?}");
        assert!(!tools.contains(&"hr_read".to_owned()), "{tools:?}");
    }
}

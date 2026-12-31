//! [`Fleet`]: the sources the server serves, from the config or from a [`Catalog`](crate::Catalog).
//!
//! The start picks one; nothing outside this module asks which again.

use std::sync::Arc;

use dbmcp_config::{Broken, Entries};
use dbmcp_mcp::Server;
use dbmcp_policy::Process;
use dbmcp_types::Source;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::error::ErrorKind;
use crate::follower::{Feed, Followed, Follower};
use crate::metrics::Metrics;
use crate::sources::{Remounted, Sources, listed};

pub(crate) struct Fleet {
    kind: Kind,
    /// What the sources are served with; changed only by a reload that changes them.
    entries: watch::Sender<Arc<Entries>>,
}

enum Kind {
    /// A reload replaces them.
    Config(Sources),
    /// A reload leaves its sources alone.
    Catalog(Catalogued),
}

struct Catalogued {
    followed: watch::Receiver<Followed>,
    /// Sent to have the catalog read again.
    reread: watch::Sender<Arc<Entries>>,
    /// The follower's sources, replaced ones included.
    closing: TaskTracker,
    /// `Some` until [`Fleet::follow`].
    follower: Option<Follower>,
    /// `Some` from [`Fleet::follow`] until [`Fleet::close`].
    task: Option<JoinHandle<()>>,
}

impl Fleet {
    /// `server` must hold no sources yet; `entries` holds those of the start load.
    pub(crate) async fn start(
        feed: Option<Feed>,
        entries: watch::Sender<Arc<Entries>>,
        sources: &[Source],
        broken: Vec<Broken>,
        process: Arc<Process>,
        server: Server,
        metrics: Metrics,
    ) -> Result<Self, ErrorKind> {
        let Some(feed) = feed else {
            let sources = Sources::configured(sources, broken, process, server, metrics).await?;
            return Ok(Self {
                kind: Kind::Config(sources),
                entries,
            });
        };
        let started = Arc::clone(&entries.borrow());
        let follower = Follower::start(feed, started, process, server, metrics).await?;
        Ok(Self {
            kind: Kind::Catalog(Catalogued {
                followed: follower.followed(),
                reread: follower.entries(),
                closing: follower.closing(),
                follower: Some(follower),
                task: None,
            }),
            entries,
        })
    }

    /// The sources whose settings are valid; none once a catalog is [followed](Fleet::follow).
    pub(crate) fn valid(&self) -> Vec<&Source> {
        match &self.kind {
            Kind::Config(sources) => sources.valid().collect(),
            Kind::Catalog(catalogued) => catalogued.follower.iter().flat_map(Follower::valid).collect(),
        }
    }

    /// Follows the catalog until `stop`; a config has nothing to follow.
    pub(crate) fn follow(&mut self, stop: CancellationToken) {
        if let Kind::Catalog(catalogued) = &mut self.kind
            && let Some(follower) = catalogued.follower.take()
        {
            catalogued.task = Some(tokio::spawn(follower.follow(stop)));
        }
    }

    /// What `/readyz` answers from, if not from a ping.
    pub(crate) fn readable(&self) -> Option<watch::Receiver<Followed>> {
        match &self.kind {
            Kind::Catalog(catalogued) => Some(catalogued.followed.clone()),
            Kind::Config(_) => None,
        }
    }

    /// A catalog keeps its sources; a broken one has it read again, as a file it lacked may exist now.
    pub(crate) fn apply(&mut self, sources: &[Source], broken: Vec<Broken>, entries: Entries) -> Remounted {
        let changed = self.entries.send_if_modified(|running| {
            let changed = **running != entries;
            if changed {
                *running = Arc::new(entries);
            }
            changed
        });
        match &mut self.kind {
            Kind::Config(running) => running.apply(listed(sources, broken), None),
            Kind::Catalog(catalogued) => {
                if changed || !catalogued.followed.borrow().broken.is_empty() {
                    catalogued.reread.send_replace(Arc::clone(&self.entries.borrow()));
                }
                Remounted::default()
            }
        }
    }

    /// Whether `entries` name a model other than the one the catalog is read with.
    pub(crate) fn remodels(&self, entries: &Entries) -> bool {
        match &self.kind {
            Kind::Config(_) => false,
            Kind::Catalog(_) => self.entries.borrow().model() != entries.model(),
        }
    }

    /// Ids of the broken sources, sorted.
    pub(crate) fn broken(&self) -> Vec<String> {
        match &self.kind {
            Kind::Config(sources) => sources.broken_ids(),
            Kind::Catalog(catalogued) => catalogued.followed.borrow().broken.clone(),
        }
    }

    pub(crate) fn degraded(&self) -> bool {
        match &self.kind {
            Kind::Config(sources) => !sources.broken().is_empty(),
            Kind::Catalog(catalogued) => catalogued.followed.borrow().degraded(),
        }
    }

    /// Resolves once [`Fleet::broken`] or [`Fleet::degraded`] may tell otherwise; never for a config.
    ///
    /// Cancel-safe.
    pub(crate) async fn changed(&mut self) {
        if let Kind::Catalog(catalogued) = &mut self.kind
            && catalogued.followed.changed().await.is_ok()
        {
            return;
        }
        std::future::pending::<()>().await;
    }

    /// Shuts `server` down and closes every pool, those a reload or the catalog replaced included.
    ///
    /// Unbounded: the caller times it out.
    pub(crate) async fn close(&mut self, server: &Server) {
        if let Kind::Catalog(catalogued) = &mut self.kind
            && let Some(task) = catalogued.task.take()
        {
            // It ends abnormally only by a panic, which cannot leave a swap half done.
            let _ = task.await;
        }
        let closing = self.closing();
        closing.close();
        tokio::join!(server.shutdown(), closing.wait());
    }

    #[cfg(test)]
    pub(crate) fn sources(&self) -> &Sources {
        match &self.kind {
            Kind::Config(sources) => sources,
            Kind::Catalog(_) => panic!("a catalog's sources are the follower's"),
        }
    }

    #[cfg(test)]
    pub(crate) async fn step(&mut self) -> bool {
        match &mut self.kind {
            Kind::Catalog(Catalogued {
                follower: Some(follower),
                ..
            }) => follower.step().await,
            Kind::Config(_) | Kind::Catalog(_) => panic!("only a catalog not yet followed steps by hand"),
        }
    }

    pub(crate) fn closing(&self) -> TaskTracker {
        match &self.kind {
            Kind::Config(sources) => sources.closing(),
            Kind::Catalog(catalogued) => catalogued.closing.clone(),
        }
    }
}

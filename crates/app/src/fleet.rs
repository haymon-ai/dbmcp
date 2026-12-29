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

use crate::catalog::Readiness;
use crate::error::ErrorKind;
use crate::follower::{Feed, Followed, Follower};
use crate::metrics::Metrics;
use crate::reload::{Reloaded, replace};
use crate::sources::{Sources, listed};

pub(crate) struct Fleet(Kind);

enum Kind {
    /// A reload replaces them.
    Config(Sources),
    /// A reload leaves its sources alone.
    Catalog(Catalogued),
}

struct Catalogued {
    followed: watch::Receiver<Followed>,
    /// What the catalog is read with; a reload replaces it.
    entries: watch::Sender<Arc<Entries>>,
    /// The follower's sources, replaced ones included.
    closing: TaskTracker,
    /// `Some` until [`Fleet::follow`].
    follower: Option<Follower>,
    /// `Some` from [`Fleet::follow`] until [`Fleet::close`].
    task: Option<JoinHandle<()>>,
}

impl Fleet {
    /// Serves the catalog of `feed`, else `sources` beside the `broken` entries; `server` must hold no sources yet.
    pub(crate) async fn start(
        feed: Option<Feed>,
        sources: &[Source],
        broken: Vec<Broken>,
        process: Arc<Process>,
        server: Server,
        metrics: Metrics,
    ) -> Result<Self, ErrorKind> {
        let Some(feed) = feed else {
            let sources = Sources::configured(sources, broken, process, server, metrics).await?;
            return Ok(Self(Kind::Config(sources)));
        };
        let follower = Follower::start(feed, process, server, metrics).await?;
        Ok(Self(Kind::Catalog(Catalogued {
            followed: follower.followed(),
            entries: follower.entries(),
            closing: follower.closing(),
            follower: Some(follower),
            task: None,
        })))
    }

    /// Follows the catalog until `stop`; a config has nothing to follow.
    pub(crate) fn follow(&mut self, stop: CancellationToken) {
        if let Kind::Catalog(catalogued) = &mut self.0
            && let Some(follower) = catalogued.follower.take()
        {
            catalogued.task = Some(tokio::spawn(follower.follow(stop)));
        }
    }

    /// What `/readyz` answers from, if not from a ping.
    pub(crate) fn readable(&self, readiness: Readiness) -> Option<watch::Receiver<Followed>> {
        match (&self.0, readiness) {
            (Kind::Catalog(catalogued), Readiness::Catalog) => Some(catalogued.followed.clone()),
            (Kind::Config(_), _) | (Kind::Catalog(_), Readiness::AnySource) => None,
        }
    }

    /// A config: serves its `sources` beside the `broken` entries in place of the running ones.
    /// A catalog: reads it with the `entries` from its next read on.
    pub(crate) fn apply(&mut self, sources: &[Source], broken: Vec<Broken>, entries: Entries) -> Reloaded {
        match &mut self.0 {
            Kind::Config(running) => replace(running, listed(sources, broken)),
            Kind::Catalog(catalogued) => {
                catalogued.entries.send_replace(Arc::new(entries));
                Reloaded::default()
            }
        }
    }

    /// Whether `entries` name a model other than the one the catalog is read with.
    pub(crate) fn remodels(&self, entries: &Entries) -> bool {
        match &self.0 {
            Kind::Config(_) => false,
            Kind::Catalog(catalogued) => catalogued.entries.borrow().model() != entries.model(),
        }
    }

    /// Ids of the broken sources, sorted.
    pub(crate) fn broken(&self) -> Vec<String> {
        match &self.0 {
            Kind::Config(sources) => sources.broken_ids(),
            Kind::Catalog(catalogued) => catalogued.followed.borrow().broken.clone(),
        }
    }

    pub(crate) fn degraded(&self) -> bool {
        match &self.0 {
            Kind::Config(sources) => !sources.broken().is_empty(),
            Kind::Catalog(catalogued) => catalogued.followed.borrow().degraded(),
        }
    }

    /// Resolves once [`Fleet::broken`] or [`Fleet::degraded`] may tell otherwise; never for a config.
    ///
    /// Cancel-safe.
    pub(crate) async fn changed(&mut self) {
        if let Kind::Catalog(catalogued) = &mut self.0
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
        let closing = match &mut self.0 {
            Kind::Config(sources) => sources.closing(),
            Kind::Catalog(catalogued) => {
                if let Some(task) = catalogued.task.take() {
                    // It ends abnormally only by a panic, which cannot leave a swap half done.
                    let _ = task.await;
                }
                catalogued.closing.clone()
            }
        };
        closing.close();
        tokio::join!(server.shutdown(), closing.wait());
    }

    #[cfg(test)]
    pub(crate) fn sources(&self) -> &Sources {
        match &self.0 {
            Kind::Config(sources) => sources,
            Kind::Catalog(_) => panic!("a catalog's sources are the follower's"),
        }
    }

    /// Applies the catalog's next change by hand, before [`Fleet::follow`].
    #[cfg(test)]
    pub(crate) async fn step(&mut self) -> bool {
        match &mut self.0 {
            Kind::Catalog(Catalogued {
                follower: Some(follower),
                ..
            }) => follower.step().await,
            Kind::Config(_) | Kind::Catalog(_) => panic!("only a catalog not yet followed steps by hand"),
        }
    }

    /// The pools that close and those that closed.
    #[cfg(test)]
    pub(crate) fn closing(&self) -> TaskTracker {
        match &self.0 {
            Kind::Config(sources) => sources.closing(),
            Kind::Catalog(catalogued) => catalogued.closing.clone(),
        }
    }
}

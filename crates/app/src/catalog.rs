//! [`Catalog`]: sources a build keeps outside the config, each changed on its own.

use std::collections::BTreeMap;

use dbmcp_config::Entries;
use dbmcp_types::Source;

use crate::storage::BoxFuture;

/// Where the served sources come from; see [`App::catalog`](crate::App::catalog).
///
/// If the first snapshot cannot be read, the start fails. Later the last
/// sources keep serving, and the status is
/// [degraded](crate::Status::degraded) until a read succeeds. A panic counts
/// as a failed read. No read has a time limit, so bound any network call.
///
/// Errors must be value-free: they are logged, never sent to a client.
pub trait Catalog: Send + Sync + 'static {
    /// Every source, in the order the tools are listed.
    ///
    /// `entries` checks one entry of settings; using it is optional.
    /// Also read again once a hotreload applied that changed `entries`, such as
    /// a `${}` variable, or while a source is broken. Sources that depend on
    /// anything else, such as an extension's section or a file, need
    /// [`Changes::Resync`] when it changes.
    fn snapshot<'a>(&'a self, entries: &'a Entries) -> BoxFuture<'a, Result<Snapshot, String>>;

    /// What changed after `since`; asked every second, so it must be cheap when nothing did.
    fn changes<'a>(&'a self, since: i64, entries: &'a Entries) -> BoxFuture<'a, Result<Changes, String>>;

    /// Resolves when a change can be read, so it applies at once. Cancel-safe.
    ///
    /// Without such a signal, return [`pending`](std::future::pending).
    fn woken(&self) -> BoxFuture<'_, ()>;

    /// How the sources up to `applied.upto` ended. Must not block.
    ///
    /// Called once the start succeeded up to the first snapshot, then after every applied change.
    fn settled(&self, applied: &Applied) {
        let _ = applied;
    }
}

/// Every source of a [`Catalog`] at one point.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub sources: Vec<Listed>,
    /// The newest change it holds.
    pub upto: i64,
}

/// The answer of [`Catalog::changes`].
#[derive(Clone, Debug)]
pub enum Changes {
    Unchanged,
    Delta {
        /// Each once, as it is now; new ones are listed last.
        changed: Vec<Listed>,
        /// Keys of the sources that are gone.
        gone: Vec<String>,
        /// The newest change it holds.
        upto: i64,
    },
    /// The changes after `since` are not known: read the snapshot, again until that succeeds.
    Resync,
}

/// One source of a [`Catalog`]; any difference, labels included, replaces the running one.
#[derive(Clone, Debug)]
pub struct Listed {
    /// Tells the source apart, so it must be unique; the id, if nothing lasts longer.
    pub key: String,
    /// Names the source to clients, in place of [`Source::id`].
    ///
    /// An id that is no [`SourceId`](crate::SourceId), or one another source has,
    /// makes this source broken until that changes.
    pub id: String,
    /// For guards and observers; may be empty. Never sent to a client.
    pub labels: BTreeMap<String, String>,
    /// Checked settings, or why the source is broken; the reason is logged, never sent to a client.
    pub source: Result<Source, String>,
}

/// What [`Catalog::settled`] gets.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The change or snapshot this is about.
    pub upto: i64,
    /// Every broken source, by key, with the reason.
    ///
    /// Covers settings, ids and a fixed `ssh.local_port` another source has.
    /// A tunnel or database that fails later is only logged.
    pub broken: BTreeMap<String, String>,
}

/// When the tunnel and privacy of a [`Catalog`]'s sources are set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setup {
    /// Before the server serves, which reports a bad key early.
    ///
    /// The start fails if there are sources and none can be set up. Later ones are
    /// set up in the background and pinged once; a failure is only logged.
    Start,
    /// At the source's first call; suits many sources.
    FirstCall,
}

/// What `/readyz` asks for; see [`App::readiness`](crate::App::readiness).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Readiness {
    /// Any source's database answers.
    #[default]
    AnySource,
    /// The last read of the [`Catalog`] succeeded, even with no sources.
    Catalog,
}

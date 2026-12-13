//! The server mode: read-only or read-write, pinned or unpinned.
//!
//! The CLI builds one [`Mode`] from the database config and hands it to the
//! backend, which picks its tool set and instructions from it. Database-level
//! read-only enforcement still reads the database config.

/// Which tools a backend registers and which instructions it serves.
///
/// A database is pinned when the config names one; a `SQLite` file always
/// does, so `SQLite` is always pinned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// No `write` tool; requests carry no `database` parameter.
    ReadOnlyPinned,
    /// No `write` tool; requests take a `database` parameter.
    ReadOnlyUnpinned,
    /// `write` registered; requests carry no `database` parameter.
    ReadWritePinned,
    /// `write` registered; requests take a `database` parameter.
    ReadWriteUnpinned,
}

impl Mode {
    /// Returns the mode for a `read_only` flag and whether a database is `pinned`.
    #[must_use]
    pub const fn new(read_only: bool, pinned: bool) -> Self {
        match (read_only, pinned) {
            (true, true) => Self::ReadOnlyPinned,
            (true, false) => Self::ReadOnlyUnpinned,
            (false, true) => Self::ReadWritePinned,
            (false, false) => Self::ReadWriteUnpinned,
        }
    }
}

//! Fixture files under this crate's `data` folder.

use std::path::PathBuf;

/// The fixture at `relative` under `data`, such as `ssh/openssh_ed25519`.
#[must_use]
pub fn path(relative: &str) -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/data")).join(relative)
}

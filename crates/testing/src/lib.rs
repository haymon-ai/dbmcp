//! Test helpers shared by the dbmcp crates.
//!
//! No crate this one depends on may dev-depend on it: its unit tests would link
//! two copies of itself (guard: `tests/integration/main.rs`).

pub mod data;
pub mod env;
pub mod log;
pub mod net;
pub mod process;
pub mod tools;

/// A fixed privacy key of 32 bytes.
pub const PRIVACY_KEY: &str = "0123456789abcdef0123456789abcdef";

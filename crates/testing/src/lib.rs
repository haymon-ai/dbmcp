//! Test helpers shared by the dbmcp crates.
//!
//! Only dev-dependencies use this crate. A crate that this crate depends on
//! must never dev-depend on it: its unit tests would link two copies of
//! itself. `tests/integration/main.rs` checks this rule.

pub mod data;
pub mod env;
pub mod log;
pub mod net;
pub mod process;

/// A fixed privacy key of 32 bytes.
pub const PRIVACY_KEY: &str = "0123456789abcdef0123456789abcdef";

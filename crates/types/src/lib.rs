//! Plain dbmcp configuration types and privacy vocabulary.
//!
//! # Security
//!
//! The database password, SSH password and key passphrase, privacy key, HTTP
//! auth token, and telemetry header values are stored as
//! [`secrecy::SecretString`], so their values never reach [`Debug`] output.
//! Each section lists its secrets in `secrets()`, which destructures `Self`
//! without `..`: a new field must be sorted as secret or not to compile.

mod config;
pub mod database;
pub mod http;
mod logging;
pub mod privacy;
mod source;
pub mod ssh;
pub mod telemetry;
mod transport;

pub use config::Config;
pub use logging::LogLevel;
pub use source::{Source, SourceId, SourceIdError};
pub use transport::Transport;

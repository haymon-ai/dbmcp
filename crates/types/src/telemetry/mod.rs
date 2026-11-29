//! Telemetry settings: mode, endpoint, and install channel.

mod channel;
mod config;
mod mode;

pub use channel::Channel;
pub use config::{CLIENT_HEADERS, Config};
pub use mode::Mode;

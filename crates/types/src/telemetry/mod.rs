//! Telemetry settings: mode, sink, destination, and install channel.

mod channel;
mod config;
mod destination;
mod mode;
mod off;
mod sink;

pub use channel::Channel;
pub use config::{CLIENT_HEADERS, Config};
pub use destination::Destination;
pub use mode::Mode;
pub use off::Off;
pub use sink::Sink;

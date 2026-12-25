//! Code every SQL backend shares: [`ToolError`] and its MCP wire form, and
//! the four tool shapes ([`tools`]).

mod error;
#[cfg(feature = "testing")]
pub mod testing;
pub mod tools;

pub use error::ToolError;

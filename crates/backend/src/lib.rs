//! Code every SQL backend shares: [`ToolError`] and its MCP wire form.

mod error;
#[cfg(feature = "testing")]
pub mod testing;

pub use error::ToolError;

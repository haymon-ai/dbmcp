//! Tool logic: one `impl SqliteSource` block per MCP tool, called from [`tool`](crate::tool).

mod explain;
mod objects;
mod read;
mod write;

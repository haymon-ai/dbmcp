//! Tool logic: one `impl MysqlSource` block per MCP tool, called from [`tool`](crate::tool).

mod explain;
mod objects;
mod read;
mod write;

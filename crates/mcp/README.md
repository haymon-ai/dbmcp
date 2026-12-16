# dbmcp-mcp

[![Crates.io](https://img.shields.io/crates/v/dbmcp-mcp.svg)](https://crates.io/crates/dbmcp-mcp)
[![Docs.rs](https://docs.rs/dbmcp-mcp/badge.svg)](https://docs.rs/dbmcp-mcp)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

MCP adapter for [dbmcp](https://dbmcp.haymon.ai) — the privacy first MCP server for SQL databases.

## What you get

- `ToolDefinition`, `ToolExecution` and `ToolManager` for the four dbmcp MCP tools (`objects`, `read`, `write`, `explain`)
- Tool input/output JSON schemas built from the `dbmcp-source` types
- `validate`: argument checks that refuse as invalid params
- `Features`: the tools and instructions a source brings
- `Server` wrapper advertising server info and source instructions to clients
- `CallObserver`, added with `Server::with_observer`: sees one `CallRecord` per routed tool call (tool, `Outcome`, client, protocol, refusal gate, result size, duration) and each client handshake; a `Server` without observers records nothing
- `Outcome`: how a tool call ended, with its `error_type` spelling

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

# dbmcp-backend

[![Crates.io](https://img.shields.io/crates/v/dbmcp-backend.svg)](https://crates.io/crates/dbmcp-backend)
[![Docs.rs](https://docs.rs/dbmcp-backend/badge.svg)](https://docs.rs/dbmcp-backend)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

Code every SQL backend of [dbmcp](https://dbmcp.haymon.ai) shares — the privacy first MCP server for SQL databases.

## What you get

- `ToolError`: the error a tool call returns, and its MCP wire form
- `tools`: the four tool shapes (`objects`, `read`, `write`, `explain`) and `ToolDescription`, the text a source adds

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

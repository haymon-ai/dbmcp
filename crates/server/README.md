# dbmcp-server

[![Crates.io](https://img.shields.io/crates/v/dbmcp-server.svg)](https://crates.io/crates/dbmcp-server)
[![Docs.rs](https://docs.rs/dbmcp-server/badge.svg)](https://docs.rs/dbmcp-server)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

Shared MCP server primitives for [dbmcp](https://dbmcp.haymon.ai) — the privacy first MCP server for SQL databases.

## What you get

- Request/response schemas for every dbmcp MCP tool (`objects`, `read`, `write`, `explain`)
- `schemars`-derived JSON schemas
- `listing` module (`Cursor`, `paginate`, `list_objects`) for paging big result sets across MCP calls
- `serde` module (`non_blank`) for request fields where a blank value counts as unset
- `Server` wrapper advertising server info and backend instructions to clients

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

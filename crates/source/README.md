# dbmcp-source

[![Crates.io](https://img.shields.io/crates/v/dbmcp-source.svg)](https://crates.io/crates/dbmcp-source)
[![Docs.rs](https://docs.rs/dbmcp-source/badge.svg)](https://docs.rs/dbmcp-source)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

Types every source of [dbmcp](https://dbmcp.haymon.ai) shares — the privacy first MCP server for SQL databases.

A source is a configured, live database. This crate holds what every source shares, with no MCP code.

## What you get

- `Source` trait: a source's mode, error redaction, health check and shutdown
- `Mode`: what a source offers, fixed for the life of the process
- Request types every source shares, and the response types of the four tools
- `listing` module (`Cursor`, `Page`) for paging result sets
- `truncate` module for the row caps

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

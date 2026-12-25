# dbmcp-backend

[![Crates.io](https://img.shields.io/crates/v/dbmcp-backend.svg)](https://crates.io/crates/dbmcp-backend)
[![Docs.rs](https://docs.rs/dbmcp-backend/badge.svg)](https://docs.rs/dbmcp-backend)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

What the MySQL, PostgreSQL and SQLite sources share, part of [dbmcp](https://dbmcp.haymon.ai).

## What you get

- `ToolError`: the error a source's tool call returns (a failed or refused statement, or an error already in MCP wire form), and its conversion to `rmcp::model::ErrorData` with the statement's value-free `kind` and `gate`

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

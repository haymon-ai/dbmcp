# dbmcp-app

[![Crates.io](https://img.shields.io/crates/v/dbmcp-app.svg)](https://crates.io/crates/dbmcp-app)
[![Docs.rs](https://docs.rs/dbmcp-app/badge.svg)](https://docs.rs/dbmcp-app)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

Application builder and lifecycle for [dbmcp](https://dbmcp.haymon.ai) — the privacy first MCP server for SQL databases.

This crate is an internal component of `dbmcp` and is not intended for direct use. Install the server with `cargo install dbmcp` instead.

## What you get

- `App::new(name, version).description(..).homepage(..).run()`: the whole process from a synchronous `main`, including the Tokio runtime
- `command`, `load_options` and `App::run_with(options)`: the same, for a build with its own arguments
- The `transport` setting picks `stdio` or `http` (Streamable HTTP)
- `GET /healthz` and `GET /readyz` probes under the HTTP transport
- A failed start is reported on stderr and answered on the stdio handshake, so the client shows why
- Tracing setup, shutdown budgets, and server bootstrap for every supported backend

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

# dbmcp-cli

[![Crates.io](https://img.shields.io/crates/v/dbmcp-cli.svg)](https://crates.io/crates/dbmcp-cli)
[![Docs.rs](https://docs.rs/dbmcp-cli/badge.svg)](https://docs.rs/dbmcp-cli)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

Command-line interface for [dbmcp](https://dbmcp.haymon.ai) — the privacy first MCP server for SQL databases.

This crate is an internal component of `dbmcp` and is not intended for direct use. Install the server with `cargo install dbmcp` instead.

## What you get

- Two flags only, `--config-file` and `--env-file`; every setting comes from env vars, env files, or YAML config files
- The `transport` setting picks `stdio` or `http` (Streamable HTTP)
- A failed start is reported on stderr and answered on the stdio handshake, so the client shows why
- `GET /healthz` and `GET /readyz` probes under the HTTP transport
- Tracing setup and server bootstrap for every supported backend
- `run()` entry point used by the `dbmcp` binary

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

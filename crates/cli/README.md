# dbmcp-cli

[![Crates.io](https://img.shields.io/crates/v/dbmcp-cli.svg)](https://crates.io/crates/dbmcp-cli)
[![Docs.rs](https://docs.rs/dbmcp-cli/badge.svg)](https://docs.rs/dbmcp-cli)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

Command-line interface for [dbmcp](https://dbmcp.haymon.ai) — the privacy first MCP server for SQL databases.

This crate is an internal component of `dbmcp` and is not intended for direct use. Install the server with `cargo install dbmcp` instead.

## What you get

- Three flags only: `--config-file` and `--env-file` name files, `--check` checks the config without serving; every setting comes from env vars, env files, or YAML config files
- `command` and `load_options`, for a build that adds its own arguments or subcommands
- A value-free line for a rejected command line, so the app can answer the stdio handshake without echoing arguments

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

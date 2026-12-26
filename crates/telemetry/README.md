# dbmcp-telemetry

[![Crates.io](https://img.shields.io/crates/v/dbmcp-telemetry.svg)](https://crates.io/crates/dbmcp-telemetry)
[![Docs.rs](https://docs.rs/dbmcp-telemetry/badge.svg)](https://docs.rs/dbmcp-telemetry)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

OTLP usage metrics for [dbmcp](https://dbmcp.haymon.ai) — the privacy first MCP server for SQL databases.

This crate is an internal component of `dbmcp` and is not intended for direct use. Install the server with `cargo install dbmcp` instead.

## What you get

- `start()` builds an OTLP/HTTP (protobuf, delta temporality) meter provider from the resolved telemetry settings; no global provider is installed
- Seven counters and three histograms under the scope `dbmcp`: the counters `dbmcp.process.starts`, `dbmcp.process.ready`, `dbmcp.process.exits`, `dbmcp.tool.calls`, `dbmcp.policy.refusals`, `dbmcp.config.reloads`, `dbmcp.uptime`, and the histograms `dbmcp.tool.duration`, `dbmcp.tool.output.size`, and `dbmcp.policy.catalog.rounds`
- `tool_call()` recorder, taking the tool name, outcome, client name, protocol version, and duration; a no-op while telemetry is off
- `tool_output()` recorder, taking the tool name, the result's size in chars, and whether a size cap cut it; a no-op while telemetry is off
- `record_catalog_rounds()` recorder, taking the catalog rounds one statement's column-rule check took; a no-op while telemetry is off
- `record_refusal()` recorder, taking the tool name and the column-rule check that refused a statement; records nothing for an unknown check and is a no-op while telemetry is off
- `record_reload()` recorder, taking how one hot-reload attempt ended: its refusal kind, or none once it applied; records nothing for an unknown kind and is a no-op while telemetry is off
- Value-free attributes only: closed value lists and a guarded client name; never SQL, data, error text, or identifiers
- An HTTP client that rebuilds each request from the body alone, so no `OTEL_*` header or endpoint reaches the wire; 512 KiB request cap, no redirects, rustls, Happy Eyeballs connects (`ureq-eyeballs`)
- `log` mode prints each request's length and SHA-256 and a decoded JSON view to stderr (a hex dump of the body at `debug`) and sends nothing
- `Telemetry::shutdown` waits up to 2.5 seconds for an export already running, counts the exit under its `ExitReason`, then sends the last export within 3 seconds (5.5 seconds in all), so a hung collector never delays exit for long

What is sent, and how to turn it off: [Telemetry](https://dbmcp.haymon.ai/configuration/telemetry).

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

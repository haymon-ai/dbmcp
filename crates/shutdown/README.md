# dbmcp-shutdown

[![Crates.io](https://img.shields.io/crates/v/dbmcp-shutdown.svg)](https://crates.io/crates/dbmcp-shutdown)
[![Docs.rs](https://docs.rs/dbmcp-shutdown/badge.svg)](https://docs.rs/dbmcp-shutdown)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

Shutdown signal for a Tokio server, part of [dbmcp](https://dbmcp.haymon.ai).

## What you get

- `signal`: installs the handlers at once and returns a future that resolves on the first shutdown signal
- Unix: `SIGINT`, `SIGTERM` and `SIGHUP`, each unless ignored at startup; the same signal again exits with `128 + signal`, and dropping the future before the first signal restores the previous action
- Windows: Ctrl-C, Ctrl-Break, console close, logoff and system shutdown; the same event again exits with `1`
- A different signal during shutdown is logged and ignored

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

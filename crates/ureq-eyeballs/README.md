# ureq-eyeballs

[![Crates.io](https://img.shields.io/crates/v/ureq-eyeballs.svg)](https://crates.io/crates/ureq-eyeballs)
[![Docs.rs](https://docs.rs/ureq-eyeballs/badge.svg)](https://docs.rs/ureq-eyeballs)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

Happy Eyeballs for [`ureq`](https://crates.io/crates/ureq). One connector step that stops a broken IPv6 route from eating your request's whole connect budget. Built for [dbmcp](https://dbmcp.haymon.ai) — the privacy first MCP server for SQL databases.

## What you get

- `Eyeballs` — a drop-in replacement for ureq's `TcpConnector` in a connector chain
- RFC 8305 ordering — address families alternate, first family leads
- Staggered, parallel attempts — the next address starts 250 ms after the last, or at once when one fails; the first socket to connect wins
- Bounded — every attempt gets only the time left in the request's connect timeout
- Keeps ureq's own SOCKS, CONNECT proxy, and TLS steps; pooling and `Agent::shutdown` keep working
- Sync, threads only — no async runtime, no macros

```rust
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{ConnectProxyConnector, Connector as _};
use ureq_eyeballs::Eyeballs;

let connector = ().chain(ConnectProxyConnector::default()).chain(Eyeballs::default());
let agent = ureq::Agent::with_parts(ureq::Agent::config_builder().build(), connector, DefaultResolver::default());
```

Built on `ureq::unversioned`, which may change in ureq minor releases, so this crate pins `ureq ~3.5`.

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

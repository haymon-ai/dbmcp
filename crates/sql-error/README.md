# dbmcp-sql-error

[![Crates.io](https://img.shields.io/crates/v/dbmcp-sql-error.svg)](https://crates.io/crates/dbmcp-sql-error)
[![Docs.rs](https://docs.rs/dbmcp-sql-error/badge.svg)](https://docs.rs/dbmcp-sql-error)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

Value-free SQL error types, part of [dbmcp](https://dbmcp.haymon.ai).

## What you get

- `SqlError`: every way SQL validation or execution can refuse or fail a statement, with no value in its message
- `ErrorKind`: the value-free class of a failed statement (`refused`, `db_error`, `timeout`, `connection`)

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

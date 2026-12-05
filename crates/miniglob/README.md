# dbmcp-miniglob

[![Crates.io](https://img.shields.io/crates/v/dbmcp-miniglob.svg)](https://crates.io/crates/dbmcp-miniglob)
[![Docs.rs](https://docs.rs/dbmcp-miniglob/badge.svg)](https://docs.rs/dbmcp-miniglob)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

Case-folding glob matching for dotted name keys, part of [dbmcp](https://dbmcp.haymon.ai).

## What you get

- `fold`: lowercases a key segment or a name
- `eq_folded`: compares two names as `fold` would, without allocating
- `parse`: splits a key into folded segments, each `Segment::Exact` or a `*` pattern (`Segment::Glob`), or a `GlobError`
- `Segment::exact`: folds plain text into a `Segment::Exact`, `*` included
- `Segment::matches`: matches a segment against a folded name, each `*` standing for any run of characters

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

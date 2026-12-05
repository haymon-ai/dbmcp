# dbmcp-miniglob

[![Crates.io](https://img.shields.io/crates/v/dbmcp-miniglob.svg)](https://crates.io/crates/dbmcp-miniglob)
[![Docs.rs](https://docs.rs/dbmcp-miniglob/badge.svg)](https://docs.rs/dbmcp-miniglob)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

Case-folding glob matching for dotted name keys, part of [dbmcp](https://dbmcp.haymon.ai).

## What you get

- `fold`: lowercases a key segment or a name
- `eq_folded`: compares two names as `fold` would, without allocating
- `parse`: splits a key into folded segments and expands `{a,b}` braces (at most `MAX_ALTERNATIVES`), each segment `Segment::Exact` or a pattern of `*`, `?` and `[…]` classes (`Segment::Glob`), or a value-free `GlobError`
- `Segment::exact`: folds plain text into a `Segment::Exact`, `*` included
- `Segment::matches`: matches a segment against a folded name: `*` any run of characters, `?` exactly one, a class one from its set
- `shadowed`: whether earlier keys together match every name a key matches
- `first_match`: whether a key wins some name another key matches, after earlier keys

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

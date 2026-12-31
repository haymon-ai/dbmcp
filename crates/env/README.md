# dbmcp-env

[![Crates.io](https://img.shields.io/crates/v/dbmcp-env.svg)](https://crates.io/crates/dbmcp-env)
[![Docs.rs](https://docs.rs/dbmcp-env/badge.svg)](https://docs.rs/dbmcp-env)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

Env files, `${}` substitution, and the process env stacked above them, part of [dbmcp](https://dbmcp.haymon.ai).

## What you get

- `parse`: reads `KEY=VAL` and `KEY: VAL` lines, `export`, bare `KEY` (inherits), `#` comments, single quotes (literal), double quotes (shell escapes, multi-line), text after a closing quote rejected unless it is blank or a `#` comment, and `${}` in unquoted and double-quoted values
- `${}` and bare `KEY` read the process env first, then earlier keys of the same file, then earlier env files; the caller supplies both lookups
- `substitute`: `$VAR`, `${VAR}`, `${VAR:-default}`, `${VAR:+alt}`, `${VAR:?err}` and their forms without `:`, nesting up to `MAX_DEPTH` levels, `$$` for a literal `$`
- `variables`: every name a template can read, in any branch, with an error in any branch refused, also one `substitute` skips; `is_reference`: whether a text is one plain reference and nothing else
- `Layers`: stacks env files above the process env; `var` reads a name as a shell would (process env, then the last env file; an empty value is a value)
- Errors name the line and never echo a value: a failed `${VAR:?reason}` shows `reason` as written, without substitution; unset plain references come back as warnings
- `Debug` output shows key names and paths, never values

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)

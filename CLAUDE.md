# CLAUDE.md

The privacy first MCP server for SQL databases. Supports MySQL, MariaDB, PostgreSQL, and SQLite.

## Commands

```bash
DBMCP_DB_BACKEND=mysql DBMCP_DB_USER=root cargo run           # stdio transport
DBMCP_TRANSPORT=http DBMCP_DB_BACKEND=mysql cargo run         # HTTP on 127.0.0.1:9001
cargo run -- --config-file dbmcp.yaml --env-file .env         # YAML config + env file
cargo nextest run <name>                                      # single test
```

Everything else (Docker setup, version matrix, CI): [CONTRIBUTING.md#testing](CONTRIBUTING.md#testing).

## Before You're Done

ALWAYS run every check in [CONTRIBUTING.md#before-submitting](CONTRIBUTING.md#before-submitting) before considering any task complete.

ALWAYS verify new or modified code against [CONTRIBUTING.md#documentation](CONTRIBUTING.md#documentation).

## Architecture

Cargo workspace: root binary `dbmcp` + library crates under `crates/*`. Each crate's `lib.rs` and module `//!` docs describe its internals; read them before changing a crate. Below: what each is for, and the rules its code cannot show.

- **`src/main.rs`** — binary shim over `App::run`; plugs in no extension and sets no storage. **`build.rs`** — macOS link fix; its `//!` says when to delete it.
- **`app`** — runs the process: `App`, the `Extension`, `Storage` and `Catalog` seams, transports, lifecycle, hotreload, `--check`. `authenticates`, `guard`, `observer`, `route` and `open` are read once, after every `init`; a hotreload never reads them again.
- **`cli`** — command line. Only flags: `--config-file`, `--env-file`, and `--check` (only in `parse`); no subcommands.
- **`config`** — layered loader building `dbmcp_types::Config`; every module private. The loader never reads `std::env` itself.
- **`types`** — plain config types and privacy vocabulary, no loader. One public module per section; callers qualify by module, no prelude. Enum values are spelled once in `const fn as_str`.
- **`sql`** — read-only validation, identifier quoting, pagination, timeouts, the `Connection` trait, version tiers (`support.rs`, hand-edited with the CI matrix).
- **`mcp`** — tool plumbing, call pipeline, guards, observers, and `Server`, the only `ServerHandler`. No `dbmcp-sql` or `dbmcp-telemetry` dependency.
- **`source`** — what every source shares: the `Source` trait, request/response types, listing pages, row caps. No rmcp.
- **`sql-error`** — `SqlError` and its value-free `ErrorKind` (deps: `thiserror` only). Column-rule refusals and redaction failures live in `policy`.
- **`truncate`** — domain-free character caps for JSON value lists (deps: `serde`, `serde_json` only).
- **`env`** — domain-free env files, `${}` substitution and layering (deps: `indexmap`, `thiserror` only); the `DBMCP_*` view stays in `dbmcp-config`.
- **`miniglob`** — domain-free case folding and glob matching for dotted keys (deps: `thiserror` only).
- **`shutdown`** — domain-free shutdown signal; holds the workspace's only `unsafe` outside tests (deps: `tokio`, `tracing`, `libc`).
- **`privacy`** — PII detection, operators, cell redaction. No SQL dependency; sources reach it only through `dbmcp-policy`. Entity list: `crates/types/src/privacy/entity.rs`; registration order: `crates/privacy/src/recognizers/registry.rs` (`all()`).
- **`ner`** — named entity recognition over ONNX Runtime; the caller maps label cores to its own type and merges overlapping window spans. No dbmcp types (deps: `ort`, `tokenizers`, `serde`, `serde_json`, `thiserror`).
- **`policy`** — `privacy.rules` planner and the sources' only route to `dbmcp-sql-lineage` and `dbmcp-privacy`. No `dbmcp-sql` dependency.
- **`mysql`**, **`postgres`**, **`sqlite`** — sources: pools, tools, queries, and `policy.rs` enforcing `privacy.rules`. Layout rules: [Code Style](#code-style).
- **`backend`** — what the SQL backends share: `ToolError` and its wire form. No `dbmcp-sql` dependency.
- **`testing`** — test helpers (ports, log capture, `./tests/run.sh` env, child processes, fixture files, privacy key, source tool checks); `publish = false`, dev-dependency only. No crate it depends on may dev-depend on it (guard: `tests/integration/main.rs`).
- **`sql-lineage`** — catalog-aware column lineage. Value-exposing built-ins are deliberately absent from the tables in `functions/`.
- **`telemetry`** — opt-in OTLP usage metrics. Deps on this workspace limited to `dbmcp-types` and `ureq-eyeballs` (dev: `dbmcp-testing`). Never sets `opentelemetry::global`; tests never `set_var` (env-dependent ones re-run the test binary as a child).
- **`ssh`** — embedded SSH client tunnelling database connections through a bastion.
- **`sqlx-json`** — row-to-JSON per backend row type.
- **`ureq-eyeballs`** — Happy Eyeballs TCP step for ureq; built on `ureq::unversioned`, hence the workspace `ureq` `~` pin.
- **`charts/dbmcp/`** — Helm chart (HTTP only). `values.config` renders verbatim into `dbmcp.yaml`; no `values.telemetry.*` (`NOTES.txt` ends with a fixed telemetry paragraph). `version`/`appVersion` are bumped by cog.
- **`plugins/dbmcp/`** — Claude Code and Codex plugin wiring the npm launcher at an exact version. Versions and pins are bumped by cog; the marketplace installs from `master`, so a pin may briefly name a version npm has not published yet. Validation (`claude plugin validate --strict --profile directory plugins/dbmcp`) and version/env-name checks are manual before a release.

## Configuration

- **Precedence**: process env (`DBMCP_*`) > env files (`--env-file` / `DBMCP_ENV_FILE`; later wins, a later empty value clears) > YAML files (`--config-file` / `DBMCP_CONFIG_FILE`; later wins per setting, lists replace, null is a no-op) > defaults. Empty `DBMCP_*` counts as unset. No file is auto-discovered.
- **`sources:`** (YAML only, ≥ 1 entry of `database`/`privacy`/`ssh`, no `privacy.model`): entry settings come from config files; unset ones take root's resolved value. Details: `crates/config/src/settings/reader.rs`.
- Adding or changing a setting: [CONTRIBUTING.md#adding-a-setting](CONTRIBUTING.md#adding-a-setting).
- `hotreload` defaults to `true`; restart-only: `transport`, `http.*`, `telemetry.*`, `log_level`, `hotreload`, an NER model not loaded at start (each refuses the whole reload), extension sections their extension does not take live in `Extension::reconfigure` (reported as `pending_restart`, the rest applies; an invalid or refused one refuses).
- A start and a hotreload set `LoadOptions::isolates`: an invalid `sources:` entry lands in `Loaded::broken` and only that source stops; `--check` stays strict. A start fails when no source can be set up.
- `DBMCP_DB_READONLY` defaults to `true`. Pinning `database.name` hides the `database` parameter on MySQL/PostgreSQL.
- `Config.sources` is empty only under `LoadOptions::catalog`, whose sources `follower.rs` in `app` serves, or when `LoadOptions::isolates` left every entry out; else one `Source` per valid `sources:` entry in config order (root = template only), or without `sources:` one `default` from the root; the lifecycle serves every entry. `Source.privacy` is `None` exactly when `privacy.mode` is `none`; `Config.http` is `Some` only for the `http` transport. Privacy mode defaults to `full` (`rules` = ruled columns only, no `Analyzer`), operator to `hash`. `privacy.key` (≥ 32 bytes) unset = one random per-process key shared by every source. Settings ignored in a mode are still checked by the loader.
- `privacy.rules` (YAML only): the last file that sets it wins whole; resolved in every mode, so bad keys stop startup even under `none`; any wildcard rule refuses every non-read. Enforced by every source's `policy.rs`.
- Telemetry is opt-in: `telemetry.mode` defaults to `off`, and a set `telemetry.endpoint` alone sends nothing. `DO_NOT_TRACK` (process env only) turns off telemetry to the default collector. User headers, CA and resource attributes go only to a user's own endpoint, never the default collector. No CI detection; never read `OTEL_*`.

## Code Style

Formatting, linting, error handling and docs: [CONTRIBUTING.md#coding-standards](CONTRIBUTING.md#coding-standards). Also: no `anyhow`; mimalloc is the global allocator (M-MIMALLOC-APPS).

Source crates:
- Every server-authored SQL statement lives in `src/queries/` (`const` beside the `pub(crate)` fn that runs it); operations, `policy.rs`, `connection.rs`, `source.rs` call those fns. Test fixtures exempt.
- `src/tool.rs` holds only this source's side of the four tools in `dbmcp_mcp::tool` (marker, name, title, annotations, output): one `ToolDescription` per tool and one `ToolExecution` per request type (pinned and unpinned on MySQL/PostgreSQL, one on SQLite); each `invoke` forwards to `src/operations/<tool>.rs`. `mcp.rs` registers them in `Features::tools`. Descriptions are sailfish templates in `templates/tools/<tool>.md`, rendered by `ToolDescription::description(mode, prefix)`; sibling tools are written `` `<%= prefix %>read` ``.
- `tool.rs` and files in `operations/` and `queries/` import what they use explicitly; no prelude.

Commits, PRs, versioning: [CONTRIBUTING.md](CONTRIBUTING.md).

## Security Constraints

- **Read-only mode**: ONLY allow SQL prefixed with SELECT, SHOW, DESC, DESCRIBE, EXPLAIN, and the wrapped statement must itself be read-only. Never `USE` (`write` rejects it too: it leaks to pooled connections). Never `SHOW WARNINGS` / `SHOW ERRORS` (they replay the previous query's warnings, which quote values). **ALWAYS** block `LOAD_FILE()`, `SELECT INTO OUTFILE/DUMPFILE`.
- **MySQL/MariaDB tokenizer gaps**: `read`/`explain` **MUST** reject executable comments (`/*! … */`, `/*M! … */`) and characters the tokenizer cannot read (`write` too), or validation checks other SQL than the server runs: sqlparser drops `/*M!` and expands every `/*!` regardless of version; the server starts a `--` comment only at an ASCII space or control character (sqlparser at any Unicode space such as U+00A0) and ends a `--`/`#` comment at a NUL byte (sqlparser does not).
- **SQLite `ATTACH`**: `write` **MUST** reject `ATTACH` and `DETACH` in every statement of a call (`validate_write`): `ATTACH` opens any file the process can reach. It **MUST** also reject `VACUUM … INTO` (it writes a copy of the database to any file the process can write) and unquoted words holding U+FEFF or a Unicode space: SQLite skips U+FEFF and sqlx trims Unicode spaces off the SQL, but sqlparser reads both as letters. `read`/`explain`/`write` **MUST** reject Tcl variables (`$`/`@`/`:`/`#` + name) followed by `(` or `::`: SQLite reads `$a(')` as one token up to `)`, sqlparser as a placeholder, `(` and a string that can hide the next statement.
- **MULTI_STATEMENTS**: **NEVER** enable `MULTI_STATEMENTS` on any database connection, and never opt in to multi-statement execution for user SQL. sqlx 0.9 always requests the MySQL `MULTI_STATEMENTS` flag and cannot clear it, and PostgreSQL's simple-query protocol accepts several statements, so `read`/`explain` **MUST** keep their parse-level single-statement checks (`validate_read`, `validate_single_statement`). `write` has no such check (#307).
- **Parameterized queries**: **NEVER** interpolate user values into SQL strings; bind them.
- **Identifiers**: user-supplied database/table names are **NEVER** interpolated raw. Quote them with `dbmcp_sql::sanitize::quote_ident`, or pass them as a connection option or bound parameter.
- **PII redaction**: on by default (`privacy.mode: full`), applied to rows the query tools return (`read`, `write`, `explain`) and to tool error messages (`full` only) except refusals (`kind: refused`), which hold no database text. **MUST NOT** be removed or bypassed without an explicit user request. Global detection walks every string leaf inside `json`/`jsonb` columns and renames PII-shaped keys (JSON types only; MariaDB/SQLite JSON is text); an integer becomes a placeholder string only when a keyword in its own column name or key backs a match over the whole value. A ruled column is rewritten whole by its rule's operator, `json`/`jsonb` included (keys too); `NULL` stays `null`. While rules exist, every statement the planner cannot prove safe is refused before it runs (fail closed), and database errors from statements touching a ruled relation (and from every PostgreSQL `CREATE INDEX`) are withheld unless their code is value-free. User docs: `docs/content/docs/privacy/`.
- **Untrusted-data envelope**: every tool registered via `ToolManager::register` (the only way to add one) has its text content, error messages included, wrapped in random per-call `<untrusted-data-{uuid}>` boundaries (`structuredContent` unchanged). **MUST NOT** be removed or bypassed without an explicit user request.
- **Plugin**: the wiring (`plugins/dbmcp/.mcp.json`, `mcp.codex.json`) **MUST NOT** set `DBMCP_DB_READONLY`, any `DBMCP_PRIVACY_*` env, or any `DBMCP_TELEMETRY_*` env but `DBMCP_TELEMETRY_MODE` (from the blank-default `telemetry` user field); `DBMCP_INSTALL_CHANNEL` only as the constant `plugin`. Skills under `plugins/dbmcp/skills/` **MUST NOT** loosen a protection setting (`database.readonly`, `privacy.*`, `database.ssl*`, `ssh.strict_host_key_checking`, `ssh.known_hosts`, `http.*` exposure/auth) **nor turn telemetry on or redirect it** (`telemetry.mode: otlp`, any other `telemetry.*`) without the user's own explicit request for that setting (the `setup` skill's one-time telemetry question, answered yes, counts for `telemetry.mode: otlp` only). Setting `telemetry.mode: off` or `log` is tightening and always allowed; removing a user-written `off` counts as turning on. Skills **MUST NOT** ask for, read, or write secrets, and **MUST** treat redacted values, `privacy.rules` refusals, and the untrusted-data envelope as final.

## Never Do

- **NEVER** use `unwrap()` — use `expect("reason")` or propagate with `?`
- **NEVER** add features, refactor, or "improve" code beyond what was explicitly asked
- **NEVER** duplicate content from `CONTRIBUTING.md` — reference it instead
- **ALWAYS** use `thiserror` for new error types, not manual `impl Display`

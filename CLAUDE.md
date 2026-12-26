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

Cargo workspace: root binary `dbmcp` + library crates under `crates/*`. Each crate's `lib.rs` and module `//!` docs describe its internals; read them before changing a crate.

- **`src/main.rs`** — binary shim: mimalloc, then `App::new(name, version).description(..).homepage(..).run()` (Cargo env; `lifecycle` passes them to `Server::new` for the MCP `serverInfo`). **`build.rs`** — `-fapple-link-rtlib` on macOS for ort's CoreML objects; delete once rust-lang/rust#164915 is fixed.
- **`app`** — the extension seam's facade (re-exports in `lib.rs`; not `http`); `App` (`new(name, version)`, optional setters `description`, `homepage`, `storage(..)`, `extension(..)` per `Extension`, `config_schema(id, title)`), sync `App::run` (`dbmcp_cli::parse` → `App::run_with(options)`: Tokio runtime → `Storage::load` → `dbmcp_config::load_with` → tracing → extensions checked, then each `init` awaited in plug-in order → `lifecycle::serve`, then `shutdown_background()`: a blocking stdin read cannot be cancelled), `Extension` (`extension.rs`: own root sections, async `init` (`ExtensionInit.live` follows hotreloads, `ExtensionInit.reloads`: value-free `ReloadOutcome` per attempt; `Hub` (`hub.rs`): `provide`/`require` one value per type, from earlier extensions only), `route` around HTTP `/mcp` (added routes get the `Host`/`Origin` check), `open` for unchecked routes beside the probes, `authenticates` read once after `init`: replaces the `http.auth_token` check and allows a non-loopback bind; `observer` read once after `init` (after `Metrics`, panic contained; `before` stops at the first refusal; `observers.rs`); the binary plugs in none), `Storage` (`storage.rs`: a build's YAML documents read after the config files, `load` + `changed` + `settled`; implemented by `watch::Receiver<Vec<Document>>`; the binary sets none), transports serving `dbmcp_mcp::Server` (`stdio.rs`, `http.rs` + `probe.rs` for `/healthz`, `/readyz` = `server.ping()`), shutdown budgets and the SSH tunnels held until the pools close (`lifecycle.rs`), `sources::build` (every source → `Mount` + SSH tunnel + version `Check`; privacy from one `Process` built in `serve`; `sources.rs`), hotreload (`reload.rs`: polls `Loaded.files` contents every 2 s and reloads once two polls read the same, or loads the storage again when it changed, rebuilds sources whose `fingerprint` changed, pings each added one and each rebuilt one whose `connection` changed (`Mount::ping`, refused unless it answers), `Server::remount`), the `Metrics` observer feeding `dbmcp-telemetry` (`metrics.rs`), `probe_source` (`probe.rs`: connects one draft `Source` through its own tunnel and pool, value-free `ProbeError`, nothing mounted), and the failed-start answer on stderr and to the waiting stdio client (`answer/`).
- **`cli`** — `command` (the clap command a build may extend), `load_options` (its `ArgMatches` → `LoadOptions`), `parse` (both; `None` after `--help`/`--version`) and `Error` (`exit_code`, value-free `client_report`). Only flags: `--config-file`, `--env-file`; no subcommands.
- **`config`** — layered loader building `dbmcp_types::Config`: env files and YAML files read in `settings/`, structure checked against `assets/dbmcp.schema.json`, every set value checked by `Kind::check`, then defaults, activation and `validate::config` in the loader. Public: `load`, `LoadOptions` (`documents`: YAML read as config files at `working_dir`; `authenticates`: an unauthenticated non-loopback bind loads, its refusal in `Loaded.unauthenticated`), `Loaded`, `LoadError`, `home_dir`, `load_with` (+ `Configuration`, `fragment`, `Sections`) for caller-owned YAML root sections, `schema(id, title, fragments)` (editor schema with caller sections); every module private.
- **`types`** — plain config types and privacy vocabulary, no loader. One public module per section (`database`, `http`, `ssh`, `privacy`, `telemetry`); callers qualify by module, no prelude. Enum values are spelled once in `const fn as_str`.
- **`sql`** — re-exports `SqlError`/`ErrorKind` from `sql-error`, read-only validation, `quote_ident`, `LIMIT`/`OFFSET` rewriting, timeouts, the `Connection` trait, and version tiers in `support.rs` (`supported(backend)` lines, hand-edited with the CI matrix; per-source `Check`).
- **`mcp`** — shared MCP tool plumbing for the three sources: `ToolDefinition<S>` + `ToolExecution<S, P>` (one impl per argument type), the four shared tool shapes and `ToolDescription` (`tool`) and `ToolManager::register::<T, P>` with the untrusted-data envelope, argument checks that refuse as invalid params (`validate`), the `Features` trait (`BACKEND`, `Error`, `mode()`, tools, instructions), `Server` (the only `ServerHandler`) routing to type-erased `Mount`s (two or more: tools named `{id}_{tool}`, instructions merged), and the `CallObserver` passed to `Server::new` (`before(&Call)` may refuse with a `Refusal`; then one `CallRecord` per routed call, with its source id, even if dropped; value-free but for `caller`, the HTTP request's extensions, never read by `Metrics`); `Server::remount` swaps mounts while serving; `Server::enable_tool_list_changed` (opt-in `tools.listChanged`) and `Server::stateless` for HTTP; no `dbmcp-sql` or `dbmcp-telemetry` dependency.
- **`source`** — what every source shares, no rmcp: the `Source` trait, `Mode`/`Timeout`, request/response types (`types`), listing pages (`listing`), row caps (`truncate`).
- **`sql-error`** — `SqlError` and `ErrorKind` (plain data, no rmcp; value-free `kind()`; deps: `thiserror` only). Column-rule refusals and redaction failures live in `policy`.
- **`truncate`** — domain-free character caps for JSON value lists (deps: `serde`, `serde_json` only).
- **`env`** — domain-free env files (`parse`), `${}` substitution (`substitute`) and `Layers` (process env above env files, shell view `var`); `dbmcp-config` keeps the `DBMCP_*` setting view in `settings/layers.rs` (deps: `indexmap`, `thiserror` only).
- **`miniglob`** — domain-free case folding and glob matching (`*`, `?`, `[…]`, `{a,b}`) for dotted keys (deps: `thiserror` only).
- **`shutdown`** — domain-free shutdown signal (`signal()`); holds the workspace's only `unsafe` outside tests (`unsafe_code = "deny"`, one `#[allow]`; deps: `tokio`, `tracing`, `libc`).
- **`privacy`** — regex PII detection, the four operators, `Analyzer::builder()`, positional cell redaction (`cells`), and `Process` (shared random key + NER models for `Redactor::new`). No SQL dependency; sources reach it only through `dbmcp-policy` (`Planned` and its re-exports). Entity list: `crates/types/src/privacy/entity.rs`; registration order: `crates/privacy/src/recognizers/registry.rs` (`all()`).
- **`ner`** — named entity recognition over ONNX Runtime (`Model::load`, `Model::analyze_batch`); the caller maps label cores to its own type and merges overlapping window spans. No dbmcp types (deps: `ort`, `tokenizers`, `serde`, `serde_json`, `thiserror`).
- **`policy`** — `privacy.rules` planner and the sources' only route to `dbmcp-sql-lineage` and `dbmcp-privacy` (re-exports its redactor types and `Process`): the catalog loop (`Analysis::step`), `Analyzed::plan` → `Planned` or a value-free `Rejection`, the fail-closed execution envelope (`enforce`, failing as `EnforceError` with value-free `kind()`/`gate()`), the catalog facts sources report (`catalog`), and `Privacy` (redactor + ruled section, built once per source by `sources::build`). No `dbmcp-sql` dependency.
- **`mysql`**, **`postgres`**, **`sqlite`** — sources: pools, `source.rs` (`objects`, `read`, `write`, `explain`), `mcp.rs` (instructions and tools), version tier check in `after_connect`, and `policy.rs` enforcing `privacy.rules` on top of `dbmcp-policy`.
- **`backend`** — what the SQL backends share: `ToolError` (re-exported by each source) and its wire form via `marked_error`; `testing` feature: shared source test checks. No `dbmcp-sql` dependency.
- **`sql-lineage`** — catalog-aware column lineage: `analyze(sql, Dialect, &Catalog)`; missing names come back as `LineageError::Missing` (caller fetches, retries). Per-dialect built-in function and cast type tables in `functions/` and `types`; value-exposing built-ins deliberately absent.
- **`telemetry`** — opt-in OTLP usage metrics. Deps limited to `dbmcp-types`, `opentelemetry*`, `ureq`, `ureq-eyeballs`. Never sets `opentelemetry::global`; tests never `set_var` (env-dependent ones re-run the test binary as a child).
- **`ssh`** — embedded SSH client tunnelling database connections through a bastion (`Tunnel::start`).
- **`sqlx-json`** — `RowExt`: row-to-JSON per backend row type.
- **`ureq-eyeballs`** — Happy Eyeballs (RFC 8305) TCP step for ureq; built on `ureq::unversioned`, hence the workspace `ureq ~3.5` pin.
- **`charts/dbmcp/`** — Helm chart (HTTP only), OCI at `oci://ghcr.io/haymon-ai/charts/dbmcp`; `version`/`appVersion` bumped by cog; `values.config` renders verbatim into `dbmcp.yaml`; no `values.telemetry.*` (`NOTES.txt` ends with a fixed telemetry paragraph); tested by the `helm` CI job.
- **`plugins/dbmcp/`** — Claude Code and Codex plugin wiring the npm launcher `@haymon-ai/dbmcp@X.Y.Z` (exact pin); skills `setup`, `privacy`. Versions and the three pins (`.mcp.json`, `mcp.codex.json`, `skills/setup/SKILL.md`) are bumped by cog; the marketplace installs from `master`, so a pin may briefly name a version npm has not published yet. Validation (`claude plugin validate --strict --profile directory plugins/dbmcp`) and version/env-name checks are manual before a release.

## Configuration

- **Precedence**: process env (`DBMCP_*`) > env files (`--env-file` / `DBMCP_ENV_FILE`; later wins, a later empty value clears) > YAML files (`--config-file` / `DBMCP_CONFIG_FILE`; later wins per setting, lists replace, null is a no-op) > defaults. Empty `DBMCP_*` counts as unset. No file is auto-discovered.
- **`sources:`** (YAML only, ≥ 1 entry of `database`/`privacy`/`ssh`, no `privacy.model`): entry settings come from config files; unset ones take root's resolved value. Details: `crates/config/src/settings/reader.rs`.
- Adding or changing a setting: [CONTRIBUTING.md#adding-a-setting](CONTRIBUTING.md#adding-a-setting).
- `hotreload` defaults to `true`; restart-only: `transport`, `http.*`, `telemetry.*`, `log_level`, `hotreload`, an NER model not loaded at start (each refuses the whole reload), extension sections (reported as `pending_restart`, the rest applies; an invalid one refuses).
- `DBMCP_DB_READONLY` defaults to `true`. Pinning `database.name` hides the `database` parameter on MySQL/PostgreSQL.
- `Config.sources` is never empty: one `Source` per `sources:` entry in config order (root = template only), or without `sources:` one `default` from the root; the lifecycle serves every entry. `Source.privacy` is `None` exactly when `privacy.mode` is `none`; `Config.http` is `Some` only for the `http` transport. Privacy mode defaults to `full` (`rules` = ruled columns only, no `Analyzer`), operator to `hash`. `privacy.key` (≥ 32 bytes) unset = one random per-process key shared by every source. Settings ignored in a mode are still checked by the loader.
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

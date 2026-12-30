# Contributing

This guide will walk you through everything you need to know to contribute effectively.

## Table of Contents
- [How to Contribute](#how-to-contribute)
- [Coding Standards](#coding-standards)
- [Testing](#testing)
- [Commit Message Convention](#commit-message-convention)
- [Pull Request Process](#pull-request-process)
- [Versioning & Releases](#versioning--releases)

## How to Contribute

### Reporting Bugs

If you find a bug, please open a GitHub issue with:

- A clear, descriptive title
- Steps to reproduce the problem
- Expected vs actual behavior
- Your environment (OS, Rust version, database backend)

### Suggesting Features

- **Small changes** (typos, minor fixes, small improvements): Open a pull request directly.
- **Large changes** (new features, architectural changes): Open an issue first to discuss the approach. This avoids wasted effort if the change doesn't align with project goals.

## Coding Standards

### Formatting

All code must be formatted with `rustfmt`. Run before committing:

```bash
cargo fmt
```

CI runs `cargo fmt --check` and will reject unformatted code.

### Linting

All code must pass Clippy with warnings treated as errors:

```bash
cargo clippy --workspace --tests --features dbmcp/database-tests -- -D warnings
```

### Error Handling

- Use `thiserror` for custom error types. Define error enums with `#[derive(thiserror::Error)]`.
- Use `expect("reason")` instead of bare `unwrap()`. Every `expect` call must include a message explaining why the value should be present.
- Propagate errors with `?` rather than panicking.

### Documentation

This project follows the [Microsoft Pragmatic Rust Guidelines](https://microsoft.github.io/rust-guidelines/agents/all.txt):

- **Module docs**: every module has a one-sentence `//!`. Add more only for what spans several items: ordering, invariants, protocol, failure mode.
- **Public items**: one `///` sentence, under 15 words. Add more only for behavior a caller cannot see in the signature.
- **Private items and tests**: no comment by default. Add one only when it says something the name, the signature and the body do not.
- **Worth writing**: why; invariants; security reasons; units, limits and the meaning of `None` or `0`; server and dependency quirks, with the version or a link.
- **Leave out**: the name or type in other words; the steps of the body; history, rejected alternatives and spec or ticket ids; anything documented elsewhere (link to it).
- **Errors/Panics sections**: on public functions, when applicable. On private ones only if the caller must react to a specific case.

CI builds the docs with warnings treated as errors:

```bash
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
```

### Adding a Setting

Settings have no CLI flag. Each one has a YAML key path and an env var, both declared in the `SETTINGS` table in `crates/config/src/registry.rs`, where its `Kind` checks and casts the value; `settings::read` (`crates/config/src/settings/reader.rs`) reads it from every source, and `crates/config/src/loader.rs` applies defaults and activation rules.

- **YAML key**: the Rust field name in its section (`database.readonly`, `privacy.model`).
- **Env var**: hand-picked, not derived from the key path: `DBMCP_` + section prefix (`DB_`, `HTTP_`, `PRIVACY_`, `SSH_`, `TELEMETRY_`; none for top-level settings) + a SCREAMING_SNAKE concept name. Deliberate exceptions are fine (`DBMCP_HTTP_DANGEROUSLY_ALLOW_UNAUTHENTICATED`). Never rename or alias an existing name.
- **YAML only**: a setting whose value has no sensible env form (a nested structure, such as `privacy.rules`) is declared with `yaml_only` and has no env var; its table row shows "— (YAML only)".
- Add its property to the config schema `crates/config/assets/dbmcp.schema.json` (tests tie the schema to `SETTINGS` and the Rust defaults).
- Add the new row to the all-settings table in `docs/content/docs/configuration/index.mdx`, and document it on the page that explains its feature.
- Add its env var to the `environmentVariables` of every package in `server.json` (`http.*` only to the `streamable-http` package); no test checks it.
- Add it to the annotated example in `docs/content/docs/configuration/yaml-format.mdx`.

### Dependencies

Adding or updating dependencies requires discussion. If your change needs a new crate, mention it in your PR description with a justification for why the dependency is necessary.

## Testing

### Running Tests

**Unit tests** run with [cargo-nextest](https://nexte.st/docs/installation/pre-built-binaries/) (config: `.config/nextest.toml`), together with the integration tests that need no database. nextest cannot run doc tests, so those stay on `cargo test`:

```bash
cargo nextest run --workspace
cargo test --doc --workspace       # doc tests
```

**Integration tests** (`tests/functional/`) run against real databases using Docker and need cargo-nextest. They build only with `--features dbmcp/database-tests`; `tests/run.sh` passes it and manages the full matrix:

```bash
# Run the newest version per backend
./tests/run.sh

# Run every Supported version (the full matrix)
./tests/run.sh --all-versions

# Filter to a specific backend
./tests/run.sh --filter mariadb
./tests/run.sh --filter postgres
./tests/run.sh --filter sqlite

# One matrix entry at a time (default: 3 at once)
./tests/run.sh --jobs 1
```

The script handles container lifecycle, port assignment, seeding, and cleanup automatically. Docker must be installed and running.

### Writing Tests

- Write tests for every new feature and bug fix.
- Unit tests go alongside the code they test (in `#[cfg(test)]` modules).
- Integration tests go in the `tests/` directory, organized by database backend.
- A crate with several integration-test files builds them as one binary, `tests/integration/main.rs` with one module per file: each test binary is a separate link. The root package has a second binary, `tests/functional/main.rs`, for the tests that need a database.
- Tests should be deterministic and not depend on external state beyond their declared setup.

### Adding or Dropping a Database Version

The [Supported versions](https://dbmcp.haymon.ai/supported-versions) are listed by hand. Edit every list in one PR:

1. `tests/compose.yml`: one service per version.
2. `tests/run.sh`: the `MATRIX` entry, and the `newest` flag on the newest entry per backend.
3. `.github/workflows/ci.yml`: both quoted `version` lists of the backend job (full and pull-request, such as `"26.10"`), and the `helm` job's PostgreSQL image when the newest PostgreSQL changes.
4. `crates/sql/src/support.rs`: the backend's Supported lines, which decide the startup warning.
5. `docs/content/docs/supported-versions.mdx`: the versions table. A `libsqlite3-sys` bump that changes the bundled SQLite line updates the SQLite entries the same way.

For a new version, check `crates/sql-lineage/src/functions/` for its new built-in functions: a function missing there makes column rules refuse the statement.

Commit messages:

- Add: `feat(<backend>): support <Backend> <version>`.
- Drop: `feat(<backend>): drop <Backend> <version> from supported versions`. The body names the upstream end-of-life date and says the version is now Best effort and logs a startup warning.
- Neither takes `!`: no setting changes and the server still runs. A later change that breaks an end-of-life version takes `!` and a `BREAKING CHANGE:` footer naming the version.

### CI Pipeline

CI automatically runs on every push and pull request:

1. Commit message validation — conventional commit format ([cocogitto](https://github.com/cocogitto/cocogitto))
2. `cargo fmt --check` — formatting
3. `cargo clippy --workspace --tests --features dbmcp/database-tests -- -D warnings` — linting
4. `cargo nextest run --workspace` — unit tests, `crates/*/tests/integration`, `crates/app/tests` and the `sources` module of `tests/integration/` on Linux, Windows, and macOS (Windows and macOS select the database-free test binaries by name: add a new one to both jobs' lists, and a Linux-only module of `tests/integration/` to both jobs' filters); Linux also runs the `startup`, `process` and `approval` modules
5. `cargo test --doc --workspace` — doc tests
6. Integration tests against SQLite and the Supported versions (see `ci.yml` and [Supported versions](https://dbmcp.haymon.ai/supported-versions)), run with nextest from a test archive built once with `cargo nextest archive`. Pull requests test the newest version per backend; master and manual runs test every version

All checks must pass before a PR can be merged.

## Commit Message Convention

This project requires [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/) and uses [cocogitto](https://github.com/cocogitto/cocogitto) to enforce them locally and in CI.

### Setup (One-Time)

Install cocogitto and the commit-msg git hook:

```bash
cargo install --locked cocogitto
cog install-hook commit-msg
```

The hook validates every commit message against the conventional commit specification before allowing the commit. If your message doesn't conform, the commit is rejected with an error showing the expected format.

### Message Format

Every commit message must follow this format:

```
<type>[optional scope]: <description>

[optional body]

[optional footer(s)]
```

### Commit Types

| Type       | Description                                          |
|------------|------------------------------------------------------|
| `feat`     | A new feature                                        |
| `fix`      | A bug fix                                            |
| `docs`     | Documentation only changes                           |
| `style`    | Formatting, no code meaning change                   |
| `refactor` | Code change that neither fixes a bug nor adds a feature |
| `perf`     | A performance improvement                            |
| `test`     | Adding or correcting tests                           |
| `build`    | Changes to the build system or dependencies          |
| `ci`       | Changes to CI configuration files and scripts        |
| `chore`    | Other changes that don't modify src or test files    |
| `revert`   | Reverts a previous commit                            |

### Examples

```
feat(db): add connection pool timeout configuration

fix: resolve panic when SSL cert path is missing

docs(config): document telemetry.ssl_ca

refactor(config): flatten nested SSL configuration struct

test(db): add integration tests for PostgreSQL backend
```

### Plugin Commits

Changes under `plugins/dbmcp/` use the `plugin` scope; skill text or wiring that changes agent or host behaviour is `feat`/`fix`, and a renamed `userConfig` key is a breaking change.

### Breaking Changes

Indicate breaking changes by adding `!` after the type/scope or by including a `BREAKING CHANGE:` footer:

```
feat(db)!: remove deprecated connection_url parameter

The connection_url parameter has been replaced by individual
DB_HOST, DB_PORT, DB_USER, and DB_PASSWORD environment variables.

BREAKING CHANGE: connection_url is no longer accepted.
Migrate to individual DB_* environment variables.
```

## Pull Request Process

### Before Submitting

1. Create a new branch from `master` for your changes.
2. Keep your PR focused on a single change. Don't mix unrelated fixes or features.
3. Run all checks locally before pushing: [Formatting](#formatting), [Linting](#linting), [Documentation](#documentation), and [Running Tests](#running-tests), with `./tests/run.sh --all-versions` in place of the plain run (it covers the newest too). Integration tests also need `openssl` and `curl` for the telemetry collector.
4. Write or update tests for your changes.
5. Renaming or removing a setting, env name, or tool: grep `plugins/dbmcp/` (skills and wiring) and update every hit.

### PR Guidelines

- **Title**: Use the conventional commit format (e.g., `fix(db): resolve connection timeout`). The PR title becomes the squash commit message.
- **Description**: Explain what the change does and why. Link to related issues with `Closes #123` or `Fixes #123`.
- **Scope**: One PR = one logical change. If you find yourself writing "and" in your PR title, consider splitting it.
- **Draft PRs**: Open a draft PR early if you want feedback on your approach before completing the work.

### Review Process

- All PRs require at least one review before merging.
- Reviewers ask of every added comment: does it say something the code does not? See [Documentation](#documentation).
- PRs are squash-merged to keep the main branch history clean.
- Address review feedback by pushing new commits (don't force-push during review).
- Once approved, the maintainer will merge your PR.
- PRs touching `plugins/dbmcp/` are reviewed as security code against the CLAUDE.md Security Constraints Plugin bullet.

## Versioning & Releases

This project follows [Semantic Versioning 2.0.0](https://semver.org/). Releases are managed by maintainers.
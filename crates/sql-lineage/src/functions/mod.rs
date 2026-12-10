//! Per-dialect tables of built-in functions that expose nothing beyond their arguments and the clock.
//!
//! Random and UUID generators are listed only when they draw from a
//! cryptographic source (`PostgreSQL` `gen_random_uuid`, `SQLite` `random`):
//! a call under `IF` or `CASE` advances that source unseen. Those that advance
//! a guessable generator or a counter (`MySQL` `RAND`, `UUID_SHORT`,
//! `PostgreSQL` `random`, `uuidv7`) are withheld, since a later call shows how
//! often it ran. `PostgreSQL` `setseed` is absent.
//!
//! Also listed: built-ins that report the server or the connection (version,
//! current user, database, backend id), which carry no column values.
//!
//! Left out on purpose: built-ins that run SQL text, read relations, files or
//! settings, report state of earlier statements, quote arguments in errors, or
//! have side effects. Those that only report state outside the statement or
//! delay it sit in each dialect's `WITHHELD` table, so a refusal can name
//! them. Calls the parser models as their own expressions (`cast`, `extract`, `trim`, …) never reach the
//! lookup; a cast's target type resolves against [`crate::types`] instead.

mod mariadb;
mod mysql;
mod postgres;
mod resolve;
mod sqlite;

pub(crate) use resolve::{keyword_call, lookup, record, resolve};

//! Per-dialect tables of built-in functions that expose nothing beyond their arguments and the clock.
//!
//! Random and UUID generators are listed only when they draw from a
//! cryptographic source, which a call under `IF` or `CASE` advances unseen.
//!
//! Also listed: built-ins that report the server or the connection (version,
//! current user, database, backend id), which carry no column values.
//!
//! Left out on purpose: built-ins that run SQL text, read relations, files or
//! settings, report state of earlier statements, quote arguments in errors, or
//! have side effects. Those that only report state outside the statement,
//! delay it, or advance a guessable generator or counter sit in each dialect's
//! `WITHHELD` table, so a refusal can name them. Calls the parser models as their own expressions (`cast`, `extract`, `trim`, …) never reach the
//! lookup; a cast's target type resolves against [`crate::types`] instead.

mod mariadb;
mod mysql;
mod postgres;
mod resolve;
mod sqlite;

pub(crate) use resolve::{keyword_call, lookup, record, resolve};

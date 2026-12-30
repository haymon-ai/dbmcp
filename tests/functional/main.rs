//! Functional tests against real databases: run them with `./tests/run.sh`.

mod backend;
mod catalog;
mod common;
mod mysql;
mod postgres;
#[path = "../integration/probe.rs"]
#[allow(dead_code, reason = "the integration binary uses the rest")]
mod probe;
mod rows;
mod sqlite;
mod ssh;
mod telemetry;

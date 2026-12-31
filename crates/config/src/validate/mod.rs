//! Config validation, one module per section.

pub(crate) mod config;
pub(crate) mod database;
pub(crate) mod files;
pub(crate) mod http;
pub(crate) mod ssh;
pub(crate) mod telemetry;

pub(crate) use config::{config, rules, shared_port, source};
pub(crate) use database::database;
pub(crate) use files::{files, unnamed};
pub(crate) use http::http;
pub(crate) use ssh::ssh;
pub(crate) use telemetry::telemetry;

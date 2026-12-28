//! Config validation, one module per section.

pub(crate) mod config;
pub(crate) mod database;
pub(crate) mod http;
pub(crate) mod ssh;
pub(crate) mod telemetry;

pub(crate) use config::{config, shared_port, source};
pub(crate) use database::database;
pub(crate) use http::http;
pub(crate) use ssh::ssh;
pub(crate) use telemetry::telemetry;

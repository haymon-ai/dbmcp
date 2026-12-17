//! Config validation, one module per section.

pub(crate) mod config;
pub(crate) mod http;
pub(crate) mod source;
pub(crate) mod ssh;
pub(crate) mod telemetry;

pub(crate) use config::config;
pub(crate) use http::http;
pub(crate) use source::source;
pub(crate) use ssh::ssh;
pub(crate) use telemetry::telemetry;

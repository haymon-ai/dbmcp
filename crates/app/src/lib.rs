//! The dbmcp application: the builder a binary composes in its `main`, and
//! the process lifecycle it runs.
//!
//! [`App`] names the binary; [`App::run`] owns the whole lifecycle:
//! the command line through `dbmcp-cli`, the Tokio runtime, config load,
//! tracing, telemetry, the SSH tunnel, the transport (`stdio` or `http`,
//! with `/healthz` and `/readyz` probes), the shutdown budget and the
//! failed-start answer on stderr and to the waiting stdio client. The
//! configured backend maps onto `MysqlSource`, `PostgresSource` or
//! `SqliteSource`.

mod answer;
mod app;
mod error;
mod http;
mod lifecycle;
mod logging;
mod probe;
mod stdio;

pub use app::{App, AppBuilder};

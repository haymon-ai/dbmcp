//! The dbmcp application: [`App::run`] runs the whole process from a synchronous `main`.
//!
//! It also re-exports the config and call observer types an [`Extension`] or
//! [`Storage`] names, except the `http` section module.

mod answer;
mod app;
mod error;
mod extension;
mod http;
mod lifecycle;
mod logging;
mod metrics;
mod panic;
mod probe;
mod reload;
mod sources;
mod stdio;
mod storage;

pub use app::App;
pub use dbmcp_config::{Configuration, Document, LoadError, LoadOptions, Loaded, Sections, fragment, load_with};
pub use dbmcp_mcp::{CallObserver, CallRecord, Outcome};
pub use dbmcp_types::{Config, Source, Transport, database, privacy, ssh, telemetry};
pub use extension::{Extension, ExtensionInit};
pub use storage::{BoxFuture, Storage};

//! The dbmcp application: [`App::run`] runs the whole process from a synchronous `main`.
//!
//! It also re-exports what an [`Extension`] or [`Storage`] needs from the other
//! crates, so a build depends on this crate alone.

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
pub use dbmcp_config::{Configuration, Document};
pub use dbmcp_mcp::{CallObserver, CallRecord, Outcome};
pub use dbmcp_types::Config;
pub use extension::{Extension, ExtensionInit};
pub use storage::{BoxFuture, Storage};

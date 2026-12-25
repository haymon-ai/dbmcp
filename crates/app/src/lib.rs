//! The dbmcp application: [`App::run`] runs the whole process from a synchronous `main`.

mod answer;
mod app;
mod error;
mod extension;
mod http;
mod lifecycle;
mod logging;
mod metrics;
mod probe;
mod reload;
mod sources;
mod stdio;
mod storage;

pub use app::{App, AppBuilder};
pub use extension::{Extension, ExtensionInit};
pub use storage::{BoxFuture, Storage};

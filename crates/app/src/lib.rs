//! The dbmcp application: [`App::run`] runs the whole process from a synchronous `main`.
//!
//! A build with its own arguments extends [`command`] and calls [`App::run_with`].
//! The types an [`Extension`] or [`Storage`] names are re-exported here.

mod announcer;
mod answer;
mod app;
mod check;
mod contributions;
mod error;
mod extension;
mod http;
mod hub;
#[cfg_attr(not(test), expect(dead_code, reason = "nothing in the app opens a source late yet"))]
mod late;
mod lifecycle;
mod logging;
mod metrics;
mod observers;
mod outcome;
mod panic;
mod phase;
mod probe;
mod reload;
mod sources;
mod stdio;
mod storage;

pub use announcer::Announcer;
pub use app::App;
pub use check::{CheckError, Drafts};
pub use dbmcp_cli::{Error as CommandError, command, load_options};
pub use dbmcp_config::{
    Configuration, Document, Entries, LoadError, LoadOptions, Loaded, Sections, fragment, load_with,
};
pub use dbmcp_mcp::{
    Before, Call, CallGuard, CallId, CallObserver, CallRecord, Check, Decision, Outcome, Refusal, Statement, Verdict,
};
pub use dbmcp_types::{Config, Source, Transport, database, privacy, ssh, telemetry};
pub use extension::{Extension, ExtensionInit, Reconfigure};
pub use hub::Hub;
pub use outcome::ReloadOutcome;
pub use phase::{Phase, Status};
pub use probe::{ProbeError, probe_source};
pub use storage::{BoxFuture, Storage};

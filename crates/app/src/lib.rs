//! The dbmcp application: [`App::run`] runs the whole process from a synchronous `main`.
//!
//! A build with its own arguments extends [`command`] and calls [`App::run_with`], or
//! [`App::serve`] in its own runtime; [`refuse`] reports why it starts no app.
//! The types an [`Extension`], [`Storage`] or [`Catalog`] names are re-exported here,
//! and the `${}` grammar the loader resolves config values by ([`substitute`], [`variables`]).

mod announcer;
mod answer;
mod app;
mod catalog;
mod check;
mod contributions;
mod error;
mod extension;
mod fleet;
mod follower;
mod http;
mod hub;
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
mod spare;
mod stdio;
mod storage;

pub use announcer::Announcer;
pub use answer::refuse;
pub use app::App;
pub use catalog::{Applied, Catalog, Changes, Listed, Readiness, Setup, Snapshot};
pub use check::{CheckError, Drafts};
pub use dbmcp_cli::{Error as CommandError, command, load_options};
pub use dbmcp_config::{
    Configuration, Document, Entries, KnownSetting, LoadError, LoadOptions, Loaded, Location, Problem, ProblemKind,
    Sections, ValueFree, fragment, known_settings, load_with, parse_yaml,
};
pub use dbmcp_env::{Lookup, TemplateError, is_reference, substitute, variables};
pub use dbmcp_mcp::{
    Before, Call, CallGuard, CallId, CallObserver, CallRecord, Check, Decision, Facts, Outcome, Refusal, Statement,
    Verdict,
};
pub use dbmcp_types::{Config, Source, SourceId, SourceIdError, Transport, database, privacy, ssh, telemetry};
pub use extension::{Extension, ExtensionInit, Reconfigure};
pub use hub::Hub;
pub use outcome::ReloadOutcome;
pub use phase::{Phase, Status};
pub use probe::{ProbeError, probe_source};
pub use secrecy::{ExposeSecret, SecretString};
pub use storage::{BoxFuture, Storage};

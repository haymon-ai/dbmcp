//! Configuration loading for the dbmcp project.
//!
//! [`load`] builds a validated [`dbmcp_types::Config`] from the process env,
//! optional env files, and optional YAML config files.
//!
//! [`load_with`] also returns root [`Sections`] a caller owns; [`schema`]
//! exports the editor schema with them.
//!
//! Settings resolve with this precedence: non-empty process env > the
//! last env file's value, if non-empty > the last config file's value >
//! default. All defaults (backend-aware port, user, host) are resolved by
//! the loader, so consumers access plain values directly.
//!
//! Each `sources:` entry becomes one source, filled from the root.

mod choices;
mod entry;
mod error;
mod interpolate;
mod known;
mod loader;
mod node;
mod options;
mod problem;
mod registry;
mod rules;
mod schema;
mod sections;
mod settings;
mod source;
mod validate;

pub use entry::Entries;
pub use error::LoadError;
pub use known::{KnownSetting, known_settings};
pub use loader::{Broken, Loaded, load};
pub use node::parse_yaml;
pub use options::{Document, LoadOptions, home_dir};
pub use problem::{Problem, ProblemKind, ValueFree};
pub use schema::schema;
pub use sections::{Configuration, Sections, fragment, load_with};
pub use source::Source as Location;

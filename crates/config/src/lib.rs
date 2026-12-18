//! Configuration loading for the dbmcp project.
//!
//! [`load`] builds a validated [`dbmcp_types::Config`] from the process env,
//! optional env files, and optional YAML config files. The crate's interface is
//! [`load`], its inputs ([`LoadOptions`], [`home_dir`]), and its outcome
//! ([`Loaded`], [`LoadError`]).
//!
//! Settings resolve with this precedence: non-empty process env > the
//! last env file's value, if non-empty > the last config file's value >
//! default. All defaults (backend-aware port, user, host) are resolved by
//! the loader, so consumers access plain values directly.
//!
//! `Config::sources` is never empty: one source per `sources:` entry, in
//! config order, or without `sources:` the root settings as source
//! `default`. An entry's settings come from config files alone; each one it
//! leaves unset takes the root's resolved value, from any layer.

mod choices;
mod error;
mod interpolate;
mod loader;
mod node;
mod options;
mod registry;
mod rules;
mod schema;
mod settings;
mod source;
mod validate;

pub use error::LoadError;
pub use loader::{Loaded, load};
pub use options::{LoadOptions, home_dir};

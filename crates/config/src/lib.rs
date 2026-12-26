//! Configuration loading for the dbmcp project.
//!
//! [`load`] builds a validated [`dbmcp_types::Config`] from the process env,
//! optional env files, and optional YAML config files. The crate's interface is
//! [`load`], its inputs ([`LoadOptions`], [`home_dir`]), and its outcome
//! ([`Loaded`], [`LoadError`]).
//!
//! [`load_with`] also returns root [`Sections`] a caller owns; [`schema`]
//! exports the config schema with those sections for editors.
//!
//! Settings resolve with this precedence: non-empty process env > the
//! last env file's value, if non-empty > the last config file's value >
//! default. All defaults (backend-aware port, user, host) are resolved by
//! the loader, so consumers access plain values directly.
//!
//! Each `sources:` entry becomes one source, filled from the root.

mod choices;
mod error;
mod interpolate;
mod loader;
mod node;
mod options;
mod registry;
mod rules;
mod schema;
mod sections;
mod settings;
mod source;
mod validate;

pub use error::LoadError;
pub use loader::{Loaded, load};
pub use options::{Document, LoadOptions, home_dir};
pub use schema::schema;
pub use sections::{Configuration, Sections, fragment, load_with};

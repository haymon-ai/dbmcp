//! Reads every source, checks every setting value, and picks each winner.
//!
//! [`read`] is the loader's one entry point. It picks the env files
//! (`--env-file` list > process `DBMCP_ENV_FILE` list, see [`pick`]) and
//! reads them into the env layers (see [`layers`]), then picks the config
//! files (`--config-file` list > `DBMCP_CONFIG_FILE` list in the env layers'
//! setting view) and reads them (see [`files`]). Each reader stops at the first broken file.
//!
//! `check` then takes the config files' structure errors from the config
//! schema and checks every set value with its [`Kind`]: each leaf of every
//! config file, each non-empty entry of every env file, and each non-empty
//! process env var, even values that lose to a higher source, are
//! overwritten by a later file, or sit in a section that is not active.
//! Path values come out resolved: config and env file paths against their
//! own file's directory. Every failure is an [`InputError`]; when there are
//! none, [`Settings`] holds each setting's winning value and its
//! [`Source`]: the env layers' setting view (see [`EnvLayers::candidates`])
//! > the last config file setting it.
//!
//! A set, removed `DBMCP_PII_*` name (see [`RENAMED`]) is an
//! [`InputError`] naming its replacement.
//!
//! [`Kind`]: crate::env::Kind
//! [`InputError`]: crate::error::InputError
//! [`Source`]: crate::source::Source
//! [`EnvLayers::candidates`]: layers::EnvLayers::candidates
//! [`RENAMED`]: crate::env::RENAMED

mod files;
mod layers;
mod pick;
mod reader;

pub(crate) use reader::{Settings, read};

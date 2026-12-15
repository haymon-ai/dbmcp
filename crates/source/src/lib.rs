//! What every dbmcp source shares, with no protocol code.
//!
//! Provides the server [`Mode`], [`types`] for the requests and responses
//! the sources share, [`listing`] cursor pagination, and [`truncate`] caps
//! for query rows.

pub mod listing;
mod mode;
pub mod truncate;
pub mod types;

pub use mode::{Mode, Timeout};

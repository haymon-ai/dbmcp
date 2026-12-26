//! Database-agnostic row-to-JSON conversion and query result traits for sqlx.

mod cell;
mod mysql;
mod postgres;
mod prelude;
mod row;
mod sqlite;
mod traits;

pub use traits::{QueryResult, RowExt};

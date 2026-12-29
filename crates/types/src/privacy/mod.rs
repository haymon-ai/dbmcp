//! Privacy vocabulary (entities, categories, gates) and privacy settings.

mod category;
mod config;
mod entity;
mod gate;
mod rules;

pub use category::Category;
pub use config::{ColumnRule, Config, Mode, Operator};
pub use entity::{Entity, ParseEntityError};
pub use gate::{Gate, ParseGateError};
pub use rules::Rules;

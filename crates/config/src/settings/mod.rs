//! Reads the settings sources; see [`reader`].

mod files;
mod layers;
mod pick;
mod reader;

pub(crate) use reader::{Read, Settings, entry, read};

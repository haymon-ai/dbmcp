//! Recognizer catalog: region-based grouping (`generic/`, `{usa,gbr,can,eur,deu}/`).

mod can;
mod deu;
mod eur;
mod families;
mod gbr;
mod generic;
mod prelude;
mod recognizer;
mod registry;
#[cfg(test)]
mod testing;
mod usa;

pub use recognizer::Recognizer;
pub(crate) use registry::all;

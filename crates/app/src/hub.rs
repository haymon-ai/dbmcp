//! [`Hub`]: what extensions hand each other while the app starts.

use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;

/// Values the extensions share at start, one per type.
///
/// Share state behind an `Arc`, in a type of its own: two extensions cannot
/// provide the same type.
#[derive(Debug, Default)]
pub struct Hub {
    provided: HashMap<TypeId, Provided>,
    /// The type name of the extension initialising now.
    extension: &'static str,
}

#[derive(Debug)]
struct Provided {
    by: &'static str,
    value: Box<dyn Any + Send + Sync>,
}

impl Hub {
    /// Hands `value` to the extensions plugged in after this one.
    ///
    /// # Errors
    ///
    /// A value-free reason naming both extensions if the type is provided already.
    pub fn provide<T: Clone + Send + Sync + 'static>(&mut self, value: T) -> Result<(), String> {
        let id = TypeId::of::<T>();
        if let Some(Provided { by, .. }) = self.provided.get(&id) {
            return Err(format!(
                "`{}` provides `{}`, which `{by}` already provides",
                self.extension,
                type_name::<T>()
            ));
        }
        let provided = Provided {
            by: self.extension,
            value: Box::new(value),
        };
        self.provided.insert(id, provided);
        Ok(())
    }

    /// Returns a clone of the `T` an earlier extension provided, if any did.
    #[must_use]
    pub fn get<T: Clone + Send + Sync + 'static>(&self) -> Option<T> {
        self.provided
            .get(&TypeId::of::<T>())?
            .value
            .downcast_ref::<T>()
            .cloned()
    }

    /// Returns a clone of the `T` an earlier extension provided.
    ///
    /// # Errors
    ///
    /// A value-free reason if none did; return it from `init`.
    pub fn require<T: Clone + Send + Sync + 'static>(&self) -> Result<T, String> {
        self.get::<T>().ok_or_else(|| {
            format!(
                "`{by}` requires `{}`; plug its provider in before `{by}`",
                type_name::<T>(),
                by = self.extension
            )
        })
    }

    pub(crate) fn enter(&mut self, extension: &'static str) {
        self.extension = extension;
    }
}

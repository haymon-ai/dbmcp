//! [`Hub`]: what extensions hand each other while the app starts.

use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;

/// Values the extensions share at start, one per type.
///
/// [`Extension::init`](crate::Extension::init) gets it, in plug-in order: a type
/// is there once an extension plugged in earlier provided it. Share state behind
/// an `Arc`; a type of its own keeps two extensions from providing the same one.
#[derive(Debug, Default)]
pub struct Hub {
    provided: HashMap<TypeId, Provided>,
    /// The type name of the extension initialising now.
    extension: &'static str,
    /// Its last [`Hub::require`] that failed.
    missed: Option<Missed>,
}

#[derive(Debug)]
struct Provided {
    by: &'static str,
    value: Box<dyn Any + Send + Sync>,
}

#[derive(Debug)]
struct Missed {
    id: TypeId,
    reason: String,
}

impl Hub {
    /// Hands `value` to the extensions plugged in after this one.
    ///
    /// # Errors
    ///
    /// A value-free reason if the type is provided already; it names both extensions.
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

    /// Returns a clone of the `T` an earlier extension provided.
    ///
    /// # Errors
    ///
    /// A value-free reason if none did. Return it from `init` to fail the start,
    /// which then also names a later extension that provides the type.
    pub fn require<T: Clone + Send + Sync + 'static>(&mut self) -> Result<T, String> {
        let id = TypeId::of::<T>();
        if let Some(value) = self
            .provided
            .get(&id)
            .and_then(|provided| provided.value.downcast_ref::<T>())
        {
            return Ok(value.clone());
        }
        let reason = format!(
            "`{}` requires `{}`, which no extension plugged in before it provides",
            self.extension,
            type_name::<T>()
        );
        self.missed = Some(Missed {
            id,
            reason: reason.clone(),
        });
        Err(reason)
    }

    /// Starts the turn of the extension with this type name.
    pub(crate) fn enter(&mut self, extension: &'static str) {
        self.extension = extension;
        self.missed = None;
    }

    /// The missing type behind `refusal`; `None` if the extension failed for another reason.
    pub(crate) fn missed(&self, refusal: &str) -> Option<TypeId> {
        self.missed
            .as_ref()
            .filter(|missed| refusal.contains(&missed.reason))
            .map(|missed| missed.id)
    }

    /// The type name of the extension that provided `id`.
    pub(crate) fn provider(&self, id: TypeId) -> Option<&'static str> {
        self.provided.get(&id).map(|provided| provided.by)
    }
}

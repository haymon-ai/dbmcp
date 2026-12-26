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
    /// The type and reason of its last failed [`Hub::require`].
    missed: Option<(TypeId, String)>,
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
        if let Some(by) = self.provider(id) {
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
    /// A value-free reason if none did. Return it from `init`: the failed start
    /// then names a later provider, if any.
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
        self.missed = Some((id, reason.clone()));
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
            .filter(|(_, reason)| refusal.contains(reason))
            .map(|(id, _)| *id)
    }

    /// The type name of the extension that provided `id`.
    pub(crate) fn provider(&self, id: TypeId) -> Option<&'static str> {
        self.provided.get(&id).map(|provided| provided.by)
    }
}

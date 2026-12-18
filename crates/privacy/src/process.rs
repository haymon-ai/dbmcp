//! [`Process`]: the privacy state every redactor of one process shares.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dbmcp_types::privacy;
use secrecy::{ExposeSecret as _, SecretBox};

use crate::RedactorInitError;
use crate::redact::ner_model;

/// The random `hash` key and the NER model every redactor of one process shares.
#[derive(Debug)]
pub struct Process {
    key: Option<SecretBox<[u8; privacy::Config::MIN_KEY_BYTES]>>,
    model: Option<(PathBuf, Arc<dbmcp_ner::Model>)>,
}

impl Process {
    /// Draws the random key and loads the NER model the redactors of `configs` need.
    ///
    /// The key is drawn when some config sets no `key`; the model comes from
    /// the first config that needs one, and serves only configs naming its path.
    ///
    /// # Errors
    ///
    /// Returns [`RedactorInitError::Ner`] when the model fails to load, and
    /// [`RedactorInitError::Rng`] when the random key cannot be drawn.
    pub fn from_configs<'a>(configs: impl IntoIterator<Item = &'a privacy::Config>) -> Result<Self, RedactorInitError> {
        let configs: Vec<&privacy::Config> = configs.into_iter().collect();
        let path = configs.iter().find_map(|config| ner_model(config));
        let model = match path {
            Some(path) => Some((
                path.to_path_buf(),
                crate::ner::load_model(path).map_err(|e| RedactorInitError::Ner(e.to_string()))?,
            )),
            None => None,
        };
        let key = if configs.iter().any(|config| config.key.is_none()) {
            Some(random_key()?)
        } else {
            None
        };
        Ok(Self { key, model })
    }

    /// Returns the loaded NER model when it was loaded from `path`.
    pub(crate) fn model(&self, path: &Path) -> Option<&Arc<dbmcp_ner::Model>> {
        self.model
            .as_ref()
            .filter(|(loaded, _)| loaded == path)
            .map(|(_, model)| model)
    }

    /// Returns the random key, if one was drawn.
    pub(crate) fn key(&self) -> Option<&[u8]> {
        self.key.as_ref().map(|key| key.expose_secret().as_slice())
    }
}

/// Draws the random `hash` key into a heap box, so no copy stays on the stack.
fn random_key() -> Result<SecretBox<[u8; privacy::Config::MIN_KEY_BYTES]>, RedactorInitError> {
    let mut key = Box::new([0u8; privacy::Config::MIN_KEY_BYTES]);
    getrandom::fill(key.as_mut_slice()).map_err(RedactorInitError::Rng)?;
    Ok(SecretBox::new(key))
}

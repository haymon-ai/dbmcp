//! [`Process`]: the privacy state every redactor of one process shares.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dbmcp_types::privacy;
use secrecy::{ExposeSecret as _, SecretBox};

use crate::RedactorInitError;
use crate::redact::ner_model;

/// The random `hash` key and the NER models every redactor of one process shares.
#[derive(Debug)]
pub(crate) struct Process {
    key: Option<SecretBox<[u8; privacy::Config::MIN_KEY_BYTES]>>,
    models: Vec<(PathBuf, Arc<dbmcp_ner::Model>)>,
}

impl Process {
    /// Draws the random key and loads the NER models the redactors of `configs` need.
    ///
    /// The key is drawn when some config sets no `key`; each model path a
    /// config runs is loaded once.
    ///
    /// # Errors
    ///
    /// Returns [`RedactorInitError::Ner`] when a model fails to load, and
    /// [`RedactorInitError::Rng`] when the random key cannot be drawn.
    pub(crate) fn from_configs(configs: &[&privacy::Config]) -> Result<Self, RedactorInitError> {
        let mut models: Vec<(PathBuf, Arc<dbmcp_ner::Model>)> = Vec::new();
        for path in configs.iter().filter_map(|config| ner_model(config)) {
            if models.iter().all(|(loaded, _)| loaded != path) {
                let model = crate::ner::load_model(path).map_err(|e| RedactorInitError::Ner(e.to_string()))?;
                models.push((path.to_path_buf(), model));
            }
        }
        let key = if configs.iter().any(|config| config.key.is_none()) {
            Some(random_key()?)
        } else {
            None
        };
        Ok(Self { key, models })
    }

    /// Returns the model loaded from `path`.
    ///
    /// # Panics
    ///
    /// Panics when the process was not built from a config running `path`.
    pub(crate) fn model(&self, path: &Path) -> &Arc<dbmcp_ner::Model> {
        self.models
            .iter()
            .find(|(loaded, _)| loaded == path)
            .map(|(_, model)| model)
            .expect("process built from this config")
    }

    /// Returns the random key.
    ///
    /// # Panics
    ///
    /// Panics when the process was not built from a config without a `key`.
    pub(crate) fn key(&self) -> &[u8] {
        self.key
            .as_ref()
            .map(|key| key.expose_secret().as_slice())
            .expect("process built from this config")
    }
}

/// Draws the random `hash` key into a heap box, so no copy stays on the stack.
fn random_key() -> Result<SecretBox<[u8; privacy::Config::MIN_KEY_BYTES]>, RedactorInitError> {
    let mut key = Box::new([0u8; privacy::Config::MIN_KEY_BYTES]);
    getrandom::fill(key.as_mut_slice()).map_err(RedactorInitError::Rng)?;
    Ok(SecretBox::new(key))
}

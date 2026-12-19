//! [`Process`]: the privacy state every redactor of one process shares.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dbmcp_types::privacy;
use secrecy::{ExposeSecret as _, SecretBox};

use crate::RedactorInitError;
use crate::redact::ner_model;

/// The random key and NER models shared by one `Redactor::from_configs` call.
#[derive(Debug)]
pub(crate) struct Process {
    key: Option<SecretBox<[u8; privacy::Config::MIN_KEY_BYTES]>>,
    models: Vec<(PathBuf, Arc<dbmcp_ner::Model>)>,
}

impl Process {
    /// Draws the random key if some config has none, and loads each NER model path once.
    pub(crate) fn from_configs(configs: &[Option<&privacy::Config>]) -> Result<Self, RedactorInitError> {
        let configs = || configs.iter().flatten();
        let mut models = Vec::new();
        for path in configs().filter_map(|config| ner_model(config)) {
            if models.iter().all(|(loaded, _)| loaded != path) {
                let model = crate::ner::load_model(path).map_err(|e| RedactorInitError::Ner(e.to_string()))?;
                models.push((path.to_path_buf(), model));
            }
        }
        let key = if configs().any(|config| config.key.is_none()) {
            Some(random_key()?)
        } else {
            None
        };
        Ok(Self { key, models })
    }

    /// The model loaded from `path`; panics unless built from a config running it.
    pub(crate) fn model(&self, path: &Path) -> &Arc<dbmcp_ner::Model> {
        self.models
            .iter()
            .find(|(loaded, _)| loaded == path)
            .map(|(_, model)| model)
            .expect("process built from this config")
    }

    /// The random key; panics unless built from a config without `key`.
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

//! [`Process`]: the privacy state redactors share.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dbmcp_types::privacy;
use secrecy::{ExposeSecret as _, SecretBox};

use crate::redact::ner_model;
use crate::{NerError, RedactorInitError};

/// The random `hash` key and loaded NER models, shared by every redactor built from it.
#[derive(Debug)]
pub struct Process {
    key: SecretBox<[u8; privacy::Config::MIN_KEY_BYTES]>,
    models: Vec<(PathBuf, Arc<dbmcp_ner::Model>)>,
}

impl Process {
    /// Loads each NER model path `configs` run once, and draws the random key.
    ///
    /// # Errors
    ///
    /// Returns [`RedactorInitError::Ner`] when a model fails to load, or
    /// [`RedactorInitError::Rng`] when the random key cannot be drawn.
    pub fn new<'a>(configs: impl IntoIterator<Item = &'a privacy::Config>) -> Result<Self, RedactorInitError> {
        let mut models = Vec::new();
        for path in configs.into_iter().filter_map(ner_model) {
            if models.iter().all(|(loaded, _)| loaded != path) {
                let model = crate::ner::load_model(path).map_err(|e| RedactorInitError::Ner(e.to_string()))?;
                models.push((path.to_path_buf(), model));
            }
        }
        let key = random_key()?;
        Ok(Self { key, models })
    }

    /// Checks the files of each NER model path `configs` run, without loading one.
    ///
    /// # Errors
    ///
    /// Returns [`NerError::Load`] naming the first file a model lacks.
    pub fn check<'a>(configs: impl IntoIterator<Item = &'a privacy::Config>) -> Result<(), NerError> {
        configs
            .into_iter()
            .filter_map(ner_model)
            .try_for_each(dbmcp_ner::Model::check)
    }

    /// Whether this process loaded the NER model `config` runs, if it runs one.
    #[must_use]
    pub fn loaded(&self, config: &privacy::Config) -> bool {
        ner_model(config).is_none_or(|path| self.model(path).is_some())
    }

    pub(crate) fn model(&self, path: &Path) -> Option<&Arc<dbmcp_ner::Model>> {
        self.models
            .iter()
            .find(|(loaded, _)| loaded == path)
            .map(|(_, model)| model)
    }

    pub(crate) fn key(&self) -> &[u8] {
        self.key.expose_secret().as_slice()
    }
}

/// Draws the random `hash` key into a heap box, so no copy stays on the stack.
fn random_key() -> Result<SecretBox<[u8; privacy::Config::MIN_KEY_BYTES]>, RedactorInitError> {
    let mut key = Box::new([0u8; privacy::Config::MIN_KEY_BYTES]);
    getrandom::fill(key.as_mut_slice()).map_err(RedactorInitError::Rng)?;
    Ok(SecretBox::new(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_asks_only_for_the_models_a_config_runs() {
        let missing = |mode| privacy::Config {
            mode,
            model: Some("/nonexistent/ner".into()),
            ..privacy::Config::default()
        };

        let err = Process::check([&missing(privacy::Mode::Full)]).expect_err("the full mode runs it");
        assert!(
            matches!(&err, NerError::Load(msg) if msg.starts_with("config.json: ")),
            "{err}"
        );
        Process::check([&missing(privacy::Mode::None)]).expect("no mode but full runs a model");
    }
}

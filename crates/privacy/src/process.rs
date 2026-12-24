//! [`Process`]: the random `hash` key and loaded NER models the caller keeps.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dbmcp_types::privacy;
use secrecy::{ExposeSecret as _, SecretBox};

use crate::RedactorInitError;
use crate::redact::ner_model;

/// The random `hash` key and loaded NER models the caller keeps.
///
/// Every redactor built from one `Process` shares them, so two builds hash
/// a cell to the same token.
#[derive(Debug)]
pub struct Process {
    key: SecretBox<[u8; privacy::Config::MIN_KEY_BYTES]>,
    models: Vec<(PathBuf, Arc<dbmcp_ner::Model>)>,
}

impl Process {
    /// Loads each NER model path `configs` run once, and draws the random key.
    ///
    /// The key is drawn even when every config sets its own `key`.
    ///
    /// # Errors
    ///
    /// Returns [`RedactorInitError::Ner`] when a model fails to load, or
    /// [`RedactorInitError::Rng`] when the random key cannot be drawn.
    pub fn new<'a>(configs: impl IntoIterator<Item = &'a privacy::Config>) -> Result<Self, RedactorInitError> {
        let mut models: Vec<(PathBuf, Arc<dbmcp_ner::Model>)> = Vec::new();
        for path in configs.into_iter().filter_map(ner_model) {
            if models.iter().all(|(loaded, _)| loaded != path) {
                let model = crate::ner::load_model(path).map_err(|e| RedactorInitError::Ner(e.to_string()))?;
                models.push((path.to_path_buf(), model));
            }
        }
        let key = random_key()?;
        Ok(Self { key, models })
    }

    /// The model loaded from `path`, if this process loaded it.
    pub(crate) fn model(&self, path: &Path) -> Option<&Arc<dbmcp_ner::Model>> {
        self.models
            .iter()
            .find(|(loaded, _)| loaded == path)
            .map(|(_, model)| model)
    }

    /// The random key.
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
    use dbmcp_types::privacy;

    use crate::{Process, Redactor};

    fn hash_config(key: Option<&str>) -> privacy::Config {
        privacy::Config {
            operator: privacy::Operator::Hash,
            key: key.map(Into::into),
            ..privacy::Config::default()
        }
    }

    #[test]
    fn process_draws_a_key_even_when_every_config_sets_one() {
        let keyed = hash_config(Some("0123456789abcdef0123456789abcdef"));
        let process = Process::new([&keyed]).expect("process builds");
        let redactor = Redactor::new(&process, &hash_config(None)).expect("redactor builds");
        let token = redactor.redact_text("jane.doe@example.com").expect("redacts");
        assert!(token.starts_with("<EMAIL_ADDRESS_"), "{token}");
    }

    #[test]
    fn process_debug_hides_the_key() {
        let process = Process::new([]).expect("process builds");
        let debug = format!("{process:?}");
        assert!(debug.contains("[REDACTED]"), "{debug}");
        assert!(!debug.contains(&format!("{:?}", process.key())), "{debug}");
    }
}

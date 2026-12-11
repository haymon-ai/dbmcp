//! The privacy state a backend runs with, built once at startup.
//!
//! [`Privacy::from_config`] is the only fallible step: it loads the NER
//! model and draws the fallback `hash` key. The composition root builds it
//! before any backend or SSH tunnel exists, so backend constructors cannot fail.

use dbmcp_privacy::{MaybeRedact, RedactionError, Redactor, RedactorInitError};
use dbmcp_types::privacy;
use serde_json::Value;

/// The redactor and column rules of one process; mode `none` holds neither.
#[derive(Clone)]
pub struct Privacy {
    redactor: Option<Redactor>,
    /// The whole `privacy` section, kept only when `privacy.rules` is non-empty.
    policy: Option<privacy::Config>,
}

impl Privacy {
    /// Builds the redactor and keeps the section when it has column rules.
    ///
    /// `None` (mode `none`) builds neither.
    ///
    /// # Errors
    ///
    /// Returns the [`RedactorInitError`] of [`Redactor::from_config`]: startup
    /// must abort, since the redactor never runs degraded.
    pub fn from_config(config: Option<&privacy::Config>) -> Result<Self, RedactorInitError> {
        Ok(Self {
            redactor: Redactor::from_config(config)?,
            policy: config.filter(|config| !config.rules.is_empty()).cloned(),
        })
    }

    /// Returns the redactor, or `None` under mode `none`.
    #[must_use]
    pub fn redactor(&self) -> Option<&Redactor> {
        self.redactor.as_ref()
    }

    /// Returns the whole `privacy` section when column rules exist, else `None`.
    ///
    /// The planner reads the rules, operator and key from it.
    #[must_use]
    pub fn policy(&self) -> Option<&privacy::Config> {
        self.policy.as_ref()
    }
}

impl MaybeRedact for Privacy {
    async fn redact_rows(&self, rows: Vec<Value>) -> Result<Vec<Value>, RedactionError> {
        self.redactor.redact_rows(rows).await
    }

    async fn redact_message(&self, message: &str) -> String {
        self.redactor.redact_message(message).await
    }
}

impl std::fmt::Debug for Privacy {
    /// Shows only which parts exist; rule keys and entities stay out of logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Privacy")
            .field("redact_pii", &self.redactor.is_some())
            .field("column_rules", &self.policy.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::path::PathBuf;

    use dbmcp_miniglob::parse;
    use dbmcp_types::privacy;

    use super::Privacy;
    use crate::RedactorInitError;

    /// One `mask` rule on `main.public.users.ssn`.
    fn ruled() -> privacy::Config {
        privacy::Config {
            rules: privacy::Rules::new(vec![privacy::ColumnRule {
                name: "r".into(),
                item: 0,
                key: parse("main.public.users.ssn", '.')
                    .expect("valid key")
                    .remove(0)
                    .try_into()
                    .expect("four segments"),
                entity: "US_SSN".parse().expect("known entity"),
                operator: privacy::Operator::Mask,
            }]),
            ..privacy::Config::default()
        }
    }

    #[test]
    fn mode_none_builds_no_redactor_and_no_rules() {
        let privacy = Privacy::from_config(None).expect("builds");
        assert!(privacy.redactor().is_none());
        assert!(privacy.policy().is_none());
    }

    #[test]
    fn a_section_without_rules_builds_a_redactor_only() {
        let privacy = Privacy::from_config(Some(&privacy::Config::default())).expect("builds");
        assert!(privacy.redactor().is_some());
        assert!(privacy.policy().is_none());
    }

    #[test]
    fn rules_always_come_with_a_redactor() {
        for mode in [privacy::Mode::Rules, privacy::Mode::Full] {
            let config = privacy::Config { mode, ..ruled() };
            let privacy = Privacy::from_config(Some(&config)).expect("builds");
            assert!(privacy.redactor().is_some(), "{mode:?}");
            let policy = privacy.policy().expect("section kept");
            assert_eq!(policy.rules.iter().count(), 1, "{mode:?}");
        }
    }

    #[test]
    fn a_model_that_does_not_load_fails_closed() {
        let config = privacy::Config {
            model: Some(PathBuf::from("/nonexistent/ner")),
            ..privacy::Config::default()
        };
        assert_matches!(Privacy::from_config(Some(&config)), Err(RedactorInitError::Ner(_)));
    }
}

//! The privacy state a backend runs with, built once at startup.
//!
//! [`Privacy::from_config`] is the only fallible step: it loads the NER
//! model and draws the fallback `hash` key. The composition root builds it
//! before any backend or SSH tunnel exists, so backend constructors cannot fail.

use dbmcp_privacy::{Redactor, RedactorInitError};
use dbmcp_types::privacy;

/// The redactor and column rules of one process; mode `none` holds neither.
#[derive(Clone)]
pub struct Privacy {
    redactor: Option<Redactor>,
    /// The `privacy` section, kept only when `privacy.rules` is non-empty.
    rules: Option<privacy::Config>,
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
            rules: config.filter(|config| !config.rules.is_empty()).cloned(),
        })
    }

    /// Splits into the redactor and the ruled section, for a backend's fields.
    #[must_use]
    pub fn into_parts(self) -> (Option<Redactor>, Option<privacy::Config>) {
        (self.redactor, self.rules)
    }
}

impl std::fmt::Debug for Privacy {
    /// Shows only which parts exist; rule keys and entities stay out of logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Privacy")
            .field("redact_pii", &self.redactor.is_some())
            .field("column_rules", &self.rules.is_some())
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
        let (redactor, rules) = Privacy::from_config(None).expect("builds").into_parts();
        assert!(redactor.is_none());
        assert!(rules.is_none());
    }

    #[test]
    fn a_section_without_rules_builds_a_redactor_only() {
        let (redactor, rules) = Privacy::from_config(Some(&privacy::Config::default()))
            .expect("builds")
            .into_parts();
        assert!(redactor.is_some());
        assert!(rules.is_none());
    }

    #[test]
    fn rules_keep_their_section_beside_the_redactor() {
        let config = ruled();
        let (redactor, rules) = Privacy::from_config(Some(&config)).expect("builds").into_parts();
        assert!(redactor.is_some());
        let rules = rules.expect("rules kept");
        assert_eq!(rules.rules.iter().count(), 1);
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

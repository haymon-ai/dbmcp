//! The privacy state a backend runs with, built once at startup.
//!
//! [`Privacy::from_config`] is the only fallible step: it fails when the
//! [`Process`] state was not built for its config.

use dbmcp_privacy::{Process, RedactionError, Redactor, RedactorInitError};
use dbmcp_types::privacy;
use serde_json::Value;

use crate::Ruled;

/// The redactor and column rules of one process; the default (mode `none`) holds neither.
#[derive(Clone, Default)]
pub struct Privacy(State);

/// Column rules exist only beside a redactor, so a ruled statement can always redact.
#[derive(Clone, Default)]
enum State {
    #[default]
    Off,
    Redact(Redactor),
    Ruled(Redactor, privacy::Config),
}

impl Privacy {
    /// Builds the redactor over `process` and keeps the section when it has column rules.
    ///
    /// # Errors
    ///
    /// Returns the [`RedactorInitError`] of [`Redactor::from_config`]: startup
    /// must abort, since the redactor never runs degraded.
    pub fn from_config(config: Option<&privacy::Config>, process: &Process) -> Result<Self, RedactorInitError> {
        Ok(Self(match (Redactor::from_config(config, process)?, config) {
            (None, _) => State::Off,
            (Some(redactor), Some(config)) if !config.rules.is_empty() => State::Ruled(redactor, config.clone()),
            (Some(redactor), _) => State::Redact(redactor),
        }))
    }

    /// Returns the column rules and their redactor when rules exist.
    #[must_use]
    pub fn ruled(&self) -> Option<Ruled<'_>> {
        match &self.0 {
            State::Ruled(redactor, policy) => Some(Ruled { policy, redactor }),
            State::Off | State::Redact(_) => None,
        }
    }

    /// Returns whether values can come back masked: global detection runs or column rules exist.
    #[must_use]
    pub fn masks(&self) -> bool {
        match &self.0 {
            State::Off => false,
            State::Redact(redactor) => redactor.detects(),
            State::Ruled(..) => true,
        }
    }

    fn redactor(&self) -> Option<&Redactor> {
        match &self.0 {
            State::Off => None,
            State::Redact(redactor) | State::Ruled(redactor, _) => Some(redactor),
        }
    }

    /// Redacts `rows` when a redactor is present, else returns them unchanged.
    ///
    /// # Errors
    ///
    /// Propagates [`RedactionError`] from [`Redactor::redact_rows`].
    pub async fn redact_rows(&self, rows: Vec<Value>) -> Result<Vec<Value>, RedactionError> {
        match self.redactor() {
            Some(redactor) => redactor.redact_rows(rows).await,
            None => Ok(rows),
        }
    }

    /// Redacts a free-text message when a redactor is present, else returns it unchanged.
    ///
    /// Fails closed: if redaction fails, the [`RedactionError`] text replaces
    /// the message so the unredacted text is never returned.
    pub async fn redact_message(&self, message: &str) -> String {
        match self.redactor() {
            Some(redactor) => redactor
                .redact_message(message)
                .await
                .unwrap_or_else(|error| error.to_string()),
            None => message.to_owned(),
        }
    }
}

impl std::fmt::Debug for Privacy {
    /// Shows only which parts exist; rule keys and entities stay out of logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Privacy")
            .field("redact_pii", &self.redactor().is_some())
            .field("column_rules", &self.ruled().is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::path::PathBuf;

    use dbmcp_miniglob::parse;
    use dbmcp_types::privacy;
    use serde_json::json;

    use super::Privacy;
    use crate::{Process, RedactorInitError};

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

    /// The privacy state `config` builds over its own process state.
    fn build(config: Option<&privacy::Config>) -> Result<Privacy, RedactorInitError> {
        Privacy::from_config(config, &Process::from_configs(config)?)
    }

    #[test]
    fn mode_none_builds_no_redactor_and_no_rules() {
        let privacy = build(None).expect("builds");
        assert!(privacy.redactor().is_none());
        assert!(privacy.ruled().is_none());
    }

    #[test]
    fn a_section_without_rules_builds_a_redactor_only() {
        let privacy = build(Some(&privacy::Config::default())).expect("builds");
        assert!(privacy.redactor().is_some());
        assert!(privacy.ruled().is_none());
    }

    #[test]
    fn rules_keep_the_section() {
        for mode in [privacy::Mode::Rules, privacy::Mode::Full] {
            let config = privacy::Config { mode, ..ruled() };
            let privacy = build(Some(&config)).expect("builds");
            let ruled = privacy.ruled().expect("section kept");
            assert_eq!(ruled.policy().rules.iter().count(), 1, "{mode:?}");
        }
    }

    #[test]
    fn masks_only_when_detection_runs_or_rules_exist() {
        assert!(!Privacy::default().masks());
        let full = build(Some(&privacy::Config::default())).expect("builds");
        assert!(full.masks());
        let rules_mode = privacy::Config {
            mode: privacy::Mode::Rules,
            ..privacy::Config::default()
        };
        assert!(!build(Some(&rules_mode)).expect("builds").masks());
        let ruled = privacy::Config {
            mode: privacy::Mode::Rules,
            ..ruled()
        };
        assert!(build(Some(&ruled)).expect("builds").masks());
    }

    #[test]
    fn a_model_that_does_not_load_fails_closed() {
        let config = privacy::Config {
            model: Some(PathBuf::from("/nonexistent/ner")),
            ..privacy::Config::default()
        };
        assert_matches!(build(Some(&config)), Err(RedactorInitError::Ner(_)));
    }

    #[tokio::test]
    async fn redaction_runs_only_with_a_redactor() {
        let rows = vec![json!({"msg": "ping me at jane.doe@example.com"})];
        let message = "no such table: jane@doe.com";
        let none = Privacy::default();
        assert_eq!(none.redact_rows(rows.clone()).await.expect("passes through"), rows);
        assert_eq!(none.redact_message(message).await, message);
        let config = privacy::Config {
            operator: privacy::Operator::Replace,
            ..privacy::Config::default()
        };
        let some = build(Some(&config)).expect("builds");
        let out = some.redact_rows(rows).await.expect("redacts");
        assert_eq!(out[0]["msg"], "ping me at <EMAIL_ADDRESS>");
        assert_eq!(some.redact_message(message).await, "no such table: <EMAIL_ADDRESS>");
    }
}

//! The privacy state of one source, built with the source.
//!
//! [`Privacy::new`] is the only fallible step.

use dbmcp_privacy::{Process, RedactionError, Redactor, RedactorInitError};
use dbmcp_types::privacy;
use serde_json::Value;

use crate::{Enforced, Ruled};

/// The redactor and column rules of one source; the default (mode `none`) holds neither.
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
    /// Builds one source's privacy from `process`; `None` is off, a section with column rules is kept.
    ///
    /// # Errors
    ///
    /// Returns the [`RedactorInitError`] of [`Redactor::new`].
    pub fn new(process: &Process, config: Option<&privacy::Config>) -> Result<Self, RedactorInitError> {
        let Some(config) = config else {
            return Ok(Self(State::Off));
        };
        let redactor = Redactor::new(process, config)?;
        Ok(Self(if config.rules.is_empty() {
            State::Redact(redactor)
        } else {
            State::Ruled(redactor, config.clone())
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

    /// Redacts the rows of a statement run without column rules, beside its write counts.
    ///
    /// Fails closed when column rules exist: those rows need [`ruled`](Self::ruled).
    ///
    /// # Errors
    ///
    /// Returns [`RedactionError::Internal`] when column rules exist, and
    /// propagates [`RedactionError`] from [`Redactor::redact_rows`].
    pub async fn unruled(
        &self,
        rows: Vec<Value>,
        (rows_affected, last_insert_id): (u64, Option<u64>),
    ) -> Result<Enforced, RedactionError> {
        if self.ruled().is_some() {
            return Err(RedactionError::Internal(
                "rows of a source with column rules must pass the rules".to_owned(),
            ));
        }
        let rows = self.redact_rows(rows).await?;
        Ok(Enforced {
            rows,
            rows_affected,
            last_insert_id,
        })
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

    use super::{Privacy, Process};
    use crate::RedactorInitError;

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

    fn build(config: Option<&privacy::Config>) -> Result<Privacy, RedactorInitError> {
        let process = Process::new(config)?;
        Privacy::new(&process, config)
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

    #[tokio::test]
    async fn unruled_refuses_a_source_with_rules() {
        let rows = vec![json!({"ssn": "123-45-6789"})];
        let plain = build(Some(&privacy::Config::default())).expect("builds");
        let enforced = plain.unruled(rows.clone(), (0, None)).await.expect("redacts");
        assert_eq!(enforced.rows.len(), 1);
        for mode in [privacy::Mode::Rules, privacy::Mode::Full] {
            let config = privacy::Config { mode, ..ruled() };
            let privacy = build(Some(&config)).expect("builds");
            assert_matches!(
                privacy.unruled(rows.clone(), (0, None)).await,
                Err(crate::RedactionError::Internal(_)),
                "{mode:?}"
            );
        }
    }
}

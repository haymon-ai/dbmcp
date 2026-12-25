//! Privacy settings: mode, operator, categories, and column rules.

use std::path::PathBuf;

use dbmcp_miniglob::Segment;
use secrecy::SecretString;

use super::{Category, Entity, Rules};

/// What privacy protection the query tools apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// No privacy section: rows and error messages pass through unchanged.
    None,
    /// Column rules only: ruled columns are rewritten, nothing else is detected.
    Rules,
    /// Column rules plus global detection on every cell and error message.
    Full,
}

impl Mode {
    /// The mode an unset `privacy.mode` resolves to.
    pub const DEFAULT: Self = Self::Full;
}

impl Mode {
    /// Returns the setting value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Rules => "rules",
            Self::Full => "full",
        }
    }
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Supported PII redaction operators.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    /// Replace each detected span with an entity-aware placeholder.
    Replace,
    /// Mask each detected span with `'*'` (length-preserving).
    Mask,
    /// Remove each detected span (replace with empty string).
    Redact,
    /// Keyed hash token per value (HMAC-SHA-256 under `privacy.key`) (default).
    #[default]
    Hash,
}

impl Operator {
    /// Returns the setting value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Mask => "mask",
            Self::Redact => "redact",
            Self::Hash => "hash",
        }
    }
}

impl std::fmt::Display for Operator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One ruled column, flattened from a named `privacy.rules` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnRule {
    /// The rule's name, for messages only.
    pub name: String,
    /// The column's position in its rule's `columns` list, for messages only.
    pub item: usize,
    /// `catalog.schema.table.column`, each segment folded.
    pub key: [Segment; 4],
    /// The entity the column holds.
    pub entity: Entity,
    /// The operator: the rule's own, else `privacy.operator`.
    pub operator: Operator,
}

impl ColumnRule {
    /// Reports whether any segment of the key is a pattern.
    #[must_use]
    pub fn is_wildcard(&self) -> bool {
        self.key.iter().any(|segment| segment.as_exact().is_none())
    }

    /// Reports whether the key matches a folded `catalog.schema.table.column`.
    #[must_use]
    pub(super) fn matches(&self, key: &[String; 4]) -> bool {
        self.key.iter().zip(key).all(|(segment, name)| segment.matches(name))
    }

    /// Reports whether the catalog, schema, and table segments match a folded relation.
    #[must_use]
    pub(super) fn on(&self, relation: &[String; 3]) -> bool {
        self.key
            .iter()
            .zip(relation)
            .all(|(segment, name)| segment.matches(name))
    }
}

/// Privacy settings for query tool responses.
///
/// Present in [`crate::Config`] only when [`Self::mode`] is not [`Mode::None`].
#[derive(Clone, Debug)]
pub struct Config {
    /// [`Mode::Rules`] or [`Mode::Full`]; never [`Mode::None`].
    pub mode: Mode,
    /// Which built-in operator rewrites detected spans; the rules' fallback.
    pub operator: Operator,
    /// HMAC key for the `hash` operator, at least 32 bytes; never logged.
    ///
    /// Set only when [`Self::operator`] or a rule's operator is [`Operator::Hash`].
    pub key: Option<SecretString>,
    /// Optional explicit category set for global detection (`full` only).
    ///
    /// Routes the analyzer through `dbmcp_privacy::Analyzer::builder().categories(...)`.
    pub categories: Option<Vec<Category>>,
    /// NER model directory; when set, `full` runs the ML/NER pass.
    ///
    /// Ignored under [`Mode::Rules`].
    pub model: Option<PathBuf>,
    /// Column rules, one per kept brace alternative (YAML-only `privacy.rules`).
    pub rules: Rules,
}

impl Default for Config {
    /// A `full` section with the default operator and nothing else set.
    fn default() -> Self {
        Self {
            mode: Mode::Full,
            operator: Self::DEFAULT_OPERATOR,
            key: None,
            categories: None,
            model: None,
            rules: Rules::default(),
        }
    }
}

impl Config {
    /// Default privacy operator when no override is supplied.
    pub const DEFAULT_OPERATOR: Operator = Operator::Hash;
    /// NER confidence floor applied to every detected span.
    pub const DEFAULT_NER_THRESHOLD: f32 = 0.5;
    /// Minimum `privacy.key` length, in bytes.
    pub const MIN_KEY_BYTES: usize = 32;

    /// The secret settings, set or not, in a fixed order.
    ///
    /// [`Debug`] hides them, so a change check hashes them beside it.
    pub fn secrets(&self) -> impl Iterator<Item = Option<&SecretString>> {
        // No `..`: a new field must be sorted here as secret or not.
        let Self {
            mode: _,
            operator: _,
            key,
            categories: _,
            model: _,
            rules: _,
        } = self;
        [key.as_ref()].into_iter()
    }
}

#[cfg(test)]
mod tests {
    use secrecy::ExposeSecret;

    use super::*;

    #[test]
    fn the_hash_key_is_a_secret() {
        let privacy = Config {
            key: Some("k".repeat(32).into()),
            ..Config::default()
        };
        let secrets: Vec<_> = privacy
            .secrets()
            .map(|secret| secret.map(ExposeSecret::expose_secret))
            .collect();
        assert_eq!(secrets, [Some("kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk")]);
    }

    #[test]
    fn an_unset_key_keeps_its_place() {
        let secrets: Vec<_> = Config::default().secrets().map(|secret| secret.is_some()).collect();
        assert_eq!(secrets, [false]);
    }

    #[test]
    fn privacy_config_default_operator_is_hash() {
        let privacy = Config::default();
        assert_eq!(privacy.operator, Operator::Hash);
    }

    #[test]
    fn privacy_config_default_is_full_without_a_model() {
        let privacy = Config::default();
        assert_eq!(privacy.mode, Mode::Full);
        assert!(privacy.model.is_none());
    }

    #[test]
    fn privacy_operator_display_lowercase() {
        assert_eq!(Operator::Replace.to_string(), "replace");
        assert_eq!(Operator::Mask.to_string(), "mask");
        assert_eq!(Operator::Redact.to_string(), "redact");
        assert_eq!(Operator::Hash.to_string(), "hash");
    }
}

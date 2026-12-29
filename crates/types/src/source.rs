//! [`Source`], one source to serve, and [`SourceId`], the one rule for its id.

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use secrecy::SecretString;

use crate::{database, privacy, ssh};

/// One source to serve: its connection, privacy, and SSH settings.
#[derive(Clone, Debug)]
pub struct Source {
    /// Names the source; unique within [`Config::sources`](crate::Config::sources).
    pub id: SourceId,

    /// Database connection and behavior settings.
    pub database: database::Config,

    /// Privacy settings (`None` = privacy mode `none`).
    pub privacy: Option<privacy::Config>,

    /// SSH tunnel settings (`None` = connect to the database directly).
    pub ssh: Option<ssh::Config>,
}

impl Source {
    /// Id of the one source the loader builds from the root without `sources:`.
    pub const DEFAULT_ID: &str = "default";

    /// Secret settings, set or not, in a fixed order.
    pub fn secrets(&self) -> impl Iterator<Item = Option<&SecretString>> {
        let Self {
            id: _,
            database,
            privacy,
            ssh,
        } = self;
        database
            .secrets()
            .chain(ssh.iter().flat_map(ssh::Config::secrets))
            .chain(privacy.iter().flat_map(privacy::Config::secrets))
    }
}

/// A valid source id: 1 to 32 of `a-z`, `0-9` and `-`, starting and ending with a letter or digit.
///
/// Tool names join the id with `_` ([`tool_prefix`](Self::tool_prefix)), so it never holds one.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceId(Arc<str>);

/// Why a string is not a [`SourceId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("source id must be 1 to 32 characters of a-z, 0-9 and -, starting and ending with a letter or digit")]
pub struct SourceIdError;

impl SourceId {
    /// Checks `id` against the rule.
    ///
    /// # Errors
    ///
    /// [`SourceIdError`] when `id` breaks the rule.
    pub fn parse(id: &str) -> Result<Self, SourceIdError> {
        let alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
        let bytes = id.as_bytes();
        let valid = (1..=32).contains(&bytes.len())
            && bytes.first().is_some_and(|byte| alphanumeric(*byte))
            && bytes.last().is_some_and(|byte| alphanumeric(*byte))
            && bytes.iter().all(|byte| alphanumeric(*byte) || *byte == b'-');
        if valid {
            Ok(Self(Arc::from(id)))
        } else {
            Err(SourceIdError)
        }
    }

    /// The id as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// What this source's tool names start with beside other sources: the id and `_`.
    #[must_use]
    pub fn tool_prefix(&self) -> String {
        format!("{self}{TOOL_SEPARATOR}")
    }

    /// Splits a [prefixed](Self::tool_prefix) tool name into its source id and bare tool name.
    ///
    /// `None` when `name` holds no `_`; the id part is not checked against the rule.
    #[must_use]
    pub fn split_tool(name: &str) -> Option<(&str, &str)> {
        name.split_once(TOOL_SEPARATOR)
    }
}

/// Joins a source id and a bare tool name; never part of a [`SourceId`].
const TOOL_SEPARATOR: char = '_';

impl Default for SourceId {
    fn default() -> Self {
        Self(Arc::from(Source::DEFAULT_ID))
    }
}

impl Deref for SourceId {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

impl PartialEq<&str> for SourceId {
    fn eq(&self, other: &&str) -> bool {
        *self.0 == **other
    }
}

impl From<SourceId> for Arc<str> {
    fn from(id: SourceId) -> Self {
        id.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_takes_lowercase_letters_digits_and_inner_dashes_up_to_32() {
        for id in ["sales", "crm-2", "a", "0", "a-b-c", Source::DEFAULT_ID, &"a".repeat(32)] {
            assert_eq!(SourceId::parse(id).map(|id| id.to_string()), Ok(id.to_owned()), "{id}");
        }
        let refused = [
            "",
            "Sales",
            "A1",
            "-ops",
            "ops-",
            "-",
            "my_db",
            "sales db",
            "säles",
            "a.b",
            &"a".repeat(33),
        ];
        for id in refused {
            assert_eq!(SourceId::parse(id), Err(SourceIdError), "{id}");
        }
    }

    #[test]
    fn default_is_the_default_source_id() {
        assert_eq!(SourceId::default(), Source::DEFAULT_ID);
    }

    #[test]
    fn split_tool_undoes_tool_prefix() {
        let id = SourceId::parse("crm-2").expect("valid id");
        let name = format!("{}read", id.tool_prefix());
        assert_eq!(name, "crm-2_read");
        assert_eq!(SourceId::split_tool(&name), Some(("crm-2", "read")));
        assert_eq!(SourceId::split_tool("read"), None);
    }
}

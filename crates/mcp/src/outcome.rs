//! How a routed tool call ended.

/// How a tool call ended, as tool routing classifies it.
///
/// Value-free: [`CallRecord`](crate::CallRecord) carries it to observers,
/// and [`ErrorContext`](crate::ErrorContext) sees it for each tool error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The tool returned its result.
    Ok,
    /// dbmcp refused the statement.
    Refused,
    /// The database reported an error.
    DbError,
    /// The statement outlasted the query timeout.
    Timeout,
    /// The database could not be reached.
    Connection,
    /// The call's parameters were rejected.
    Invalid,
    /// The call was cancelled before it finished.
    Cancelled,
    /// Any other tool failure.
    ToolError,
}

impl Outcome {
    /// Returns the error kind spelling, or `None` for [`Outcome::Ok`].
    #[must_use]
    pub const fn error_type(self) -> Option<&'static str> {
        Some(match self {
            Self::Ok => return None,
            Self::Refused => "refused",
            Self::DbError => "db_error",
            Self::Timeout => "timeout",
            Self::Connection => "connection",
            Self::Invalid => "invalid",
            Self::Cancelled => "cancelled",
            Self::ToolError => "tool_error",
        })
    }

    /// Returns the outcome whose error kind is spelled `kind`, if any.
    #[must_use]
    pub fn from_kind(kind: &str) -> Option<Self> {
        [
            Self::Refused,
            Self::DbError,
            Self::Timeout,
            Self::Connection,
            Self::Invalid,
            Self::Cancelled,
            Self::ToolError,
        ]
        .into_iter()
        .find(|outcome| outcome.error_type() == Some(kind))
    }
}

#[cfg(test)]
mod tests {
    use super::Outcome;

    #[test]
    fn from_kind_reads_each_error_type_back() {
        for outcome in [
            Outcome::Ok,
            Outcome::Refused,
            Outcome::DbError,
            Outcome::Timeout,
            Outcome::Connection,
            Outcome::Invalid,
            Outcome::Cancelled,
            Outcome::ToolError,
        ] {
            let back = outcome.error_type().and_then(Outcome::from_kind);
            assert_eq!(back, (outcome != Outcome::Ok).then_some(outcome));
        }
        assert_eq!(Outcome::from_kind("spoof"), None);
    }
}

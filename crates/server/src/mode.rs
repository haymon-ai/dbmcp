//! The server mode: the switches, fixed at startup, that pick the tools and render their texts.

use crate::types::MAX_TIMEOUT_SECS;

/// Which tools a backend registers, and what its instructions and tool texts say.
///
/// Built once at startup; the tool list never changes for the life of the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    /// No `write` tool.
    pub readonly: bool,
    /// A database is pinned: requests carry no `database` parameter.
    ///
    /// A `SQLite` file always names its database, so `SQLite` is always pinned.
    pub pinned: bool,
    /// Column rules (`privacy.rules`) exist.
    pub rules: bool,
    /// Values can come back masked: global detection runs or column rules exist.
    pub masking: bool,
    /// The per-call `timeout` range, `None` when no value of it can help.
    pub timeout: Option<Timeout>,
}

/// The per-call `timeout` range in seconds a caller can choose from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeout {
    /// The configured query timeout a call runs under without `timeout`.
    pub default: u64,
    /// The largest `timeout` a call may pass.
    pub max: u64,
}

impl Timeout {
    /// Returns the range for the configured `default` and `max` (`0` = no cap).
    ///
    /// `None` when the timeout is disabled (`default` is `0`) or the cap is
    /// no higher than the default: `timeout` can then only fail or shorten a call.
    #[must_use]
    pub const fn offered(default: u64, max: u64) -> Option<Self> {
        let max = if max == 0 || max > MAX_TIMEOUT_SECS {
            MAX_TIMEOUT_SECS
        } else {
            max
        };
        if default == 0 || max <= default {
            None
        } else {
            Some(Self { default, max })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_TIMEOUT_SECS, Timeout};

    #[test]
    fn timeout_is_offered_only_above_the_default() {
        assert_eq!(Timeout::offered(30, 120), Some(Timeout { default: 30, max: 120 }));
        assert_eq!(Timeout::offered(30, 30), None);
        assert_eq!(Timeout::offered(30, 10), None);
        assert_eq!(Timeout::offered(0, 120), None);
        assert_eq!(Timeout::offered(0, 0), None);
        assert_eq!(
            Timeout::offered(30, 0),
            Some(Timeout {
                default: 30,
                max: MAX_TIMEOUT_SECS
            })
        );
    }
}

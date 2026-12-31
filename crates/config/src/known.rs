//! A read-only view of every setting, for callers that store, edit or show configs.

use crate::registry::{Kind, SETTINGS, Setting};

/// One setting of the config: its key path and what its value is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownSetting(Setting);

impl KnownSetting {
    /// Dotted YAML key path, such as `database.host`.
    #[must_use]
    pub const fn path(self) -> &'static str {
        self.0.path
    }

    /// Its root section, such as `database`; `None` for a top-level setting such as `transport`.
    #[must_use]
    pub fn section(self) -> Option<&'static str> {
        self.0.path.split_once('.').map(|(section, _)| section)
    }

    /// Whether its value is a credential, which must never be shown or logged.
    #[must_use]
    pub const fn is_secret(self) -> bool {
        self.0.secret
    }

    /// Whether its value names a file.
    #[must_use]
    pub const fn is_path(self) -> bool {
        matches!(self.0.kind, Kind::Path { .. })
    }

    /// Whether a `sources:` entry may set it.
    #[must_use]
    pub fn per_source(self) -> bool {
        self.0.per_source()
    }
}

/// Every setting, in documentation order.
pub fn known_settings() -> impl ExactSizeIterator<Item = KnownSetting> {
    SETTINGS.iter().copied().map(KnownSetting)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setting_is_listed_in_order() {
        let paths: Vec<&str> = known_settings().map(KnownSetting::path).collect();
        let expected: Vec<&str> = SETTINGS.iter().map(|setting| setting.path).collect();
        assert_eq!(paths, expected);
    }

    #[test]
    fn sections_are_the_first_key() {
        let section = |path: &str| {
            known_settings()
                .find(|setting| setting.path() == path)
                .expect("a setting")
                .section()
        };
        assert_eq!(section("transport"), None);
        assert_eq!(section("database.host"), Some("database"));
        assert_eq!(section("privacy.rules"), Some("privacy"));
    }

    #[test]
    fn source_files_are_the_paths_a_source_sets() {
        let files: Vec<&str> = known_settings()
            .filter(|setting| setting.per_source() && setting.is_path())
            .map(KnownSetting::path)
            .collect();
        assert_eq!(
            files,
            [
                "database.ssl_ca",
                "database.ssl_cert",
                "database.ssl_key",
                "ssh.key",
                "ssh.known_hosts",
            ]
        );
    }
}

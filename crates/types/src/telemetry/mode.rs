//! Telemetry mode selector.

/// What the telemetry pipeline does with its usage counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Export over OTLP/HTTP (protobuf).
    Otlp,
    /// Build the same request as `otlp`, print it to stderr, send nothing.
    Log,
    /// Build nothing: no reader, no client.
    Off,
}

impl Mode {
    /// The mode an unset `telemetry.mode` resolves to.
    pub const DEFAULT: Self = Self::Otlp;

    /// Returns the setting value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Otlp => "otlp",
            Self::Log => "log",
            Self::Off => "off",
        }
    }
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_spells_each_setting_value() {
        assert_eq!(Mode::Otlp.as_str(), "otlp");
        assert_eq!(Mode::Log.as_str(), "log");
        assert_eq!(Mode::Off.as_str(), "off");
    }

    #[test]
    fn mode_display_matches_setting_value() {
        for mode in [Mode::Otlp, Mode::Log, Mode::Off] {
            assert_eq!(mode.to_string(), mode.as_str());
        }
    }

    #[test]
    fn unset_mode_resolves_to_otlp() {
        assert_eq!(Mode::DEFAULT, Mode::Otlp);
    }
}

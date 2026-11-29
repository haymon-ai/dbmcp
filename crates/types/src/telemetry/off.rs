//! Why telemetry resolved off.

/// Why telemetry resolved off; the startup notice names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Off {
    /// `telemetry.mode` is `off`.
    Mode,
    /// `DO_NOT_TRACK` opted out of the maintainers' collector.
    DoNotTrack,
}

impl Off {
    /// Returns the setting or variable that turned telemetry off.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mode => "telemetry.mode",
            Self::DoNotTrack => "DO_NOT_TRACK",
        }
    }
}

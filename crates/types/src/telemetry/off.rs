//! Why telemetry resolved off.

/// Why telemetry resolved off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Off {
    /// `telemetry.mode` is `off`, set or by default.
    Mode,
    /// `DO_NOT_TRACK` opted out of the default collector.
    DoNotTrack,
}

//! Where a running telemetry pipeline writes its requests.

/// What a running pipeline does with each export request.
///
/// [`super::Mode`] minus `off`: an off pipeline has no section at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sink {
    /// Send each request over OTLP/HTTP (protobuf).
    Otlp,
    /// Print each request to stderr and send nothing.
    Log,
}

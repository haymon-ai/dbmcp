//! Tracing setup: the stderr subscriber whose filter keeps SQL and values out of the log.

use dbmcp_types::LogLevel;
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

/// Installs the stderr subscriber; keeps one that is already installed.
pub(crate) fn init(log_level: LogLevel) {
    // Fails only if a subscriber is already installed; keep that one.
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(level(log_level))
        .with_ansi(false)
        .finish()
        .with(filter(log_level))
        .try_init();
}

/// Builds the stderr filter for the configured log level.
///
/// Dependencies log at WARN at most; targets that log user SQL, values, or
/// client strings never log.
fn filter(level: LogLevel) -> Targets {
    let level = self::level(level);
    Targets::new()
        .with_default(level.min(tracing::Level::WARN))
        .with_target("dbmcp", level)
        .with_target("ureq_eyeballs", level)
        .with_target("sqlx::query", LevelFilter::OFF)
        .with_target("sqlx::postgres::notice", LevelFilter::OFF)
        .with_target("sqlparser", LevelFilter::OFF)
        .with_target("rmcp", LevelFilter::OFF)
}

/// Maps the configured log level to its tracing level.
fn level(level: LogLevel) -> tracing::Level {
    match level {
        LogLevel::Error => tracing::Level::ERROR,
        LogLevel::Warn => tracing::Level::WARN,
        LogLevel::Info => tracing::Level::INFO,
        LogLevel::Debug => tracing::Level::DEBUG,
        LogLevel::Trace => tracing::Level::TRACE,
    }
}

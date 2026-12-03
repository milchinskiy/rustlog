#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![doc = include_str!("../README.md")]

#[cfg(any(feature = "log", feature = "tracing"))]
mod adapters;
mod diagnostic;
mod filter;
mod format;
mod logger;
mod macros;
mod output;
mod record;
#[cfg(feature = "rolling")]
mod rolling;
mod timer;
mod timestamp;
#[cfg(feature = "non-blocking")]
mod worker;

#[cfg(feature = "log")]
pub use adapters::LogAdapter;
#[cfg(feature = "tracing")]
pub use adapters::TracingLayer;
pub use diagnostic::{Diagnostic, Operation};
pub use filter::{ConfigError, Filter, Level, LevelFilter, ParseLevelError};
#[cfg(feature = "json")]
pub use format::JsonFormatter;
#[cfg(feature = "systemd")]
pub use format::SystemdFormatter;
pub use format::{ColorMode, FormatContext, Formatter, TextFormatter, Timestamp, UtcOffset};
pub use logger::{
    InitError, LogError, Logger, LoggerBuilder, LoggerStats, OutputError, global, init,
};
pub use output::{Destination, DestinationStats};
pub use record::{Field, Metadata, Record, SpanContext, Value};
#[cfg(feature = "rolling")]
pub use rolling::RollingFile;
pub use timer::TimerGuard;
#[cfg(feature = "non-blocking")]
pub use worker::{Backpressure, Queue};

/// Checks the default logger for a severity and target. Returns false before
/// initialization. See [`Logger::enabled`] for how this check relates to a
/// later submission.
#[must_use]
pub fn enabled(level: Level, target: &str) -> bool {
    global().is_some_and(|logger| logger.enabled(level, target))
}

# Rustlog

This is a general-purpose Rust logging library with structured records,
independent logger instances, and an explicit process-wide default. The core
uses the standard library. Linux, Windows, and macOS are the target platforms.
The minimum supported Rust version is **1.89**.

```toml
[dependencies]
rustlog = "0.4.0"
```

## Quick start

```rust
fn main() -> Result<(), rustlog::InitError> {
    rustlog::init()?;
    rustlog::info!(target: "network", status = 200, elapsed_ms = 42, "Request completed");
    Ok(())
}
```

`init()` installs a stderr logger at INFO and explicitly loads `RUST_LOG`.
Global calls before installation do nothing. Local loggers use the same
pipeline, and cloning a handle shares its destinations and filters.

```rust,no_run
use rustlog::{Destination, Filter, LevelFilter, Logger, TextFormatter, Timestamp, Value};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let logger = Logger::builder()
    .filter("warn,worker=debug".parse::<Filter>()?)
    .destination(Destination::file("worker.log"))
    .destination(Destination::stderr().filter(LevelFilter::Warn)
        .formatter(TextFormatter::default().timestamp(Timestamp::Off).location(true)))
    .build()?;

let endpoint = String::from("/api/orders");
rustlog::debug!(logger: logger, target: "worker", endpoint = &endpoint, "Received request");
rustlog::warn!(logger: logger, target: "worker", retry = Value::debug(&(2, 5)), "Retry scheduled");
logger.flush()?;
# Ok(())
# }
```

Use `Destination::writer` for a custom sink. With no destinations configured,
the builder uses stderr. Use `LoggerBuilder::try_init()` to build and install a
configured logger or `Logger::install()` to install an existing handle.

## Filtering

TRACE, DEBUG, INFO, WARN, and ERROR are available in debug and release builds.
`LevelFilter::Off` disables a threshold. The logger filter must pass before
any destination can accept a record. Destination filters default to TRACE.
A native macro evaluates arguments and fields only when at least one
destination accepts its severity and target. The default target is the calling
module path.

`RUST_LOG=warn,myapp=debug,myapp::network=trace` sets a WARN base with
overrides for literal, case-sensitive target prefixes. The longest matching
prefix wins. The same directive syntax works with `str::parse::<Filter>()`,
as shown above.

`LoggerBuilder::from_env()` opts in to loading the environment. A programmatic
`filter()` or `level()` replaces the entire environment filter regardless of
builder call order. `Logger::set_filter` and `set_destination_filter` replace
runtime filters for future admissions.

## Formatting and fields

Text output is single-line by default. Use `TextFormatter` to select which
metadata to show or implement `Formatter` for custom output. Set
`Destination::color()` to override automatic terminal color.

Structured fields support borrowed strings, characters, booleans, full-width
signed and unsigned integers, floats, null, and deferred `Display` or
`Debug`. The text formatter preserves field order and duplicate keys.
The JSON formatter uses sorted object keys with last-value-wins semantics.
Enable `json` and select `JsonFormatter` for one JSON object per line.
User fields form a nested `fields` object. Duplicate keys use the last
value. Optional values such as `Option<u64>` become null when absent.

Timestamps default to RFC 3339 UTC. Use `Timestamp::Fixed` for an explicit
offset or enable `localtime` to select `Timestamp::Local`. For systemd
journal streams, enable `systemd` and select `SystemdFormatter`.

## Errors and flushing

Macros are best-effort. Use `Logger::log()` for failures known when the
call returns, and `Logger::stats()` for cumulative counters. Call
`Logger::flush()` to flush writers, wait for earlier queued records, and
retrieve worker I/O errors. File flushes offer no durability guarantee.
Enable `LoggerBuilder::retain_errors(true)` and read `Logger::diagnostics()`
for bounded failure details from macros, adapters, and workers. Intentional
queue drops are retained separately from operational failures.

## Timing

```rust
# let logger = rustlog::Logger::builder().build().unwrap();
let result = rustlog::scope_time!(logger: logger, target: "startup", "load settings", {
    6 * 7
});
assert_eq!(result, 42);
```

Omit the block to time the remainder of a lexical scope. The timer emits an
`elapsed_ns` field at drop, including on early return or unwind. Text output also appends a readable
duration, for example `load settings took 1.234 ms`. Suspension
time across `.await` is included. The label is evaluated only if the timer
starts, and output uses the filters in effect when it ends.

## Background output and rolling files

Enable `non-blocking` to put a destination's writer on a worker with a
bounded queue. Choose `Backpressure::Block` to wait for space or
`Backpressure::DropNewest` to reject records when the queue is full.

```rust
# #[cfg(all(feature = "rolling", feature = "non-blocking"))]
# fn configure(dir: std::path::PathBuf) -> Result<(), Box<dyn std::error::Error>> {
use rustlog::{Backpressure, Destination, Logger, Queue, RollingFile};
use std::num::{NonZeroU64, NonZeroUsize};

let files = RollingFile::new(
    dir,
    NonZeroU64::new(8 * 1024 * 1024).unwrap(),
    NonZeroUsize::new(4).unwrap(),
).prefix("myapp")?;
let queue = Queue::new(
    NonZeroUsize::new(256).unwrap(),
    NonZeroUsize::new(64 * 1024).unwrap(),
    Backpressure::DropNewest,
);
let logger = Logger::builder()
    .destination(Destination::rolling(files).non_blocking(queue))
    .build()?;
rustlog::info!(logger: logger, "Worker started");
logger.shutdown()?;
# Ok(())
# }
```

Rolling files resume the highest sequence on restart and apply retention to
the configured prefix. Give each directory and prefix combination a single
live owner. Call `shutdown()` to drain and join workers and report pending
failures, including when using the process-wide logger.

## Ecosystem adapters

Install `LogAdapter` before starting producers. Attach `TracingLayer` to
an existing subscriber. Both can share the same logger with native calls.
Use `TracingLayer::span_context(true)` to include enclosing span names and
current attributes. JSON keeps them in a separate root-to-leaf `spans` array.

```rust
# #[cfg(all(feature = "log", feature = "tracing"))]
# fn configure() -> Result<(), Box<dyn std::error::Error>> {
use rustlog::{LogAdapter, Logger, TracingLayer};
use tracing_subscriber::prelude::*;

let logger = Logger::builder().build()?;
LogAdapter::new(logger.clone()).install()?;
let subscriber = tracing_subscriber::registry().with(TracingLayer::new(logger.clone()));
tracing::subscriber::with_default(subscriber, || {
    log::info!(code = 200; "Via the facade");
    tracing::info!(code = 200, "Via the event layer");
});
logger.flush()?;
# Ok(())
# }
```

Keep tracing's `log-always` feature off when collecting both interfaces.
That feature mirrors tracing events as ordinary facade records without a
source marker. The layer skips `tracing-log` bridge events by default.
Opt in via `include_log_events(true)` when routing the facade through that
bridge.

## Cargo features

| Feature | Functionality | Direct normal dependencies |
| --- | --- | --- |
| Default | Local and global logging, structured fields, filters, text, output, timers | None |
| `json` | Newline-delimited JSON | None |
| `systemd` | Journal stream severity prefixes | None |
| `rolling` | Size-based rolling files | None |
| `non-blocking` | Bounded background output | None |
| `localtime` | System-local timestamps | `time` |
| `log` | Facade adapter | `log` |
| `tracing` | Subscriber layer and bridge detection | `tracing`, `tracing-subscriber`, `tracing-log` |

Default builds have zero direct or transitive normal or build dependencies.
The checked-in lockfile makes this repository's checks reproducible.
Downstream applications resolve their own lockfiles.

Release history is in `CHANGELOG.md`. Rustlog is licensed under either the
MIT license or Apache License 2.0, at your option. Both license texts ship
with the crate.

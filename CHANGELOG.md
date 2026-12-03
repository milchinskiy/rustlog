# Changelog

All notable changes are documented in this file using the
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) format and
[Semantic Versioning](https://semver.org/).

## [0.4.0]

This is a complete, incompatible architectural redesign of Rustlog 0.3.2.

### Added

- A unified, explicitly installed global logger and independently owned logger handles.
- Typed fields, target-prefix and per-destination filtering, a runtime OFF threshold,
  lazy native macros, and structured scope timers.
- Per-destination formatters, multiple simultaneous destinations, explicit
  flushing, fallible delivery, counters, and opt-in bounded error diagnostics.
- Submit existing records with their original timestamp, origin, and metadata.
  Optional values map to null when absent. Scope timers show a readable
  duration in text and provide integer nanoseconds in structured fields.
- Optional JSON, systemd streams, bounded workers, rolling files, and explicit
  `log` and tracing integration.
- JSON uses a nested fields object with last-value-wins keys. Optional
  tracing span context includes root-to-leaf names and updated attributes,
  with separate fields for each span.
- Rolling files resume from disk by prefix and retain files across restarts.
  Bounded workers close queues before joining and report drain errors.

### Changed

- MSRV is Rust 1.89 with edition 2024 and an MSRV-aware dependency resolver.
- `init()` reads `RUST_LOG`. Use `LoggerBuilder::from_env()` for explicit
  configuration loading on a builder.
- Configure timestamps, colors, source locations, and thread metadata at
  runtime with formatters and destination settings. These settings were
  previously Cargo features or process-wide switches.
- Default features are empty. Default normal and build dependency graphs
  contain only Rustlog.

### Fixed

- TRACE and DEBUG are available in release builds. Disabled native records
  avoid evaluating their message arguments and fields.
- File build and global install conflicts report errors. Output failures,
  recursive submissions, and panicking writers follow an explicit contract.
- UTC timestamps cover pre-epoch dates, and local timestamps include an
  explicit offset.

### Removed

- Replace the root setter functions and `rustlog::local` module with
  `Logger::builder()`, `Destination`, and `logger:` macro syntax. Replace
  `init_from_env()` with `init()`, `ct_enabled()` with the runtime
  `enabled()` check, and direct `emit()` calls with `Logger::log()`.
- Replace groups and `*_group!` with `target:` or a structured field.
- Replace `Fatal` and `fatal!` with `Error` and `error!`.
- Replace banners with application-owned startup log messages. Use
  `scope_time!` for timing and the integer `elapsed_ns` field in place of
  the prototype duration-formatting API.
- Replace `build_static()` with ordinary cloneable logger handles.
- Remove the `RUST_LOG_*` prototype configuration variables and the
  `thread-id`, `timestamp`, `color`, and `file-line` features.

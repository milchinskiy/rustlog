//! Admission keeps a routing snapshot so filter changes can proceed while a
//! record is being assembled or delivered. Keeping destination identities fixed
//! lets each snapshot share the same outputs.

use crate::{
    ConfigError, Destination, DestinationStats, Diagnostic, Field, Filter, Level, LevelFilter,
    Metadata, Record,
    diagnostic::Retained,
    output::{Entry, Output},
};
use std::{
    error::Error,
    fmt,
    io::{self, Write},
    path::PathBuf,
    sync::{
        Arc, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

static GLOBAL: OnceLock<Logger> = OnceLock::new();

/// Returns the explicitly installed default logger, if any. An installed
/// handle remains in place for the lifetime of the process.
#[must_use]
pub fn global() -> Option<&'static Logger> {
    GLOBAL.get()
}

/// Installs the default stderr logger, reading `RUST_LOG` with an INFO base.
/// See [`LoggerBuilder::try_init`] for installation semantics.
///
/// # Errors
///
/// Returns an error for invalid environment configuration, output setup
/// failure, or an already installed default logger.
pub fn init() -> Result<(), InitError> {
    Logger::builder().from_env()?.try_init()
}

/// Native global initialization failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum InitError {
    /// A default logger is already installed.
    AlreadyInitialized,
    /// The environment configuration was invalid.
    Config(ConfigError),
    /// A destination could not be built.
    Build(OutputError),
}

impl fmt::Display for InitError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyInitialized => out.write_str("Rustlog global logger is already installed"),
            Self::Config(error) => error.fmt(out),
            Self::Build(error) => error.fmt(out),
        }
    }
}

impl Error for InitError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::AlreadyInitialized => None,
            Self::Config(error) => Some(error),
            Self::Build(error) => Some(error),
        }
    }
}

impl From<ConfigError> for InitError {
    fn from(error: ConfigError) -> Self {
        Self::Config(error)
    }
}

/// An operation failed for a particular destination.
#[derive(Debug)]
pub struct OutputError {
    index: usize,
    error: io::Error,
}

impl OutputError {
    /// Zero-based index in builder order.
    #[must_use]
    pub const fn destination(&self) -> usize {
        self.index
    }

    /// Underlying error. A full lossy queue reports `WouldBlock`.
    #[must_use]
    pub const fn io_error(&self) -> &io::Error {
        &self.error
    }
}

impl fmt::Display for OutputError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "destination {}: {}", self.index, self.error)
    }
}

impl Error for OutputError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.error)
    }
}

/// One or more outputs failed, or a call was rejected as recursive.
#[derive(Debug)]
#[non_exhaustive]
pub enum LogError {
    /// Rustlog was already emitting, flushing or shutting down on this thread.
    Reentrant,
    /// All destination failures for the operation, in builder order.
    Outputs(Vec<OutputError>),
}

impl fmt::Display for LogError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reentrant => out.write_str("recursive logging operation"),
            Self::Outputs(errors) => {
                for (index, error) in errors.iter().enumerate() {
                    if index != 0 {
                        out.write_str(", ")?;
                    }
                    error.fmt(out)?;
                }
                Ok(())
            }
        }
    }
}

impl Error for LogError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Reentrant => None,
            Self::Outputs(errors) => errors.first().map(|error| error as &dyn Error),
        }
    }
}

/// Snapshot of cumulative failure counters for a logger.
#[derive(Clone, Debug, Default)]
pub struct LoggerStats {
    destinations: Vec<DestinationStats>,
    reentrant: u64,
    adapter_failures: u64,
}

impl LoggerStats {
    /// Counts in destination creation order.
    #[must_use]
    pub fn destinations(&self) -> &[DestinationStats] {
        &self.destinations
    }

    /// Calls suppressed by the current thread's recursion guard.
    #[must_use]
    pub const fn reentrant(&self) -> u64 {
        self.reentrant
    }

    /// Adapter records rejected while capturing upstream fields.
    #[must_use]
    pub const fn adapter_failures(&self) -> u64 {
        self.adapter_failures
    }
}

#[derive(Clone, Debug)]
struct Routing {
    logger: Filter,
    destinations: Vec<Filter>,
}

impl Routing {
    fn enabled(&self, level: Level, target: &str) -> bool {
        self.logger.enabled(level, target)
            && self
                .destinations
                .iter()
                .any(|filter| filter.enabled(level, target))
    }
}

struct Inner {
    all_off: AtomicBool,
    routes: RwLock<Arc<Routing>>,
    outputs: Vec<Output>,
    reentrant: AtomicU64,
    adapter_failures: AtomicU64,
    adapter_diagnostics: Retained,
}

/// A thread-safe shared logger handle. Clones share outputs and filters.
/// Independently built loggers own their synchronization and resources.
///
/// Each admission uses one filter snapshot through delivery. The logger-wide
/// filter must pass before any destination filter applies. Matching destinations
/// are tried in builder order, even after an earlier failure. Sequential calls
/// on one thread preserve submission order at each destination. Concurrent
/// calls can interleave in different orders at different destinations.
/// See [`Destination`] for write serialization and failure handling.
///
/// During delivery, flushing, shutdown, adapter field capture, worker I/O, and
/// formatter or writer destruction, recursive submissions on the same thread
/// are rejected across all logger instances. This also applies during unwind.
/// Rustlog reports failures through errors and [`Self::stats`] without
/// emitting diagnostic records.
///
/// Dropping the final local handle drains and joins any workers on a
/// best-effort basis. Call `shutdown` with the `non-blocking` feature to
/// retrieve final worker errors. Use [`Self::flush`] to observe flush errors
/// from synchronous writers before dropping the handle.
#[derive(Clone)]
pub struct Logger(Arc<Inner>);

impl fmt::Debug for Logger {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let routes = self
            .0
            .routes
            .read()
            .unwrap_or_else(|error| error.into_inner());
        out.debug_struct("Logger")
            .field("routing", &routes)
            .finish_non_exhaustive()
    }
}

impl Logger {
    /// Starts configuring a logger.
    pub fn builder() -> LoggerBuilder {
        LoggerBuilder::default()
    }

    /// Atomically installs this handle as the process-wide default. If
    /// installations race, one complete handle wins. Facade and tracing
    /// registration remain under application control.
    ///
    /// # Errors
    ///
    /// Returns [`InitError::AlreadyInitialized`] and drops this handle if
    /// another handle was installed first.
    pub fn install(self) -> Result<(), InitError> {
        GLOBAL.set(self).map_err(|_| InitError::AlreadyInitialized)
    }

    /// Checks current policy for a severity and target. A later submission
    /// can observe a newer policy. Returns false when the
    /// current thread is guarded against recursive submissions.
    #[must_use]
    pub fn enabled(&self, level: Level, target: &str) -> bool {
        Entry::available()
            && !self.0.all_off.load(Ordering::Acquire)
            && self
                .0
                .routes
                .read()
                .unwrap_or_else(|error| error.into_inner())
                .enabled(level, target)
    }

    /// Atomically replaces the logger-wide filter for future admissions.
    pub fn set_filter(&self, filter: impl Into<Filter>) {
        let filter = filter.into();
        let mut routes = self
            .0
            .routes
            .write()
            .unwrap_or_else(|error| error.into_inner());
        let all_off = filter.is_off();
        Arc::make_mut(&mut routes).logger = filter;
        // Only the all-off case bypasses the routing lock. Publish it
        // before unlocking so updates cannot reorder the fast-path state.
        self.0.all_off.store(all_off, Ordering::Release);
    }

    /// Atomically replaces the filter at a zero-based destination index for
    /// future admissions. Returns false if that index does not exist.
    pub fn set_destination_filter(&self, index: usize, filter: impl Into<Filter>) -> bool {
        let filter = filter.into();
        let mut routes = self
            .0
            .routes
            .write()
            .unwrap_or_else(|error| error.into_inner());
        if index >= routes.destinations.len() {
            return false;
        }
        Arc::make_mut(&mut routes).destinations[index] = filter;
        true
    }

    /// Submits an already evaluated message and fields. Filtering uses the
    /// severity and target before constructing a record. A disabled submission
    /// succeeds without writing.
    ///
    /// # Errors
    ///
    /// Returns all destination failures detected by this call in builder order
    /// or [`LogError::Reentrant`]. Worker I/O failures surface on
    /// [`Self::flush`] or shutdown.
    pub fn log(
        &self,
        metadata: Metadata<'_>,
        message: fmt::Arguments<'_>,
        fields: &[Field<'_>],
    ) -> Result<(), LogError> {
        match self.prepare(metadata)? {
            Some(ticket) => ticket.submit(message, fields),
            None => Ok(()),
        }
    }

    /// Submits an existing record with its original timestamp, thread and
    /// source metadata. Uses the same filters and error handling as [`Self::log`].
    ///
    /// # Errors
    ///
    /// Returns destination failures or [`LogError::Reentrant`].
    pub fn log_record(&self, record: &Record<'_>) -> Result<(), LogError> {
        match self.prepare(record.metadata())? {
            Some(ticket) => ticket.emit(record),
            None => Ok(()),
        }
    }

    /// Visits every destination in builder order, even after a failure.
    /// Synchronous destinations call [`Write::flush`]. File flushes offer
    /// no durability guarantee.
    ///
    /// For each running worker, this waits for space to enqueue a barrier
    /// under either queue policy. The worker processes preceding records,
    /// flushes its writer, and clears any buffered write error at the barrier.
    /// If closure wins before the barrier can enter the queue, this waits for
    /// shutdown and returns the worker's final result instead.
    ///
    /// # Errors
    ///
    /// Returns destination flush errors or [`LogError::Reentrant`]. For
    /// each worker, the first buffered write error takes precedence over the
    /// barrier's flush error.
    pub fn flush(&self) -> Result<(), LogError> {
        let _entry = self.enter()?;
        collect(
            self.0
                .outputs
                .iter()
                .enumerate()
                .map(|(index, output)| (index, output.flush())),
        )
    }

    /// Closes all worker queues before waiting for any worker. Each worker
    /// drains its accepted queue in order, flushes the writer, and exits.
    /// Destinations are joined or flushed in builder order, even after an
    /// earlier failure.
    ///
    /// Queue insertion and closure are serialized per queue. An insertion
    /// that wins the race is drained. Blocked insertions and subsequent
    /// enqueues return `BrokenPipe` if closure wins. Calls through other
    /// clones wait for the same join and return its saved result. Repeated
    /// calls flush synchronous destinations again.
    ///
    /// Shutdown and final handle drop have no timeout. A stalled custom
    /// writer must be unblocked through its own interface.
    ///
    /// # Errors
    ///
    /// Returns destination failures or [`LogError::Reentrant`]. Each worker
    /// reports its first pending write error, or its final flush error if there
    /// is no pending write error.
    #[cfg(feature = "non-blocking")]
    pub fn shutdown(&self) -> Result<(), LogError> {
        let _entry = self.enter()?;
        for output in &self.0.outputs {
            output.close();
        }
        collect(
            self.0
                .outputs
                .iter()
                .enumerate()
                .map(|(index, output)| (index, output.shutdown())),
        )
    }

    /// Takes an inexpensive, non-transactional snapshot of diagnostic counts.
    #[must_use]
    pub fn stats(&self) -> LoggerStats {
        LoggerStats {
            destinations: self.0.outputs.iter().map(Output::stats).collect(),
            reentrant: self.0.reentrant.load(Ordering::Relaxed),
            adapter_failures: self.0.adapter_failures.load(Ordering::Relaxed),
        }
    }

    /// Returns retained diagnostics when enabled by [`LoggerBuilder::retain_errors`].
    ///
    /// The snapshot contains up to one failure and one intentional queue drop
    /// per destination, plus the most recent adapter failure. Different
    /// destinations may be sampled at different times. Reading does not clear
    /// entries. Worker failures are recorded when they occur, and returning
    /// them at a later barrier or shutdown does not count them again.
    #[must_use]
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        let mut diagnostics = Vec::new();
        for output in &self.0.outputs {
            output.diagnostics(&mut diagnostics);
        }
        self.0.adapter_diagnostics.snapshot(&mut diagnostics);
        diagnostics
    }

    #[cfg(any(feature = "log", feature = "tracing"))]
    pub(crate) fn adapter_failed(&self, detail: fmt::Arguments<'_>) {
        self.0.adapter_failures.fetch_add(1, Ordering::Relaxed);
        let _entry = Entry::enter();
        self.0
            .adapter_diagnostics
            .record(crate::Operation::Adapter, io::ErrorKind::Other, detail);
    }

    pub(crate) fn enter(&self) -> Result<Entry, LogError> {
        Entry::enter().ok_or_else(|| {
            self.0.reentrant.fetch_add(1, Ordering::Relaxed);
            LogError::Reentrant
        })
    }

    fn prepare<'a>(&'a self, metadata: Metadata<'a>) -> Result<Option<Admission<'a>>, LogError> {
        // Reject recursive calls before evaluating native macro arguments.
        // Only the submission holds the thread-local guard.
        if !Entry::available() {
            self.0.reentrant.fetch_add(1, Ordering::Relaxed);
            return Err(LogError::Reentrant);
        }
        if self.0.all_off.load(Ordering::Acquire) {
            return Ok(None);
        }
        let routes = self
            .0
            .routes
            .read()
            .unwrap_or_else(|error| error.into_inner());
        if !routes.enabled(metadata.level(), metadata.target()) {
            return Ok(None);
        }
        Ok(Some(Admission {
            logger: self,
            metadata,
            routes: Arc::clone(&routes),
        }))
    }

    #[doc(hidden)]
    pub fn __prepare<'a>(&'a self, metadata: Metadata<'a>) -> Option<Admission<'a>> {
        self.prepare(metadata).ok().flatten()
    }
}

fn collect(results: impl Iterator<Item = (usize, io::Result<()>)>) -> Result<(), LogError> {
    let errors: Vec<_> = results
        .filter_map(|(index, result)| result.err().map(|error| OutputError { index, error }))
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(LogError::Outputs(errors))
    }
}

#[doc(hidden)]
pub struct Admission<'a> {
    logger: &'a Logger,
    metadata: Metadata<'a>,
    routes: Arc<Routing>,
}

impl Admission<'_> {
    #[doc(hidden)]
    pub fn submit(self, message: fmt::Arguments<'_>, fields: &[Field<'_>]) -> Result<(), LogError> {
        let record = Record::new(self.metadata, message, fields);
        self.emit(&record)
    }

    pub(crate) fn emit(self, record: &Record<'_>) -> Result<(), LogError> {
        let _entry = self.logger.enter()?;
        collect(
            self.logger
                .0
                .outputs
                .iter()
                .zip(&self.routes.destinations)
                .enumerate()
                .filter(|(_, (_, filter))| {
                    filter.enabled(self.metadata.level(), self.metadata.target())
                })
                .map(|(index, (output, _))| (index, output.emit(record))),
        )
    }
}

/// Configures an independently owned logger or the default global handle.
#[derive(Debug, Default)]
#[must_use]
pub struct LoggerBuilder {
    environment: Option<Filter>,
    programmatic: Option<Filter>,
    destinations: Vec<Destination>,
    retain_errors: bool,
}

impl LoggerBuilder {
    /// Enables bounded last-error diagnostics. Off by default.
    ///
    /// This installs no callback and writes no additional log output.
    /// See [`Logger::diagnostics`] for retention and ordering.
    pub fn retain_errors(mut self, enabled: bool) -> Self {
        self.retain_errors = enabled;
        self
    }

    /// Sets a logger-wide filter. It overrides any environment filter.
    pub fn filter(mut self, filter: impl Into<Filter>) -> Self {
        self.programmatic = Some(filter.into());
        self
    }

    /// Sets a logger-wide threshold without target overrides.
    pub fn level(self, level: LevelFilter) -> Self {
        self.filter(level)
    }

    /// Loads and validates `RUST_LOG`. Programmatic filtering takes precedence
    /// regardless of builder method order.
    ///
    /// # Errors
    ///
    /// Returns an error if `RUST_LOG` is malformed or not Unicode.
    pub fn from_env(mut self) -> Result<Self, ConfigError> {
        self.environment = Filter::from_env()?;
        Ok(self)
    }

    /// Appends a destination. An empty list defaults to stderr at build time.
    pub fn destination(mut self, destination: Destination) -> Self {
        self.destinations.push(destination);
        self
    }

    /// Appends a standard error destination.
    pub fn stderr(self) -> Self {
        self.destination(Destination::stderr())
    }

    /// Appends a standard output destination.
    pub fn stdout(self) -> Self {
        self.destination(Destination::stdout())
    }

    /// Appends an append-only file destination.
    pub fn file(self, path: impl Into<PathBuf>) -> Self {
        self.destination(Destination::file(path))
    }

    /// Appends a custom writer destination.
    pub fn writer(self, writer: impl Write + Send + 'static) -> Self {
        self.destination(Destination::writer(writer))
    }

    /// Opens all destinations and creates a shared logger handle.
    ///
    /// # Errors
    ///
    /// Returns the index and cause of the first destination initialization
    /// failure. Already created files or directories may remain on disk.
    pub fn build(mut self) -> Result<Logger, OutputError> {
        if self.destinations.is_empty() {
            self.destinations.push(Destination::stderr());
        }
        let mut filters = Vec::with_capacity(self.destinations.len());
        let mut outputs = Vec::with_capacity(self.destinations.len());
        for (index, destination) in self.destinations.into_iter().enumerate() {
            let (filter, output) = destination
                .open(index, self.retain_errors)
                .map_err(|error| OutputError { index, error })?;
            filters.push(filter);
            outputs.push(output);
        }
        let routes = Routing {
            logger: self.programmatic.or(self.environment).unwrap_or_default(),
            destinations: filters,
        };
        Ok(Logger(Arc::new(Inner {
            all_off: AtomicBool::new(routes.logger.is_off()),
            routes: RwLock::new(Arc::new(routes)),
            outputs,
            reentrant: AtomicU64::new(0),
            adapter_failures: AtomicU64::new(0),
            adapter_diagnostics: Retained::new(self.retain_errors, None, false),
        })))
    }

    /// Builds and installs a default logger with [`Logger::install`].
    ///
    /// # Errors
    ///
    /// Returns a build error or [`InitError::AlreadyInitialized`]. A build
    /// failure leaves the default untouched. Concurrent candidates can each
    /// build outputs before one wins installation. Failed or losing candidates
    /// release their resources and may leave files or directories created
    /// during the build.
    pub fn try_init(self) -> Result<(), InitError> {
        if global().is_some() {
            return Err(InitError::AlreadyInitialized);
        }
        self.build().map_err(InitError::Build)?.install()
    }
}

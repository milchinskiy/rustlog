//! Complete records are formatted before taking the destination lock so slow
//! formatting does not serialize writers. The entry guard is shared across
//! loggers on a thread because different loggers can reach the same sink.

use crate::{
    ColorMode, Diagnostic, Filter, FormatContext, Formatter, Operation, Record, TextFormatter,
    diagnostic::Retained,
};
use std::{
    cell::Cell,
    fmt::{self, Write as _},
    fs::OpenOptions,
    io::{self, IsTerminal, Write},
    panic::{self, AssertUnwindSafe},
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
}

pub(crate) struct Entry(std::marker::PhantomData<*mut ()>);

impl Entry {
    pub(crate) fn available() -> bool {
        ACTIVE.try_with(|active| !active.get()).unwrap_or(false)
    }

    pub(crate) fn enter() -> Option<Self> {
        ACTIVE
            .try_with(|active| {
                if active.replace(true) {
                    None
                } else {
                    Some(Self(std::marker::PhantomData))
                }
            })
            .ok()
            .flatten()
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        let _ = ACTIVE.try_with(|active| active.set(false));
    }
}

pub(crate) fn catch<T>(run: impl FnOnce() -> T) -> Result<T, ()> {
    panic::catch_unwind(AssertUnwindSafe(run)).map_err(|payload| {
        // A custom panic payload can itself panic on destruction.
        if let Err(second) = panic::catch_unwind(AssertUnwindSafe(|| drop(payload))) {
            std::mem::forget(second);
        }
    })
}

/// Configuration for one output destination.
///
/// A destination owns its writer and formatter. Its filter is evaluated
/// after the logger-wide filter. The initial destination threshold is TRACE.
///
/// Synchronous output holds the destination's writer lock for the entire
/// record and takes the standard stream lock once per record on stdout and
/// stderr. Other destinations and loggers can make progress concurrently,
/// subject to shared sinks and stream locks. A call can wait on any of its
/// synchronous destinations.
///
/// Serialization covers write attempts through the destination. Writes through
/// separately opened file handles, external writers, or other processes depend
/// on the operating system and sink. Partial and interrupted writes are handled
/// using standard I/O semantics. A failed record may leave a prefix in the
/// sink. Rustlog reports I/O errors such as broken pipes and full disks
/// through [`crate::OutputError`] without retrying the whole record.
///
/// An unwinding panic in a writer method or a poisoned writer lock quarantines
/// that writer. Other destinations remain available. Rustlog holds no
/// configuration lock during writer calls. Rust's panic hook and abort
/// behavior still apply.
#[must_use]
pub struct Destination {
    writer: WriterSpec,
    filter: Filter,
    formatter: ProtectedFormatter,
    color: ColorMode,
    #[cfg(feature = "non-blocking")]
    queue: Option<crate::Queue>,
}

impl fmt::Debug for Destination {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Destination")
            .field("filter", &self.filter)
            .field("color", &self.color)
            .finish_non_exhaustive()
    }
}

enum WriterSpec {
    Stdout,
    Stderr,
    File(PathBuf),
    Custom(ProtectedWriter),
    #[cfg(feature = "rolling")]
    Rolling(crate::RollingFile),
}

impl Destination {
    fn new(writer: WriterSpec) -> Self {
        Self {
            writer,
            filter: Filter::new(crate::LevelFilter::Trace),
            formatter: ProtectedFormatter(Some(Box::new(TextFormatter::default()))),
            color: ColorMode::Auto,
            #[cfg(feature = "non-blocking")]
            queue: None,
        }
    }

    /// Configures standard output.
    pub fn stdout() -> Self {
        Self::new(WriterSpec::Stdout)
    }

    /// Configures standard error.
    pub fn stderr() -> Self {
        Self::new(WriterSpec::Stderr)
    }

    /// Configures an append-only file, opened when the logger is built.
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self::new(WriterSpec::File(path.into()))
    }

    /// Configures an owned custom writer. Automatic color treats it as a
    /// nonterminal.
    ///
    /// Avoid taking locks already held by the caller or waiting on a thread
    /// that needs the same sink.
    pub fn writer(writer: impl Write + Send + 'static) -> Self {
        Self::new(WriterSpec::Custom(ProtectedWriter(Some(Box::new(writer)))))
    }

    /// Configures a size-rotated file set.
    #[cfg(feature = "rolling")]
    pub fn rolling(files: crate::RollingFile) -> Self {
        Self::new(WriterSpec::Rolling(files))
    }

    /// Sets the destination filter.
    pub fn filter(mut self, filter: impl Into<Filter>) -> Self {
        self.filter = filter.into();
        self
    }

    /// Sets the destination formatter.
    pub fn formatter(mut self, formatter: impl Formatter + 'static) -> Self {
        self.formatter = ProtectedFormatter(Some(Box::new(formatter)));
        self
    }

    /// Sets the ANSI color policy supplied to the formatter.
    pub fn color(mut self, color: ColorMode) -> Self {
        self.color = color;
        self
    }

    /// Writes on a dedicated worker with the given bounded queue policy.
    /// The formatter runs on the calling thread and the worker receives only
    /// owned, formatted UTF-8 bytes. Lossy enqueue waits only for ordinary
    /// queue synchronization, without waiting for capacity, destination I/O,
    /// or worker completion.
    ///
    /// Keep a shutdown handle outside the worker. A writer that holds a
    /// handle to its own logger can create a reference cycle. If the final
    /// handle is destroyed on its own worker, Rustlog detects the self-join
    /// and closes the queue so the worker can drain and exit.
    #[cfg(feature = "non-blocking")]
    pub fn non_blocking(mut self, queue: crate::Queue) -> Self {
        self.queue = Some(queue);
        self
    }

    pub(crate) fn open(self, index: usize, retain_errors: bool) -> io::Result<(Filter, Output)> {
        let (writer, terminal) = match self.writer {
            WriterSpec::Stdout => (Writer::Stdout, io::stdout().is_terminal()),
            WriterSpec::Stderr => (Writer::Stderr, io::stderr().is_terminal()),
            WriterSpec::File(path) => {
                let file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .map_err(|error| {
                        io::Error::new(error.kind(), format!("opening {}: {error}", path.display()))
                    })?;
                (Writer::File(file), false)
            }
            WriterSpec::Custom(writer) => (Writer::Custom(writer), false),
            #[cfg(feature = "rolling")]
            WriterSpec::Rolling(files) => (Writer::Rolling(files.open()?), false),
        };
        #[cfg(feature = "non-blocking")]
        let background = self.queue.is_some();
        #[cfg(not(feature = "non-blocking"))]
        let background = false;
        let diagnostics = Retained::new(retain_errors, Some(index), background);
        #[cfg(feature = "non-blocking")]
        let (delivery, record_limit) = if let Some(queue) = self.queue {
            (
                Delivery::Worker(crate::worker::Worker::spawn(
                    writer,
                    queue,
                    diagnostics.clone(),
                )?),
                queue.max_record_bytes().get(),
            )
        } else {
            (
                Delivery::Sync(Mutex::new(SyncWriter {
                    writer,
                    quarantined: false,
                })),
                usize::MAX,
            )
        };
        #[cfg(not(feature = "non-blocking"))]
        let (delivery, record_limit) = (
            Delivery::Sync(Mutex::new(SyncWriter {
                writer,
                quarantined: false,
            })),
            usize::MAX,
        );
        Ok((
            self.filter,
            Output {
                formatter: self.formatter,
                context: FormatContext::new(self.color.resolve(terminal)),
                delivery,
                record_limit,
                diagnostics,
                failures: AtomicU64::new(0),
                dropped: AtomicU64::new(0),
            },
        ))
    }
}

struct ProtectedFormatter(Option<Box<dyn Formatter>>);

impl Drop for ProtectedFormatter {
    fn drop(&mut self) {
        let _entry = Entry::enter();
        let formatter = self.0.take();
        let _ = catch(|| drop(formatter));
    }
}

pub(crate) struct ProtectedWriter(Option<Box<dyn Write + Send>>);

impl Drop for ProtectedWriter {
    fn drop(&mut self) {
        let _entry = Entry::enter();
        let writer = self.0.take();
        let _ = catch(|| drop(writer));
    }
}

pub(crate) enum Writer {
    Stdout,
    Stderr,
    File(std::fs::File),
    Custom(ProtectedWriter),
    #[cfg(feature = "rolling")]
    Rolling(crate::rolling::RollingWriter),
}

impl Writer {
    pub(crate) fn write_record(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Stdout => io::stdout().lock().write_all(bytes),
            Self::Stderr => io::stderr().lock().write_all(bytes),
            Self::File(file) => file.write_all(bytes),
            Self::Custom(writer) => writer.0.as_mut().unwrap().write_all(bytes),
            #[cfg(feature = "rolling")]
            Self::Rolling(writer) => writer.write_record(bytes),
        }
    }

    pub(crate) fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Stdout => io::stdout().lock().flush(),
            Self::Stderr => io::stderr().lock().flush(),
            Self::File(file) => file.flush(),
            Self::Custom(writer) => writer.0.as_mut().unwrap().flush(),
            #[cfg(feature = "rolling")]
            Self::Rolling(writer) => writer.flush(),
        }
    }
}

enum Delivery {
    Sync(Mutex<SyncWriter>),
    #[cfg(feature = "non-blocking")]
    Worker(crate::worker::Worker),
}

pub(crate) struct Output {
    formatter: ProtectedFormatter,
    context: FormatContext,
    delivery: Delivery,
    record_limit: usize,
    diagnostics: Retained,
    failures: AtomicU64,
    dropped: AtomicU64,
}

/// Cumulative counters for one destination.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DestinationStats {
    failures: u64,
    dropped: u64,
}

impl DestinationStats {
    /// Failed formatting, delivery, or flush operations, including worker I/O.
    /// Each attempted operation is counted once, including rejected operations
    /// against a quarantined writer. Intentional queue drops are separate.
    #[must_use]
    pub const fn failures(self) -> u64 {
        self.failures
    }
    /// Records rejected by a full lossy queue.
    #[must_use]
    pub const fn dropped(self) -> u64 {
        self.dropped
    }
}

struct Buffer {
    text: String,
    limit: usize,
    exceeded: bool,
}

impl fmt::Write for Buffer {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if self.exceeded || text.len() > self.limit - self.text.len() {
            self.exceeded = true;
            return Err(fmt::Error);
        }
        self.text.push_str(text);
        Ok(())
    }
}

impl Output {
    pub(crate) fn stats(&self) -> DestinationStats {
        #[cfg(feature = "non-blocking")]
        let background = match &self.delivery {
            Delivery::Worker(worker) => worker.failures(),
            Delivery::Sync(_) => 0,
        };
        #[cfg(not(feature = "non-blocking"))]
        let background = 0;
        DestinationStats {
            failures: self
                .failures
                .load(Ordering::Relaxed)
                .wrapping_add(background),
            dropped: self.dropped.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn diagnostics(&self, out: &mut Vec<Diagnostic>) {
        self.diagnostics.snapshot(out);
    }

    fn render(&self, record: &Record<'_>) -> io::Result<String> {
        let mut buffer = Buffer {
            text: String::with_capacity(256.min(self.record_limit)),
            limit: self.record_limit,
            exceeded: false,
        };
        let formatted = catch(|| {
            self.formatter
                .0
                .as_ref()
                .unwrap()
                .format(record, self.context, &mut buffer)?;
            buffer.write_char('\n')
        });
        match formatted {
            Ok(Ok(())) => Ok(buffer.text),
            _ if buffer.exceeded => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "formatted record exceeds queue byte limit",
            )),
            Ok(Err(_)) => Err(io::Error::other("record formatting failed")),
            Err(()) => Err(io::Error::other("record formatter panicked")),
        }
    }

    pub(crate) fn emit(&self, record: &Record<'_>) -> io::Result<()> {
        let text = self.render(record).inspect_err(|error| {
            self.record_failure(Operation::Format, error);
        })?;
        match &self.delivery {
            Delivery::Sync(writer) => {
                sync_io(writer, |writer| writer.write_record(text.as_bytes()))
                    .inspect_err(|error| self.record_failure(Operation::Write, error))
            }
            #[cfg(feature = "non-blocking")]
            Delivery::Worker(worker) => worker
                .send(text)
                .inspect_err(|error| self.record_failure(Operation::Enqueue, error)),
        }
    }

    #[cold]
    fn record_failure(&self, operation: Operation, error: &io::Error) {
        let counter =
            if operation == Operation::Enqueue && error.kind() == io::ErrorKind::WouldBlock {
                &self.dropped
            } else {
                &self.failures
            };
        counter.fetch_add(1, Ordering::Relaxed);
        self.diagnostics.io(operation, error);
    }

    pub(crate) fn flush(&self) -> io::Result<()> {
        match &self.delivery {
            Delivery::Sync(writer) => sync_io(writer, Writer::flush)
                .inspect_err(|error| self.record_failure(Operation::Flush, error)),
            #[cfg(feature = "non-blocking")]
            Delivery::Worker(worker) => worker.flush(),
        }
    }

    #[cfg(feature = "non-blocking")]
    pub(crate) fn close(&self) {
        if let Delivery::Worker(worker) = &self.delivery {
            worker.close();
        }
    }

    #[cfg(feature = "non-blocking")]
    pub(crate) fn shutdown(&self) -> io::Result<()> {
        match &self.delivery {
            Delivery::Sync(_) => self.flush(),
            Delivery::Worker(worker) => worker.shutdown(),
        }
    }
}

struct SyncWriter {
    writer: Writer,
    quarantined: bool,
}

fn sync_io(
    writer: &Mutex<SyncWriter>,
    run: impl FnOnce(&mut Writer) -> io::Result<()>,
) -> io::Result<()> {
    let quarantined = || io::Error::other("writer quarantined after panic");
    let mut state = writer.lock().map_err(|_| quarantined())?;
    if state.quarantined {
        return Err(quarantined());
    }
    catch(|| run(&mut state.writer)).unwrap_or_else(|()| {
        state.quarantined = true;
        Err(io::Error::other("writer panicked"))
    })
}

use crate::output::catch;
use std::{
    fmt::{self, Write},
    io,
    sync::{Arc, Mutex},
};

/// The operation that generated a logging diagnostic.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Operation {
    /// Formatting a record.
    Format,
    /// Writing a record to a sink.
    Write,
    /// Submitting a record to a worker queue.
    Enqueue,
    /// Flushing a sink.
    Flush,
    /// Finishing a worker and flushing its sink.
    Shutdown,
    /// Capturing upstream event or span fields.
    Adapter,
}

/// A retained failure or intentional queue drop.
#[derive(Clone, Debug)]
pub struct Diagnostic {
    destination: Option<usize>,
    operation: Operation,
    background: bool,
    kind: io::ErrorKind,
    detail: String,
}

impl Diagnostic {
    /// Zero-based destination index, or `None` for an adapter failure.
    #[must_use]
    pub const fn destination(&self) -> Option<usize> {
        self.destination
    }

    /// The operation that failed.
    #[must_use]
    pub const fn operation(&self) -> Operation {
        self.operation
    }

    /// Whether this concerns a destination backed by a worker.
    #[must_use]
    pub const fn background(&self) -> bool {
        self.background
    }

    /// The underlying I/O error category, or `Other` for adapter failures.
    #[must_use]
    pub const fn kind(&self) -> io::ErrorKind {
        self.kind
    }

    /// Whether the configured lossy queue rejected a record because it was full.
    #[must_use]
    pub fn is_drop(&self) -> bool {
        self.operation == Operation::Enqueue && self.kind == io::ErrorKind::WouldBlock
    }

    /// A bounded copy of the error message, up to 512 UTF-8 bytes.
    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

#[derive(Clone, Default)]
pub(crate) struct Retained(Option<Arc<Slot>>);

struct Slot {
    index: Option<usize>,
    background: bool,
    // A burst of deliberate drops should never mask an operational failure.
    entries: Mutex<[Option<Diagnostic>; 2]>,
}

impl Retained {
    pub(crate) fn new(enabled: bool, index: Option<usize>, background: bool) -> Self {
        Self(enabled.then(|| {
            Arc::new(Slot {
                index,
                background,
                entries: Mutex::default(),
            })
        }))
    }

    pub(crate) fn io(&self, operation: Operation, error: &io::Error) {
        self.record(operation, error.kind(), format_args!("{error}"));
    }

    pub(crate) fn record(
        &self,
        operation: Operation,
        kind: io::ErrorKind,
        detail: fmt::Arguments<'_>,
    ) {
        let Some(slot) = &self.0 else {
            return;
        };

        // An io::Error can hold user code. Format it outside internal locks
        // and contain a panic or a pathological amount of output.
        let mut bounded = BoundedText(String::new());
        if catch(|| bounded.write_fmt(detail)).is_err() {
            bounded.0 = "error message formatting panicked".into();
        }
        let diagnostic = Diagnostic {
            destination: slot.index,
            operation,
            background: slot.background,
            kind,
            detail: bounded.0,
        };
        let entry = usize::from(diagnostic.is_drop());
        slot.entries.lock().unwrap()[entry] = Some(diagnostic);
    }

    pub(crate) fn snapshot(&self, out: &mut Vec<Diagnostic>) {
        if let Some(slot) = &self.0 {
            out.extend(slot.entries.lock().unwrap().iter().flatten().cloned());
        }
    }
}

struct BoundedText(String);

impl Write for BoundedText {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let remaining = 512 - self.0.len();
        if text.len() <= remaining {
            self.0.push_str(text);
            Ok(())
        } else {
            let mut end = remaining;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            self.0.push_str(&text[..end]);
            Err(fmt::Error)
        }
    }
}

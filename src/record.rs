use crate::Level;
use std::{
    fmt, thread,
    time::{Duration, SystemTime},
};

/// Severity, routing target and optional source location.
#[derive(Clone, Copy, Debug)]
pub struct Metadata<'a> {
    level: Level,
    target: &'a str,
    module: Option<&'a str>,
    file: Option<&'a str>,
    line: Option<u32>,
}

impl<'a> Metadata<'a> {
    /// Creates metadata with no source location.
    #[must_use]
    pub const fn new(level: Level, target: &'a str) -> Self {
        Self {
            level,
            target,
            module: None,
            file: None,
            line: None,
        }
    }

    /// Attaches source information.
    #[must_use]
    pub const fn with_source(
        mut self,
        module: Option<&'a str>,
        file: Option<&'a str>,
        line: Option<u32>,
    ) -> Self {
        self.module = module;
        self.file = file;
        self.line = line;
        self
    }

    /// Severity.
    #[must_use]
    pub const fn level(self) -> Level {
        self.level
    }
    /// Routing target.
    #[must_use]
    pub const fn target(self) -> &'a str {
        self.target
    }
    /// Source module, if provided.
    #[must_use]
    pub const fn module(self) -> Option<&'a str> {
        self.module
    }
    /// Source file, if provided.
    #[must_use]
    pub const fn file(self) -> Option<&'a str> {
        self.file
    }
    /// Source line, if provided.
    #[must_use]
    pub const fn line(self) -> Option<u32> {
        self.line
    }
}

/// A typed, borrowed field value. Integers retain their full width. An `f32`
/// is widened to `f64`. Non-finite floats display as Rust text or JSON null.
/// An optional value becomes null when absent. References to primitives are
/// copied, and borrowed strings stay borrowed.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub enum Value<'a> {
    /// A missing value.
    Null,
    /// A boolean.
    Bool(bool),
    /// A signed integer.
    Signed(i128),
    /// An unsigned integer.
    Unsigned(u128),
    /// A floating-point number.
    Float(f64),
    /// UTF-8 text.
    Str(&'a str),
    /// A Unicode scalar value.
    Char(char),
    /// Deferred formatting through [`fmt::Display`].
    Display(&'a dyn fmt::Display),
    /// Deferred formatting through [`fmt::Debug`].
    Debug(&'a dyn fmt::Debug),
}

impl<'a> Value<'a> {
    /// Defers `Display` formatting until a destination formats the record.
    #[must_use]
    pub const fn display(value: &'a dyn fmt::Display) -> Self {
        Self::Display(value)
    }
    /// Defers `Debug` formatting until a destination formats the record.
    #[must_use]
    pub const fn debug(value: &'a dyn fmt::Debug) -> Self {
        Self::Debug(value)
    }
}

macro_rules! numeric_values {
    ($variant:ident, $to:ty; $($from:ty),+) => {
        $(impl From<$from> for Value<'_> {
            fn from(value: $from) -> Self { Self::$variant(value as $to) }
        }
        impl From<&$from> for Value<'_> {
            fn from(value: &$from) -> Self { (*value).into() }
        })+
    };
}
numeric_values!(Signed, i128; i8, i16, i32, i64, i128, isize);
numeric_values!(Unsigned, u128; u8, u16, u32, u64, u128, usize);
numeric_values!(Float, f64; f32, f64);

impl From<bool> for Value<'_> {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}
impl From<char> for Value<'_> {
    fn from(value: char) -> Self {
        Self::Char(value)
    }
}
impl From<&bool> for Value<'_> {
    fn from(value: &bool) -> Self {
        Self::Bool(*value)
    }
}

impl From<&char> for Value<'_> {
    fn from(value: &char) -> Self {
        Self::Char(*value)
    }
}

impl<'a, T: Into<Value<'a>>> From<Option<T>> for Value<'a> {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Null, Into::into)
    }
}

impl<'a> From<&'a str> for Value<'a> {
    fn from(value: &'a str) -> Self {
        Self::Str(value)
    }
}
impl<'a> From<&'a String> for Value<'a> {
    fn from(value: &'a String) -> Self {
        Self::Str(value)
    }
}

impl fmt::Display for Value<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => out.write_str("null"),
            Self::Bool(v) => fmt::Display::fmt(v, out),
            Self::Signed(v) => fmt::Display::fmt(v, out),
            Self::Unsigned(v) => fmt::Display::fmt(v, out),
            Self::Float(v) => fmt::Display::fmt(v, out),
            Self::Str(v) => fmt::Display::fmt(v, out),
            Self::Char(v) => fmt::Display::fmt(v, out),
            Self::Display(v) => fmt::Display::fmt(v, out),
            Self::Debug(v) => fmt::Debug::fmt(v, out),
        }
    }
}

impl fmt::Debug for Value<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Str(v) => fmt::Debug::fmt(v, out),
            Self::Char(v) => fmt::Debug::fmt(v, out),
            _ => fmt::Display::fmt(self, out),
        }
    }
}

/// A field borrows its key and any textual or deferred value. Duplicate keys
/// and insertion order are preserved. There are no reserved field names.
#[derive(Clone, Copy, Debug)]
pub struct Field<'a> {
    key: &'a str,
    value: Value<'a>,
}

impl<'a> Field<'a> {
    /// Creates a key-value field.
    #[must_use]
    pub fn new(key: &'a str, value: impl Into<Value<'a>>) -> Self {
        Self {
            key,
            value: value.into(),
        }
    }

    /// Field key.
    #[must_use]
    pub const fn key(self) -> &'a str {
        self.key
    }

    /// Field value.
    #[must_use]
    pub const fn value(self) -> Value<'a> {
        self.value
    }
}

/// A named enclosing span and its own structured fields.
#[derive(Clone, Copy, Debug)]
pub struct SpanContext<'a> {
    name: &'a str,
    fields: &'a [Field<'a>],
}

impl<'a> SpanContext<'a> {
    /// Creates span context for use with [`Record::with_spans`].
    #[must_use]
    pub const fn new(name: &'a str, fields: &'a [Field<'a>]) -> Self {
        Self { name, fields }
    }

    /// The span's name.
    #[must_use]
    pub const fn name(self) -> &'a str {
        self.name
    }

    /// The span's attributes, separate from other spans and the record.
    #[must_use]
    pub const fn fields(self) -> &'a [Field<'a>] {
        self.fields
    }
}

/// A log record that borrows metadata, message arguments and fields for the
/// duration of the logging call. Field values retain their types until
/// formatting. The timestamp, thread identifier and thread name describe the
/// producer, including when delivery runs on a background worker.
#[derive(Debug)]
pub struct Record<'a> {
    metadata: Metadata<'a>,
    message: fmt::Arguments<'a>,
    fields: &'a [Field<'a>],
    spans: &'a [SpanContext<'a>],
    elapsed: Option<Duration>,
    timestamp: SystemTime,
    thread: thread::Thread,
}

impl<'a> Record<'a> {
    /// Captures the current wall clock and originating thread.
    #[must_use]
    pub fn new(
        metadata: Metadata<'a>,
        message: fmt::Arguments<'a>,
        fields: &'a [Field<'a>],
    ) -> Self {
        Self {
            metadata,
            message,
            fields,
            spans: &[],
            elapsed: None,
            timestamp: SystemTime::now(),
            thread: thread::current(),
        }
    }
    /// Replaces the wall-clock timestamp.
    #[must_use]
    pub const fn with_timestamp(mut self, timestamp: SystemTime) -> Self {
        self.timestamp = timestamp;
        self
    }
    /// Attaches enclosing span context in root-to-leaf order.
    #[must_use]
    pub const fn with_spans(mut self, spans: &'a [SpanContext<'a>]) -> Self {
        self.spans = spans;
        self
    }

    /// Enclosing spans in root-to-leaf order.
    #[must_use]
    pub const fn spans(&self) -> &'a [SpanContext<'a>] {
        self.spans
    }

    /// Duration measured by Rustlog's scope timer, when present.
    #[must_use]
    pub const fn elapsed(&self) -> Option<Duration> {
        self.elapsed
    }

    pub(crate) const fn with_elapsed(mut self, elapsed: Duration) -> Self {
        self.elapsed = Some(elapsed);
        self
    }

    /// Severity, routing target and source.
    #[must_use]
    pub const fn metadata(&self) -> Metadata<'a> {
        self.metadata
    }
    /// Deferred message formatting.
    #[must_use]
    pub const fn message(&self) -> fmt::Arguments<'a> {
        self.message
    }
    /// Fields in input order, including duplicates.
    #[must_use]
    pub const fn fields(&self) -> &'a [Field<'a>] {
        self.fields
    }
    /// Originating wall-clock time.
    #[must_use]
    pub const fn timestamp(&self) -> SystemTime {
        self.timestamp
    }
    /// Originating thread identifier.
    #[must_use]
    pub fn thread_id(&self) -> thread::ThreadId {
        self.thread.id()
    }
    /// Originating thread name, if set.
    #[must_use]
    pub fn thread_name(&self) -> Option<&str> {
        self.thread.name()
    }
}

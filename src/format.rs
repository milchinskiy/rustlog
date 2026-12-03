use crate::{Field, Level, Record, Value, timestamp};
use std::fmt::{self, Write};

/// Presentation for an output timestamp.
///
/// The built-in formatters emit `timestamp-unavailable` when the date at
/// the selected offset falls outside RFC 3339's four-digit year range.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum Timestamp {
    /// Omit the timestamp.
    Off,
    /// RFC 3339 UTC with millisecond precision.
    #[default]
    Utc,
    /// RFC 3339 at an explicitly supplied offset.
    Fixed(UtcOffset),
    /// System-local offset at the record time. Uses `+00:00` if lookup fails
    /// or the local offset has subminute precision.
    #[cfg(feature = "localtime")]
    Local,
}

/// A fixed RFC 3339 offset in whole minutes east of UTC.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UtcOffset(i16);

impl UtcOffset {
    /// Constructs an offset in the range −23:59 through +23:59.
    #[must_use]
    pub const fn from_minutes(minutes: i16) -> Option<Self> {
        if minutes > -1440 && minutes < 1440 {
            Some(Self(minutes))
        } else {
            None
        }
    }

    /// Minutes east of UTC.
    #[must_use]
    pub const fn minutes(self) -> i16 {
        self.0
    }
}

/// ANSI color policy, resolved once per destination at construction.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ColorMode {
    /// Use color on terminals unless a nonempty `NO_COLOR` or `TERM=dumb` is
    /// set. Standard streams use Rust's platform terminal detection and
    /// color requires a terminal that interprets ANSI escape sequences.
    #[default]
    Auto,
    /// Use color regardless of terminal detection and environment.
    Always,
    /// Never use color.
    Never,
}

impl ColorMode {
    pub(crate) fn resolve(self, terminal: bool) -> bool {
        self.resolve_with(
            terminal,
            || std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()),
            || std::env::var_os("TERM").is_some_and(|value| value == "dumb"),
        )
    }

    fn resolve_with(
        self,
        terminal: bool,
        no_color: impl FnOnce() -> bool,
        dumb: impl FnOnce() -> bool,
    ) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::Auto => terminal && !no_color() && !dumb(),
        }
    }
}

/// Per-destination presentation context.
#[derive(Clone, Copy, Debug, Default)]
pub struct FormatContext {
    ansi: bool,
}

impl FormatContext {
    /// Creates a context with a resolved ANSI policy.
    #[must_use]
    pub const fn new(ansi: bool) -> Self {
        Self { ansi }
    }

    /// Whether ANSI color is enabled for the destination.
    #[must_use]
    pub const fn ansi(self) -> bool {
        self.ansi
    }
}

/// A record formatter. Implementations may run concurrently and be called
/// once per matching destination for the same record. Manage side effects
/// accordingly. Rustlog holds neither configuration nor writer locks while
/// formatting. Write UTF-8 into the supplied buffer and leave the terminating
/// newline to Rustlog.
/// Custom implementations are responsible for escaping untrusted content.
///
/// A formatting error or unwinding panic discards the destination's buffer.
/// The formatter remains available for subsequent calls. Rust's panic hook
/// and abort behavior still apply.
pub trait Formatter: Send + Sync {
    /// Formats a record for one destination.
    ///
    /// # Errors
    ///
    /// Returns `fmt::Error` if the output buffer rejects input or formatting fails.
    fn format(
        &self,
        record: &Record<'_>,
        context: FormatContext,
        out: &mut dyn Write,
    ) -> fmt::Result;
}

/// Configurable single-line text formatter.
///
/// The default shows UTC time, severity, target, message and fields.
/// Line breaks, controls and bidirectional formatting controls are escaped.
/// Fields retain input order and duplicate keys. Strings, characters, and
/// deferred display or debug output are quoted.
#[derive(Clone, Copy, Debug)]
#[must_use]
pub struct TextFormatter {
    timestamp: Timestamp,
    level: bool,
    target: bool,
    module: bool,
    location: bool,
    thread_id: bool,
    thread_name: bool,
    fields: bool,
}

impl Default for TextFormatter {
    fn default() -> Self {
        Self {
            timestamp: Timestamp::Utc,
            level: true,
            target: true,
            module: false,
            location: false,
            thread_id: false,
            thread_name: false,
            fields: true,
        }
    }
}

macro_rules! presentation_options {
    ($($name:ident: $ty:ty => $doc:literal),+ $(,)?) => {
        $(#[doc = $doc]
        pub const fn $name(mut self, value: $ty) -> Self {
            self.$name = value;
            self
        })+
    };
}

impl TextFormatter {
    presentation_options!(
        timestamp: Timestamp => "Selects the timestamp style.",
        level: bool => "Controls severity display.",
        target: bool => "Controls routing-target display.",
        module: bool => "Controls source-module display.",
        location: bool => "Controls source-file and line display.",
        thread_id: bool => "Controls thread identifier display.",
        thread_name: bool => "Controls thread name display.",
        fields: bool => "Controls structured field display.",
    );
}

impl Formatter for TextFormatter {
    fn format(
        &self,
        record: &Record<'_>,
        context: FormatContext,
        out: &mut dyn Write,
    ) -> fmt::Result {
        let metadata = record.metadata();
        if self.timestamp != Timestamp::Off {
            timestamp::write(out, record.timestamp(), self.timestamp)?;
            out.write_char(' ')?;
        }
        if self.level {
            if context.ansi() {
                let color = match metadata.level() {
                    Level::Trace => 90,
                    Level::Debug => 36,
                    Level::Info => 32,
                    Level::Warn => 33,
                    Level::Error => 31,
                };
                write!(out, "\x1b[{color}m{}\x1b[0m ", metadata.level())?;
            } else {
                write!(out, "{} ", metadata.level())?;
            }
        }
        if self.target {
            write!(Escape::text(out), "[{}] ", metadata.target())?;
        }
        if let Some(module) = metadata.module().filter(|_| self.module) {
            write!(Escape::text(out), "<{module}> ")?;
        }
        if self.location {
            if let Some(file) = metadata.file() {
                write!(Escape::text(out), "{file}")?;
                if let Some(line) = metadata.line() {
                    write!(out, ":{line}")?;
                }
                out.write_char(' ')?;
            } else if let Some(line) = metadata.line() {
                write!(out, "line={line} ")?;
            }
        }
        if self.thread_id {
            write!(out, "{:?} ", record.thread_id())?;
        }
        if let Some(name) = record.thread_name().filter(|_| self.thread_name) {
            out.write_str("thread=")?;
            quoted(out, format_args!("{name}"), EscapeStyle::Quoted)?;
            out.write_char(' ')?;
        }
        Escape::text(out).write_fmt(record.message())?;
        if let Some(elapsed) = record.elapsed() {
            let nanos = elapsed.as_nanos();
            let (unit, scale) = match nanos {
                0..1_000 => ("ns", 1),
                1_000..1_000_000 => ("µs", 1_000),
                1_000_000..1_000_000_000 => ("ms", 1_000_000),
                _ => ("s", 1_000_000_000),
            };
            if scale == 1 {
                write!(out, " took {nanos} {unit}")?;
            } else {
                write!(
                    out,
                    " took {}.{:03} {unit}",
                    nanos / scale,
                    nanos % scale * 1000 / scale
                )?;
            }
        }
        if self.fields {
            if !record.spans().is_empty() {
                out.write_str(" spans=[")?;
                for (index, span) in record.spans().iter().enumerate() {
                    if index > 0 {
                        out.write_str(", ")?;
                    }
                    quoted(out, format_args!("{}", span.name()), EscapeStyle::Quoted)?;
                    if !span.fields().is_empty() {
                        out.write_char('{')?;
                        for (index, field) in span.fields().iter().enumerate() {
                            if index > 0 {
                                out.write_char(' ')?;
                            }
                            text_field(out, *field)?;
                        }
                        out.write_char('}')?;
                    }
                }
                out.write_char(']')?;
            }
            for field in record.fields() {
                out.write_char(' ')?;
                text_field(out, *field)?;
            }
        }
        Ok(())
    }
}

fn text_field(out: &mut dyn Write, field: Field<'_>) -> fmt::Result {
    if !field.key().is_empty()
        && field
            .key()
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        out.write_str(field.key())?;
    } else {
        quoted(out, format_args!("{}", field.key()), EscapeStyle::Quoted)?;
    }
    out.write_char('=')?;
    match field.value() {
        value @ (Value::Str(_) | Value::Char(_) | Value::Display(_) | Value::Debug(_)) => {
            quoted(out, format_args!("{value}"), EscapeStyle::Quoted)
        }
        value => write!(out, "{value}"),
    }
}

#[derive(Clone, Copy)]
enum EscapeStyle {
    Text,
    Quoted,
    #[cfg(feature = "json")]
    Json,
}

struct Escape<'a> {
    out: &'a mut dyn Write,
    style: EscapeStyle,
}

impl<'a> Escape<'a> {
    fn text(out: &'a mut dyn Write) -> Self {
        Self {
            out,
            style: EscapeStyle::Text,
        }
    }
}

impl Write for Escape<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let mut start = 0;
        for (index, ch) in text.char_indices() {
            let short = match ch {
                '\\' => Some("\\\\"),
                '"' if !matches!(self.style, EscapeStyle::Text) => Some("\\\""),
                '\r' => Some("\\r"),
                '\n' => Some("\\n"),
                '\t' => Some("\\t"),
                _ => None,
            };
            let control = ch.is_control()
                || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
            if short.is_none() && !control {
                continue;
            }
            self.out.write_str(&text[start..index])?;
            if let Some(short) = short {
                self.out.write_str(short)?;
            } else {
                match self.style {
                    EscapeStyle::Text | EscapeStyle::Quoted => {
                        write!(self.out, "\\u{{{:x}}}", u32::from(ch))?
                    }
                    #[cfg(feature = "json")]
                    EscapeStyle::Json => write!(self.out, "\\u{:04x}", u32::from(ch))?,
                }
            }
            start = index + ch.len_utf8();
        }
        self.out.write_str(&text[start..])
    }
}

fn quoted(out: &mut dyn Write, args: fmt::Arguments<'_>, style: EscapeStyle) -> fmt::Result {
    out.write_char('"')?;
    Escape { out, style }.write_fmt(args)?;
    out.write_char('"')
}

/// Emits one JSON object per record. The envelope always includes `level`,
/// `target`, `message`, `thread_id` and `fields`. It includes `timestamp`
/// unless disabled and includes `module`, `file`, `line` and `thread_name`
/// when available. The logger terminates each object with a newline.
///
/// `fields` is an object with the last value for each key, independent of
/// envelope metadata. When present, `spans` is a root-to-leaf array of
/// objects with `name` and `fields`, each with its own key namespace.
/// Non-finite floats become null. Integers use their full decimal precision.
#[cfg(feature = "json")]
#[derive(Clone, Copy, Debug, Default)]
#[must_use]
pub struct JsonFormatter {
    timestamp: Timestamp,
}

#[cfg(feature = "json")]
impl JsonFormatter {
    presentation_options!(timestamp: Timestamp => "Selects the timestamp style.");
}

#[cfg(feature = "json")]
impl Formatter for JsonFormatter {
    fn format(&self, record: &Record<'_>, _: FormatContext, out: &mut dyn Write) -> fmt::Result {
        let meta = record.metadata();
        write!(out, "{{\"level\":\"{}\",\"target\":", meta.level())?;
        quoted(out, format_args!("{}", meta.target()), EscapeStyle::Json)?;
        out.write_str(",\"message\":")?;
        quoted(out, record.message(), EscapeStyle::Json)?;
        if self.timestamp != Timestamp::Off {
            out.write_str(",\"timestamp\":\"")?;
            timestamp::write(out, record.timestamp(), self.timestamp)?;
            out.write_char('"')?;
        }
        for (key, value) in [
            ("module", meta.module()),
            ("file", meta.file()),
            ("thread_name", record.thread_name()),
        ] {
            if let Some(value) = value {
                write!(out, ",\"{key}\":")?;
                quoted(out, format_args!("{value}"), EscapeStyle::Json)?;
            }
        }
        if let Some(line) = meta.line() {
            write!(out, ",\"line\":{line}")?;
        }
        out.write_str(",\"thread_id\":")?;
        quoted(
            out,
            format_args!("{:?}", record.thread_id()),
            EscapeStyle::Json,
        )?;
        out.write_str(",\"fields\":")?;
        json_fields(out, record.fields())?;
        if !record.spans().is_empty() {
            out.write_str(",\"spans\":[")?;
            for (index, span) in record.spans().iter().enumerate() {
                if index > 0 {
                    out.write_char(',')?;
                }
                out.write_str("{\"name\":")?;
                quoted(out, format_args!("{}", span.name()), EscapeStyle::Json)?;
                out.write_str(",\"fields\":")?;
                json_fields(out, span.fields())?;
                out.write_char('}')?;
            }
            out.write_char(']')?;
        }
        out.write_char('}')
    }
}

#[cfg(feature = "json")]
fn json_fields(out: &mut dyn Write, fields: &[Field<'_>]) -> fmt::Result {
    out.write_char('{')?;
    let mut unique = std::collections::BTreeMap::new();
    for field in fields {
        unique.insert(field.key(), field.value());
    }
    for (index, (key, value)) in unique.into_iter().enumerate() {
        if index > 0 {
            out.write_char(',')?;
        }
        quoted(out, format_args!("{key}"), EscapeStyle::Json)?;
        out.write_char(':')?;
        match value {
            Value::Float(float) if float.is_finite() => write!(out, "{float:?}")?,
            Value::Float(_) => out.write_str("null")?,
            Value::Str(_) | Value::Char(_) | Value::Display(_) | Value::Debug(_) => {
                quoted(out, format_args!("{value}"), EscapeStyle::Json)?;
            }
            value => write!(out, "{value}")?,
        }
    }
    out.write_char('}')
}

/// Text formatting with a systemd journal stream priority prefix and color off.
///
/// Use with journal stream output and `SyslogLevelPrefix=yes` so systemd
/// consumes the prefix. The journal can impose its own stream line limit.
/// See [systemd stream options](https://github.com/systemd/systemd/blob/main/man/systemd.exec.xml).
#[cfg(feature = "systemd")]
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemdFormatter(TextFormatter);

#[cfg(feature = "systemd")]
impl SystemdFormatter {
    /// Wraps a text formatter for journal stream output.
    #[must_use]
    pub const fn new(text: TextFormatter) -> Self {
        Self(text)
    }
}

#[cfg(feature = "systemd")]
impl Formatter for SystemdFormatter {
    fn format(&self, record: &Record<'_>, _: FormatContext, out: &mut dyn Write) -> fmt::Result {
        let prefix = match record.metadata().level() {
            Level::Error => "<3>",
            Level::Warn => "<4>",
            Level::Info => "<6>",
            Level::Debug | Level::Trace => "<7>",
        };
        out.write_str(prefix)?;
        self.0.format(record, FormatContext::default(), out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_color_respects_terminal_and_environment() {
        for (tty, no_color, dumb, expected) in [
            (true, false, false, true),
            (false, false, false, false),
            (true, true, false, false),
            (true, false, true, false),
        ] {
            assert_eq!(
                ColorMode::Auto.resolve_with(tty, || no_color, || dumb),
                expected
            );
        }
        assert!(ColorMode::Always.resolve_with(false, || true, || true));
        assert!(!ColorMode::Never.resolve_with(true, || false, || false));
    }
}

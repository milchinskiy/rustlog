//! Adapters admit events using upstream metadata before visiting fields, so
//! rejected events avoid field conversion and keep the same routing semantics
//! as native records.

use crate::{Field, Level, Logger, Metadata, Value, output::catch};
use std::fmt;
#[cfg(feature = "tracing")]
use {
    crate::{Record, SpanContext},
    std::sync::Arc,
};

fn capture<T>(logger: &Logger, visit: impl FnOnce() -> T) -> Option<T> {
    let _entry = logger.enter().ok()?;
    catch(visit)
        .map_err(|()| logger.adapter_failed(format_args!("upstream field capture panicked")))
        .ok()
}

#[cfg(feature = "log")]
enum Captured<'a> {
    Typed(Value<'a>),
    Text(String),
}

#[cfg(feature = "log")]
impl Captured<'_> {
    fn value(&self) -> Value<'_> {
        match self {
            Self::Typed(value) => *value,
            Self::Text(text) => Value::Str(text),
        }
    }
}

/// An explicit adapter from the `log` facade into a Rustlog handle.
///
/// The `log` feature enables the facade's `std` and `kv` features. Records
/// use the facade's target, and Rustlog filters before visiting key-value
/// fields. The facade controls upstream filtering and argument evaluation.
#[cfg(feature = "log")]
#[derive(Clone, Debug)]
pub struct LogAdapter(Logger);

#[cfg(feature = "log")]
impl LogAdapter {
    /// Creates an adapter. Call `install` to register it globally.
    #[must_use]
    pub const fn new(logger: Logger) -> Self {
        Self(logger)
    }

    /// Registers this adapter with the facade and sets its ceiling to TRACE.
    /// The ceiling allows runtime Rustlog filters to become more permissive.
    /// Install before starting producers because registration and the ceiling
    /// update are separate operations. Any facade ceiling set later also
    /// applies upstream.
    ///
    /// # Errors
    ///
    /// Fails if the facade already has a global logger. Leaves its max level
    /// unchanged in that case.
    pub fn install(self) -> Result<(), log::SetLoggerError> {
        log::set_boxed_logger(Box::new(self))?;
        log::set_max_level(log::LevelFilter::Trace);
        Ok(())
    }
}

#[cfg(feature = "log")]
fn log_level(level: log::Level) -> Level {
    match level {
        log::Level::Trace => Level::Trace,
        log::Level::Debug => Level::Debug,
        log::Level::Info => Level::Info,
        log::Level::Warn => Level::Warn,
        log::Level::Error => Level::Error,
    }
}

#[cfg(feature = "log")]
impl log::Log for LogAdapter {
    fn enabled(&self, meta: &log::Metadata<'_>) -> bool {
        self.0.enabled(log_level(meta.level()), meta.target())
    }

    fn log(&self, record: &log::Record<'_>) {
        let metadata = Metadata::new(log_level(record.level()), record.target()).with_source(
            record.module_path(),
            record.file(),
            record.line(),
        );
        let Some(admission) = self.0.__prepare(metadata) else {
            return;
        };
        let Some(values) = capture(&self.0, || {
            let mut values = LogFields::default();
            if let Err(error) = record.key_values().visit(&mut values) {
                self.0.adapter_failed(format_args!("{error}"));
                return None;
            }
            Some(values)
        })
        .flatten() else {
            return;
        };
        let fields: Vec<_> = values
            .0
            .iter()
            .map(|(key, value)| Field::new(key.as_str(), value.value()))
            .collect();
        let _ = admission.submit(*record.args(), &fields);
    }

    fn flush(&self) {
        let _ = self.0.flush();
    }
}

#[cfg(feature = "log")]
#[derive(Default)]
struct LogFields<'a>(Vec<(log::kv::Key<'a>, Captured<'a>)>);

#[cfg(feature = "log")]
impl<'a> log::kv::VisitSource<'a> for LogFields<'a> {
    fn visit_pair(
        &mut self,
        key: log::kv::Key<'a>,
        value: log::kv::Value<'a>,
    ) -> Result<(), log::kv::Error> {
        let mut captured = Captured::Typed(Value::Null);
        value.visit(&mut captured)?;
        self.0.push((key, captured));
        Ok(())
    }
}

#[cfg(feature = "log")]
macro_rules! log_primitives {
    ($($visit:ident: $ty:ty),+ $(,)?) => {
        $(fn $visit(&mut self, value: $ty) -> Result<(), log::kv::Error> {
            *self = Self::Typed(value.into());
            Ok(())
        })+
    };
}

#[cfg(feature = "log")]
impl<'a> log::kv::VisitValue<'a> for Captured<'a> {
    fn visit_any(&mut self, value: log::kv::Value<'_>) -> Result<(), log::kv::Error> {
        let mut text = String::new();
        use fmt::Write as _;
        write!(text, "{value}").map_err(|_| log::kv::Error::msg("field formatting failed"))?;
        *self = Self::Text(text);
        Ok(())
    }

    fn visit_null(&mut self) -> Result<(), log::kv::Error> {
        *self = Self::Typed(Value::Null);
        Ok(())
    }

    fn visit_str(&mut self, value: &str) -> Result<(), log::kv::Error> {
        *self = Self::Text(value.into());
        Ok(())
    }

    log_primitives!(
        visit_borrowed_str: &'a str, visit_char: char, visit_bool: bool,
        visit_u64: u64, visit_u128: u128, visit_i64: i64, visit_i128: i128, visit_f64: f64,
    );
}

/// A composable tracing layer that forwards events into Rustlog.
///
/// Other layers retain their filtering behavior. Rustlog filters before
/// visiting fields, using the upstream target. The `message` field is used
/// as the record message and the remaining event fields are structured fields.
/// Upstream subscribers control argument evaluation and callsite interest.
/// The layer gates delivery in `on_event` so runtime Rustlog filters can
/// change independently. It emits events only.
/// Bridged `log` events are skipped by default.
#[cfg(feature = "tracing")]
#[derive(Clone, Debug)]
#[must_use]
pub struct TracingLayer {
    logger: Logger,
    bridged_log: bool,
    span_capture: Option<Arc<()>>,
}

#[cfg(feature = "tracing")]
impl TracingLayer {
    /// Creates an event layer. Attach it to a subscriber using
    /// `tracing_subscriber::prelude::SubscriberExt::with`.
    pub const fn new(logger: Logger) -> Self {
        Self {
            logger,
            bridged_log: false,
            span_capture: None,
        }
    }

    /// Accepts `tracing-log` bridge events with normalized source metadata.
    /// Enable when the application routes facade events through that bridge.
    pub const fn include_log_events(mut self, enabled: bool) -> Self {
        self.bridged_log = enabled;
        self
    }

    /// Captures enclosing span names and attributes in root-to-leaf order.
    ///
    /// The latest recorded value for a span field replaces its previous
    /// value. Each span and the event have separate field namespaces.
    /// Explicit event parents are honored, and contextual events use the
    /// current span. Explicit root events carry no span context.
    /// Capture is off by default. When enabled, attributes are captured even
    /// when current Rustlog filters would reject events from that span.
    pub fn span_context(mut self, enabled: bool) -> Self {
        self.span_capture = enabled.then(|| Arc::new(()));
        self
    }

    fn capture_fields(&self, visit: impl FnOnce(&mut TracingFields)) -> Option<TracingFields> {
        let values = capture(&self.logger, || {
            let mut values = TracingFields::default();
            visit(&mut values);
            values
        })?;
        if values.failed {
            self.logger
                .adapter_failed(format_args!("tracing field formatting failed"));
            None
        } else {
            Some(values)
        }
    }
}

#[cfg(feature = "tracing")]
impl<S> tracing_subscriber::Layer<S> for TracingLayer
where
    S: tracing::Subscriber + for<'lookup> tracing_subscriber::registry::LookupSpan<'lookup>,
{
    fn on_layer(&mut self, _subscriber: &mut S) {
        if self.span_capture.is_some() {
            self.span_capture = Some(Arc::new(()));
        }
    }

    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::Id,
        context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if let Some(owner) = &self.span_capture
            && let Some(span) = context.span(id)
        {
            let fields = self
                .capture_fields(|fields| attrs.record(fields))
                .unwrap_or_default();
            let mut extensions = span.extensions_mut();
            if extensions.get_mut::<SpanFields>().is_none() {
                extensions.insert(SpanFields::default());
            }
            extensions
                .get_mut::<SpanFields>()
                .unwrap()
                .0
                .push((Arc::clone(owner), Arc::new(fields.values)));
        }
    }

    fn on_record(
        &self,
        id: &tracing::Id,
        record: &tracing::span::Record<'_>,
        context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if let Some(owner) = &self.span_capture
            && let Some(span) = context.span(id)
            && let Some(update) = self.capture_fields(|fields| record.record(fields))
            && let Some(fields) = span.extensions_mut().get_mut::<SpanFields>()
            && let Some((_, stored)) = fields.0.iter_mut().find(|(key, _)| Arc::ptr_eq(key, owner))
        {
            let stored = Arc::make_mut(stored);
            for (key, value) in update.values {
                if let Some((_, old)) = stored.iter_mut().find(|(name, _)| *name == key) {
                    *old = value;
                } else {
                    stored.push((key, value));
                }
            }
        }
    }

    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        use tracing_log::NormalizeEvent as _;
        let normalized = if event.is_log() {
            if !self.bridged_log {
                return;
            }
            event.normalized_metadata()
        } else {
            None
        };
        let upstream = normalized.as_ref().unwrap_or_else(|| event.metadata());
        let level = match *upstream.level() {
            tracing::Level::TRACE => Level::Trace,
            tracing::Level::DEBUG => Level::Debug,
            tracing::Level::INFO => Level::Info,
            tracing::Level::WARN => Level::Warn,
            tracing::Level::ERROR => Level::Error,
        };
        let metadata = Metadata::new(level, upstream.target()).with_source(
            upstream.module_path(),
            upstream.file(),
            upstream.line(),
        );
        let Some(admission) = self.logger.__prepare(metadata) else {
            return;
        };
        let Some(values) = self.capture_fields(|fields| event.record(fields)) else {
            return;
        };
        let mut message = Value::Str("");
        let fields: Vec<_> = values
            .values
            .iter()
            .filter_map(|(name, value)| match *name {
                "message" => {
                    message = value.value();
                    None
                }
                "log.target" | "log.module_path" | "log.file" | "log.line"
                    if normalized.is_some() =>
                {
                    None
                }
                name => Some(Field::new(name, value.value())),
            })
            .collect();

        let mut scope = Vec::new();
        if let Some(owner) = &self.span_capture
            && let Some(event_scope) = context.event_scope(event)
        {
            scope.extend(event_scope.from_root().map(|span| {
                let attrs = span
                    .extensions()
                    .get::<SpanFields>()
                    .and_then(|fields| fields.0.iter().find(|(key, _)| Arc::ptr_eq(key, owner)))
                    .map(|(_, attrs)| Arc::clone(attrs));
                (span.name(), attrs)
            }));
        }
        let attributes: Vec<Vec<_>> = scope
            .iter()
            .map(|(_, attrs)| {
                attrs
                    .iter()
                    .flat_map(|attrs| attrs.iter())
                    .map(|(name, value)| Field::new(name, value.value()))
                    .collect()
            })
            .collect();
        let spans: Vec<_> = scope
            .iter()
            .zip(&attributes)
            .map(|((name, _), fields)| SpanContext::new(name, fields))
            .collect();
        let _ = admission
            .emit(&Record::new(metadata, format_args!("{message}"), &fields).with_spans(&spans));
    }
}

// Extensions belong to the registry and expire with each span. Layer identity
// keeps separately configured Rustlog layers from overwriting each other's data.
#[cfg(feature = "tracing")]
#[derive(Default)]
struct SpanFields(Vec<(Arc<()>, Arc<Attributes>)>);

#[cfg(feature = "tracing")]
type Attributes = Vec<(&'static str, TracingValue)>;

#[cfg(feature = "tracing")]
#[derive(Default)]
struct TracingFields {
    values: Attributes,
    failed: bool,
}

#[cfg(feature = "tracing")]
#[derive(Clone)]
enum TracingValue {
    Bool(bool),
    Signed(i128),
    Unsigned(u128),
    Float(f64),
    Text(String),
}

#[cfg(feature = "tracing")]
impl TracingValue {
    fn value(&self) -> Value<'_> {
        match self {
            Self::Bool(value) => Value::Bool(*value),
            Self::Signed(value) => Value::Signed(*value),
            Self::Unsigned(value) => Value::Unsigned(*value),
            Self::Float(value) => Value::Float(*value),
            Self::Text(value) => Value::Str(value),
        }
    }
}

#[cfg(feature = "tracing")]
macro_rules! tracing_primitives {
    ($($record:ident: $ty:ty => $variant:ident),+ $(,)?) => {
        $(fn $record(&mut self, field: &tracing::field::Field, value: $ty) {
            self.values.push((field.name(), TracingValue::$variant(value.into())));
        })+
    };
}

#[cfg(feature = "tracing")]
impl tracing::field::Visit for TracingFields {
    fn record_debug(&mut self, key: &tracing::field::Field, value: &dyn fmt::Debug) {
        let mut text = String::new();
        use fmt::Write as _;
        if write!(text, "{value:?}").is_err() {
            self.failed = true;
        } else {
            self.values.push((key.name(), TracingValue::Text(text)));
        }
    }

    fn record_str(&mut self, key: &tracing::field::Field, value: &str) {
        self.values
            .push((key.name(), TracingValue::Text(value.into())));
    }

    tracing_primitives!(
        record_bool: bool => Bool, record_i64: i64 => Signed, record_i128: i128 => Signed,
        record_u64: u64 => Unsigned, record_u128: u128 => Unsigned, record_f64: f64 => Float,
    );
}

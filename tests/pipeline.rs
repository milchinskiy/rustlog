use rustlog::{
    ColorMode, Destination, Field, Filter, Formatter, Level, LevelFilter, LogError, Logger,
    Metadata, Record, TextFormatter, Timestamp, Value,
};
use std::{
    collections::HashSet,
    fmt,
    io::{self, Write},
    panic::{self, AssertUnwindSafe},
    sync::{Arc, Barrier, Mutex, mpsc},
    thread,
    time::Duration,
};

mod support;
use support::Buffer;

fn text() -> TextFormatter {
    TextFormatter::default().timestamp(Timestamp::Off)
}

fn destination(writer: impl Write + Send + 'static) -> Destination {
    Destination::writer(writer).formatter(text())
}

fn emit(logger: &Logger, message: &str) -> Result<(), LogError> {
    logger.log(
        Metadata::new(Level::Info, "test"),
        format_args!("{message}"),
        &[],
    )
}

#[test]
fn severity_and_target_precedence() {
    let filter: Filter = "debug,warn,net=debug,net::tls=trace,net=error,net::http=off"
        .parse()
        .unwrap();
    assert_eq!(filter.threshold("other"), LevelFilter::Warn);
    assert_eq!(filter.threshold("network"), LevelFilter::Error);
    assert_eq!(filter.threshold("NET"), LevelFilter::Warn);
    assert_eq!(filter.threshold("net::tls::keys"), LevelFilter::Trace);
    assert_eq!(filter.threshold("net::http"), LevelFilter::Off);
    for bad in [
        "bogus",
        "net=",
        "=info",
        "info,",
        ",info",
        "net = info = debug",
        "a b=error",
        "info/regex",
        "net[*]=info",
    ] {
        assert!(bad.parse::<Filter>().is_err(), "{bad}");
    }
    assert_eq!("  ".parse::<Filter>().unwrap(), Filter::default());
    assert_eq!(" TrAcE ".parse::<Level>().unwrap().to_string(), "TRACE");
    assert!("off".parse::<Level>().is_err());
    for level in [
        Level::Trace,
        Level::Debug,
        Level::Info,
        Level::Warn,
        Level::Error,
    ] {
        assert!(!LevelFilter::Off.allows(level));
        assert!(LevelFilter::Trace.allows(level));
        assert!(LevelFilter::from(level).allows(level));
    }
}

#[test]
fn routing_and_lazy_evaluation() {
    let a = Buffer::default();
    let b = Buffer::default();
    let logger = Logger::builder()
        .filter("warn,net=trace".parse::<Filter>().unwrap())
        .destination(destination(a.clone()).filter(LevelFilter::Debug))
        .destination(destination(b.clone()).filter(LevelFilter::Error))
        .build()
        .unwrap();
    let mut evaluated = 0;
    rustlog::trace!(logger: logger, target: "net", field = { evaluated += 1; 42 }, "{}", { evaluated += 1; 1 });
    rustlog::debug!(logger: logger, target: "other", "{}", { evaluated += 1; 1 });
    assert_eq!(evaluated, 0);
    rustlog::debug!(logger: logger, target: "net", "visible");
    rustlog::error!(logger: logger, target: "net", code = 500, "both");
    assert_eq!(a.text(), "DEBUG [net] visible\nERROR [net] both code=500\n");
    assert_eq!(b.text(), "ERROR [net] both code=500\n");
    assert!(!logger.set_destination_filter(2, LevelFilter::Off));
    assert!(logger.set_destination_filter(0, LevelFilter::Trace));
    assert!(logger.enabled(Level::Trace, "net"));
    rustlog::trace!(logger: logger, target: "net", "trace in all profiles");
    assert!(a.text().contains("TRACE [net] trace in all profiles"));
    assert!(!b.text().contains("trace"));
    logger.set_filter(LevelFilter::Off);
    assert!(!logger.enabled(Level::Error, "net"));
}

#[test]
fn native_macro_handles_borrowed_targets_and_display_values() {
    let a = Buffer::default();
    let logger = Logger::builder()
        .destination(destination(a.clone()))
        .build()
        .unwrap();
    let source = String::from("東京");
    let target = String::from("worker");
    let values = vec![1, 2];
    rustlog::info!(logger: &logger, target: target, city = &source, items = Value::debug(&values), "{}", source);
    rustlog::info!(logger: logger, target: format!("{target}::next"), "borrow temporary");
    assert_eq!(
        a.text(),
        "INFO [worker] 東京 city=\"東京\" items=\"[1, 2]\"\nINFO [worker::next] borrow temporary\n"
    );
}

struct Block {
    entered: mpsc::SyncSender<()>,
    release: mpsc::Receiver<()>,
    output: Buffer,
}

impl Write for Block {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.entered.send(()).unwrap();
        self.release.recv_timeout(Duration::from_secs(10)).unwrap();
        self.output.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn filter_update_and_independent_logger_progress_during_blocked_write() {
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::channel();
    let out = Buffer::default();
    let logger = Logger::builder()
        .destination(destination(Block {
            entered: entered_tx,
            release: release_rx,
            output: Buffer::default(),
        }))
        .destination(destination(out.clone()))
        .build()
        .unwrap();
    let isolated = Buffer::default();
    let other = Logger::builder()
        .destination(destination(isolated.clone()))
        .build()
        .unwrap();
    thread::scope(|scope| {
        let pending = scope.spawn(|| emit(&logger, "old snapshot"));
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        logger.set_filter(LevelFilter::Off);
        emit(&logger, "disabled").unwrap();
        emit(&other, "independent").unwrap();
        release_tx.send(()).unwrap();
        pending.join().unwrap().unwrap();
    });
    assert_eq!(isolated.text(), "INFO [test] independent\n");
    assert_eq!(out.text(), "INFO [test] old snapshot\n");
}

#[derive(Clone, Default)]
struct Partial {
    out: Buffer,
    flushes: Arc<Mutex<usize>>,
}
impl Write for Partial {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.out.write(&bytes[..bytes.len().min(3)])
    }
    fn flush(&mut self) -> io::Result<()> {
        *self.flushes.lock().unwrap() += 1;
        Ok(())
    }
}

#[test]
fn concurrent_records_are_complete_and_unique_with_short_writes() {
    let writer = Partial::default();
    let logger = Logger::builder()
        .destination(destination(writer.clone()))
        .build()
        .unwrap();
    let start = Barrier::new(4);
    thread::scope(|scope| {
        for worker in 0..4 {
            let logger = &logger;
            let start = &start;
            scope.spawn(move || {
                start.wait();
                for seq in 0..128 {
                    rustlog::info!(logger: logger, target: "thread", "{worker}:{seq}");
                }
            });
        }
    });
    logger.flush().unwrap();
    assert_eq!(*writer.flushes.lock().unwrap(), 1);
    let bytes = writer.out.text();
    assert_eq!(bytes.lines().count(), 512);
    let records: HashSet<_> = bytes.lines().collect();
    for worker in 0..4 {
        for seq in 0..128 {
            assert!(records.contains(format!("INFO [thread] {worker}:{seq}").as_str()));
        }
    }
}

struct Failing(u8);
impl Write for Failing {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        self.0 += 1;
        match self.0 {
            1 => Err(io::ErrorKind::Interrupted.into()),
            2 => Ok(1),
            _ => Err(io::ErrorKind::StorageFull.into()),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

#[test]
fn output_errors_are_observable_and_other_routes_continue() {
    let out = Buffer::default();
    let logger = Logger::builder()
        .writer(Failing(0))
        .destination(destination(out.clone()))
        .build()
        .unwrap();
    let Err(LogError::Outputs(errors)) = emit(&logger, "still visible") else {
        panic!("missing error")
    };
    assert_eq!(errors[0].destination(), 0);
    assert_eq!(errors[0].io_error().kind(), io::ErrorKind::StorageFull);
    assert_eq!(out.text(), "INFO [test] still visible\n");
    let Err(LogError::Outputs(errors)) = logger.flush() else {
        panic!("missing flush error")
    };
    assert_eq!(errors[0].io_error().kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(logger.stats().destinations()[0].failures(), 2);
}

struct PanickingWriter(usize);

impl Write for PanickingWriter {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        self.0 += 1;
        panic!("writer invoked {} time(s)", self.0)
    }

    fn flush(&mut self) -> io::Result<()> {
        panic!("quarantined writer was flushed")
    }
}

struct PanickingFormatter;
impl Formatter for PanickingFormatter {
    fn format(
        &self,
        _: &Record<'_>,
        _: rustlog::FormatContext,
        out: &mut dyn fmt::Write,
    ) -> fmt::Result {
        out.write_str("partial buffer")?;
        panic!("formatter panicked")
    }
}

#[test]
fn panics_discard_incomplete_format_and_quarantine_only_the_writer() {
    let discarded = Buffer::default();
    let visible = Buffer::default();
    let logger = Logger::builder()
        .writer(PanickingWriter(0))
        .destination(Destination::writer(discarded.clone()).formatter(PanickingFormatter))
        .destination(destination(visible.clone()))
        .build()
        .unwrap();
    let first = emit(&logger, "first").unwrap_err().to_string();
    let second = emit(&logger, "second").unwrap_err().to_string();
    assert!(first.contains("writer panicked"));
    assert!(second.contains("writer quarantined"));
    assert!(second.contains("record formatter panicked"));
    assert!(discarded.text().is_empty());
    assert_eq!(visible.text(), "INFO [test] first\nINFO [test] second\n");
    assert!(
        logger
            .flush()
            .unwrap_err()
            .to_string()
            .contains("writer quarantined")
    );
}

struct Recursive(Arc<Mutex<Option<Logger>>>);

impl Write for Recursive {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let inner = self.0.lock().unwrap();
        assert!(matches!(
            emit(inner.as_ref().unwrap(), "recursive"),
            Err(LogError::Reentrant)
        ));
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn writer_reentry_is_rejected_across_loggers_and_guard_resets() {
    let other_out = Buffer::default();
    let other = Logger::builder()
        .destination(destination(other_out.clone()))
        .build()
        .unwrap();
    let logger = Logger::builder()
        .writer(Recursive(Arc::new(Mutex::new(Some(other.clone())))))
        .build()
        .unwrap();
    emit(&logger, "outer").unwrap();
    assert_eq!(other.stats().reentrant(), 1);
    emit(&other, "guard cleared").unwrap();
    assert_eq!(other_out.text(), "INFO [test] guard cleared\n");
}

#[test]
fn fields_locations_and_controls_are_rendered_on_one_line() {
    let out = Buffer::default();
    let logger = Logger::builder()
        .destination(
            destination(out.clone()).color(ColorMode::Never).formatter(
                text()
                    .module(true)
                    .location(true)
                    .thread_id(true)
                    .thread_name(true),
            ),
        )
        .build()
        .unwrap();
    let handle = thread::Builder::new()
        .name("named\nthread".into())
        .spawn(move || {
            logger
                .log(
                    Metadata::new(Level::Warn, "a\nb").with_source(
                        Some("crate::origin"),
                        Some("main.rs"),
                        Some(7),
                    ),
                    format_args!("α\r\n\x1b[2J\u{202e}"),
                    &[
                        Field::new("level", false),
                        Field::new("level", u128::MAX),
                        Field::new("odd key", "s\n\""),
                        Field::new("float", f64::INFINITY),
                    ],
                )
                .unwrap();
        })
        .unwrap();
    handle.join().unwrap();
    let line = out.text();
    assert_eq!(line.lines().count(), 1);
    assert!(line.starts_with("WARN [a\\nb] <crate::origin> main.rs:7 ThreadId("));
    assert!(line.contains("thread=\"named\\nthread\" α\\r\\n\\u{1b}[2J\\u{202e}"));
    assert!(line.contains(&format!(
        "level=false level={} \"odd key\"=\"s\\n\\\"\" float=inf",
        u128::MAX
    )));
}

#[test]
fn timer_preserves_block_value_early_return_and_unwinding() {
    let out = Buffer::default();
    let logger = Logger::builder()
        .destination(destination(out.clone()))
        .build()
        .unwrap();
    let label = String::from("lexical");
    let target = String::from("jobs");
    fn early(logger: &Logger, label: &str, target: &str) -> i32 {
        rustlog::scope_time!(logger: logger, target: target, label);
        return_value()
    }
    fn return_value() -> i32 {
        42
    }
    assert_eq!(early(&logger, &label, &target), 42);
    assert_eq!(rustlog::scope_time!(logger: logger, "block", { 14 }), 14);
    let early_return = |leave: bool| -> i32 {
        let result = rustlog::scope_time!(logger: logger, "return", {
            if leave { return 17; }
            19
        });
        result + 1
    };
    assert_eq!(early_return(true), 17);
    assert_eq!(early_return(false), 20);
    let _ = panic::catch_unwind(AssertUnwindSafe(|| {
        rustlog::scope_time!(logger: logger, level: Level::Warn, "unwind");
        panic!("app panic");
    }));
    rustlog::scope_time!(logger: logger, level: Level::Trace, panic_label());
    fn panic_label() -> &'static str {
        panic!("disabled label was evaluated")
    }
    let logs = out.text();
    for needle in [
        "[jobs] lexical took ",
        "block took ",
        "return took ",
        "WARN [pipeline] unwind took ",
    ] {
        assert!(logs.contains(needle), "{logs}");
    }
}

#[test]
fn files_append_and_build_reports_failed_destination() {
    let path = std::env::temp_dir().join(format!("rustlog-file-{}.log", std::process::id()));
    let file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .unwrap();
    drop(file);
    for message in ["one", "two"] {
        let logger = Logger::builder()
            .destination(Destination::file(&path).formatter(text()))
            .build()
            .unwrap();
        emit(&logger, message).unwrap();
        logger.flush().unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "INFO [test] one\nINFO [test] two\n"
    );
    let failed = Logger::builder()
        .writer(io::sink())
        .file(path.join("not-a-dir"))
        .build()
        .unwrap_err();
    assert_eq!(failed.destination(), 1);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn native_macros_keep_the_filters_that_admitted_their_arguments() {
    let out = Buffer::default();
    let logger = Logger::builder()
        .destination(destination(out.clone()))
        .build()
        .unwrap();
    rustlog::info!(logger: logger, target: "worker", "current config changed to {}", {
        logger.set_filter(LevelFilter::Off);
        LevelFilter::Off
    });
    rustlog::info!(logger: logger, target: "worker", "disabled");
    assert_eq!(out.text(), "INFO [worker] current config changed to OFF\n");
}

#[test]
fn scope_timer_crosses_async_suspension_and_runs_on_cancellation() {
    use std::{
        future,
        pin::pin,
        task::{Context, Poll, Waker},
    };
    let out = Buffer::default();
    let logger = Logger::builder()
        .destination(destination(out.clone()))
        .build()
        .unwrap();
    fn sendable(future: impl Future<Output = ()> + Send) -> impl Future<Output = ()> + Send {
        future
    }
    {
        let task = sendable(async move {
            rustlog::scope_time!(logger: logger, target: "async", "future");
            future::pending::<()>().await;
        });
        let mut task = pin!(task);
        let mut context = Context::from_waker(Waker::noop());
        assert_eq!(task.as_mut().poll(&mut context), Poll::Pending);
        assert!(out.text().is_empty());
    }
    assert!(out.text().contains("INFO [async] future took "));
}

#[test]
fn suspended_macro_arguments_release_the_thread_for_other_logging() {
    use std::{
        future,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    fn sendable(future: impl Future<Output = ()> + Send) -> impl Future<Output = ()> + Send {
        future
    }

    let out = Buffer::default();
    let logger = Logger::builder()
        .destination(destination(out.clone()))
        .build()
        .unwrap();
    {
        let suspended = logger.clone();
        let task = sendable(async move {
            rustlog::info!(logger: suspended, "pending {}", future::pending::<u32>().await);
        });
        let mut task = pin!(task);
        let mut context = Context::from_waker(Waker::noop());
        assert_eq!(task.as_mut().poll(&mut context), Poll::Pending);
        emit(&logger, "progress").unwrap();
    }
    emit(&logger, "complete").unwrap();
    assert_eq!(out.text(), "INFO [test] progress\nINFO [test] complete\n");
    assert_eq!(logger.stats().reentrant(), 0);
}

#[test]
fn record_submission_uses_supplied_metadata_and_supports_optional_fields() {
    use rustlog::{Record, SpanContext};
    use std::time::UNIX_EPOCH;

    let output = Buffer::default();
    let logger = Logger::builder()
        .filter("off,ingest=info".parse::<rustlog::Filter>().unwrap())
        .destination(
            Destination::writer(output.clone()).formatter(
                TextFormatter::default()
                    .location(true)
                    .module(true)
                    .thread_name(true)
                    .thread_id(true),
            ),
        )
        .build()
        .unwrap();
    let run = thread::Builder::new()
        .name("instrumentation".into())
        .spawn(move || {
            let label = String::from("borrowed");
            let count = &572_u128;
            let fields = [
                Field::new("missing", None::<u64>),
                Field::new("present", Some(&label)),
                Field::new("count", count),
            ];
            let spans = [SpanContext::new("outer", &[])];
            let record = Record::new(
                Metadata::new(Level::Info, "ingest").with_source(
                    Some("upstream"),
                    Some("source.rs"),
                    Some(77),
                ),
                format_args!("supplied"),
                &fields,
            )
            .with_timestamp(UNIX_EPOCH)
            .with_spans(&spans);
            logger.log_record(&record).unwrap();
            logger.set_filter(LevelFilter::Off);
            logger.log_record(&record).unwrap();
            logger.set_filter(LevelFilter::Info);
            logger.log_record(&record).unwrap();
            record.thread_id()
        })
        .unwrap();
    let origin = run.join().unwrap();
    let text = output.text();
    assert_eq!(text.lines().count(), 2);
    assert!(text.lines().all(|line| {
        line.starts_with("1970-01-01T00:00:00.000Z INFO [ingest] <upstream> source.rs:77")
    }));
    assert!(text.contains(&format!("{origin:?} thread=\"instrumentation\"")));
    assert!(
        text.contains("supplied spans=[\"outer\"] missing=null present=\"borrowed\" count=572")
    );
}

#[test]
fn timers_hold_temporary_targets_and_apply_current_filters_at_exit() {
    let out = Buffer::default();
    let logger = Logger::builder()
        .destination(destination(out.clone()))
        .build()
        .unwrap();
    fn disabled_label() -> &'static str {
        panic!("disabled label");
    }
    let id = 7;
    {
        rustlog::scope_time!(logger: logger, target: format!("worker::{id}"), "outer");
        let value = rustlog::scope_time!(logger: logger, target: format!("worker::{}", id + 1), "inner", { id * 2 });
        assert_eq!(value, 14);
        {
            let target = format!("worker::{}", id + 2);
            rustlog::scope_time!(logger: logger, target: target.as_str(), "suppressed at exit");
            logger.set_filter(LevelFilter::Off);
        }
        {
            rustlog::scope_time!(logger: logger, target: format!("worker::{}", id + 3), disabled_label());
            logger.set_filter(LevelFilter::Info);
        }
    }
    let text = out.text();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("[worker::8] inner took "));
    assert!(lines[1].contains("[worker::7] outer took "));
    for line in lines {
        assert!(
            line.rsplit_once(" elapsed_ns=")
                .unwrap()
                .1
                .parse::<u128>()
                .is_ok()
        );
    }
}

#[test]
fn retained_diagnostics_explain_macro_failures_and_contain_error_display_panics() {
    use rustlog::Operation;

    #[derive(Debug)]
    struct BadDisplay;
    impl std::fmt::Display for BadDisplay {
        fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            panic!("bad error display");
        }
    }
    impl std::error::Error for BadDisplay {}

    struct FailingWriter;
    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::WouldBlock, BadDisplay))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("é".repeat(513)))
        }
    }

    struct PanickingFormatter;
    impl rustlog::Formatter for PanickingFormatter {
        fn format(
            &self,
            _: &rustlog::Record<'_>,
            _: rustlog::FormatContext,
            _: &mut dyn std::fmt::Write,
        ) -> std::fmt::Result {
            panic!("formatter");
        }
    }

    let logger = Logger::builder()
        .retain_errors(true)
        .writer(FailingWriter)
        .destination(Destination::writer(io::sink()).formatter(PanickingFormatter))
        .build()
        .unwrap();
    rustlog::info!(logger: logger, "macro output");
    let diagnostics = logger.diagnostics();
    assert_eq!(diagnostics.len(), 2);
    assert_eq!(diagnostics[0].destination(), Some(0));
    assert_eq!(diagnostics[0].operation(), Operation::Write);
    assert_eq!(diagnostics[0].kind(), io::ErrorKind::WouldBlock);
    assert!(!diagnostics[0].is_drop());
    assert!(!diagnostics[0].background());
    assert_eq!(diagnostics[0].detail(), "error message formatting panicked");
    assert_eq!(diagnostics[1].operation(), Operation::Format);
    assert_eq!(diagnostics[1].detail(), "record formatter panicked");
    assert!(logger.flush().is_err());
    let diagnostics = logger.diagnostics();
    assert_eq!(diagnostics[0].operation(), Operation::Flush);
    assert_eq!(diagnostics[0].detail().len(), 512);
    let stats = logger.stats();
    assert_eq!(stats.destinations()[0].failures(), 2);
    assert_eq!(stats.destinations()[0].dropped(), 0);
    assert_eq!(stats.destinations()[1].failures(), 1);

    let disabled = Logger::builder().writer(FailingWriter).build().unwrap();
    rustlog::info!(logger: disabled, "macro output");
    assert!(disabled.diagnostics().is_empty());
}

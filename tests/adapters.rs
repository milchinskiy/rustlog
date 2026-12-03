#![cfg(any(feature = "log", feature = "tracing"))]

mod support;
use rustlog::{Destination, LevelFilter, Logger, TextFormatter, Timestamp};
use support::Buffer;

fn capture(out: Buffer) -> Logger {
    Logger::builder()
        .retain_errors(true)
        .destination(
            Destination::writer(out).formatter(
                TextFormatter::default()
                    .timestamp(Timestamp::Off)
                    .location(true)
                    .module(true),
            ),
        )
        .build()
        .unwrap()
}

#[cfg(feature = "log")]
#[test]
fn log_adapter_preserves_metadata_fields_and_runtime_ceiling() {
    let out = Buffer::default();
    let logger = capture(out.clone());
    rustlog::LogAdapter::new(logger.clone()).install().unwrap();
    assert_eq!(log::max_level(), log::LevelFilter::Trace);
    assert!(!log::log_enabled!(target: "upstream", log::Level::Trace));
    logger.set_filter(LevelFilter::Trace);
    assert!(log::log_enabled!(target: "upstream", log::Level::Trace));
    log::trace!(target: "upstream", code = 17_i128, healthy = true, label = "rust"; "facade trace");
    log::logger().flush();
    let text = out.text();
    assert!(text.starts_with("TRACE [upstream] <adapters> "));
    assert!(text.contains("adapters.rs:"));
    assert!(text.ends_with(" facade trace code=17 healthy=true label=\"rust\"\n"));
    log::set_max_level(log::LevelFilter::Info);
    assert!(rustlog::LogAdapter::new(logger).install().is_err());
    assert_eq!(log::max_level(), log::LevelFilter::Info);
}

#[cfg(feature = "tracing")]
#[test]
fn tracing_layer_is_composable_and_preserves_event_and_span_names() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tracing_subscriber::{layer::Context, prelude::*};

    struct Count(Arc<AtomicUsize>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Count {
        fn on_event(&self, _: &tracing::Event<'_>, _: Context<'_, S>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    let out = Buffer::default();
    let logger = capture(out.clone());
    let count = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry()
        .with(rustlog::TracingLayer::new(logger.clone()).span_context(true))
        .with(Count(count.clone()));
    tracing::subscriber::with_default(subscriber, || {
        let root = tracing::info_span!("request");
        let _outer = root.enter();
        let child = tracing::info_span!("db");
        let _inner = child.enter();
        let event =
            || tracing::trace!(target: "upstream", code = 200_u64, healthy = true, "tracing text");
        event();
        logger.set_filter(LevelFilter::Trace);
        event();
        tracing::info!(target: "other", needle = 1, "visible");
    });
    assert_eq!(count.load(Ordering::Relaxed), 3);
    let text = out.text();
    assert_eq!(text.lines().count(), 2);
    assert!(text.starts_with("TRACE [upstream] <adapters> "));
    assert!(text.contains("tracing text spans=[\"request\", \"db\"] code=200 healthy=true"));
}

#[cfg(all(feature = "tracing", feature = "log"))]
#[test]
fn tracing_layer_skips_facade_bridge_events_unless_opted_in() {
    use tracing_subscriber::prelude::*;
    let out = Buffer::default();
    let logger = capture(out.clone());
    let direct = rustlog::LogAdapter::new(logger.clone());
    use log::Log as _;
    for bridge in [false, true] {
        let subscriber = tracing_subscriber::registry()
            .with(rustlog::TracingLayer::new(logger.clone()).include_log_events(bridge));
        tracing::subscriber::with_default(subscriber, || {
            let record = log::Record::builder()
                .level(log::Level::Warn)
                .target("bridged")
                .module_path(Some("original"))
                .file(Some("source.rs"))
                .line(Some(42))
                .args(format_args!("bridge event"))
                .build();
            if !bridge {
                direct.log(&record);
            }
            tracing_log::format_trace(&record).unwrap();
        });
    }
    let text = out.text();
    assert_eq!(
        text,
        "WARN [bridged] <original> source.rs:42 bridge event\n".repeat(2)
    );
}

#[cfg(feature = "tracing")]
#[test]
fn tracing_filters_before_visiting_and_counts_capture_failures() {
    use std::fmt;
    use tracing_subscriber::prelude::*;

    struct PanicOnDebug;

    impl fmt::Debug for PanicOnDebug {
        fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
            panic!("upstream debug implementation panicked")
        }
    }

    let out = Buffer::default();
    let logger = capture(out.clone());
    let subscriber =
        tracing_subscriber::registry().with(rustlog::TracingLayer::new(logger.clone()));
    tracing::subscriber::with_default(subscriber, || {
        tracing::trace!(value = ?PanicOnDebug, "disabled");
        assert_eq!(logger.stats().adapter_failures(), 0);
        tracing::info!(value = ?PanicOnDebug, "capture fails");
        assert_eq!(logger.stats().adapter_failures(), 1);
        tracing::info!("continued");
    });
    assert_eq!(out.text().lines().count(), 1);
    assert!(out.text().contains("continued"));
    let diagnostics = logger.diagnostics();
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].destination(), None);
    assert_eq!(diagnostics[0].operation(), rustlog::Operation::Adapter);
    assert!(diagnostics[0].detail().contains("capture panicked"));
}

#[cfg(all(feature = "tracing", feature = "json"))]
#[test]
fn tracing_json_preserves_parent_context_updates_and_independent_fields() {
    use serde_json::{Value, json};
    use tracing_subscriber::prelude::*;

    let out = Buffer::default();
    let logger = Logger::builder()
        .destination(Destination::writer(out.clone()).formatter(rustlog::JsonFormatter::default()))
        .retain_errors(true)
        .build()
        .unwrap();
    let subscriber = tracing_subscriber::registry()
        .with(rustlog::TracingLayer::new(logger.clone()).span_context(true));
    tracing::subscriber::with_default(subscriber, || {
        let request = tracing::info_span!("request", shared = 1_u64, late = tracing::field::Empty);
        let database =
            tracing::info_span!(parent: &request, "database", shared = true, message = "span attr");
        request.record("shared", 9_u64);
        request.record("late", "filled");
        let active = tracing::info_span!("active", other = u128::MAX);
        let _entered = active.enter();
        tracing::info!(parent: &database, shared = "event", span = "user field", "explicit");
        tracing::info!(shared = "context", "contextual");
        tracing::info!(parent: None, "root event");
        database.record("shared", false);
        tracing::info!(parent: &database, "after update");
    });
    let records: Vec<Value> = out
        .text()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 4);
    assert_eq!(records[0]["message"], "explicit");
    assert_eq!(
        records[0]["fields"],
        json!({"shared":"event","span":"user field"})
    );
    assert_eq!(
        records[0]["spans"],
        json!([
            {"name":"request","fields":{"shared":9,"late":"filled"}},
            {"name":"database","fields":{"shared":true,"message":"span attr"}}
        ])
    );
    assert_eq!(
        records[1]["spans"],
        json!([{"name":"active","fields":{"other":u128::MAX}}])
    );
    assert!(records[2].get("spans").is_none());
    assert_eq!(records[3]["spans"][1]["fields"]["shared"], false);
}

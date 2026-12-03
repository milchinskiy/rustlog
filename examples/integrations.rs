use rustlog::{Destination, JsonFormatter, LogAdapter, Logger, TracingLayer};
use tracing_subscriber::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let logger = Logger::builder()
        .destination(Destination::stderr().formatter(JsonFormatter::default()))
        .build()?;
    LogAdapter::new(logger.clone()).install()?;
    let subscriber =
        tracing_subscriber::registry().with(TracingLayer::new(logger.clone()).span_context(true));
    tracing::subscriber::with_default(subscriber, || {
        log::info!(status = 200; "via log");
        let _request = tracing::info_span!("request", id = 42).entered();
        tracing::info!(status = 200, "via tracing");
    });
    logger.flush()?;
    Ok(())
}

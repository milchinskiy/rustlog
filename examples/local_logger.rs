use rustlog::{Destination, Filter, LevelFilter, Logger, TextFormatter, Timestamp};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let logger = Logger::builder()
        .filter("warn,worker=debug".parse::<Filter>()?)
        .destination(Destination::stderr().formatter(TextFormatter::default().location(true)))
        .destination(
            Destination::stdout()
                .filter(LevelFilter::Error)
                .formatter(TextFormatter::default().timestamp(Timestamp::Off)),
        )
        .build()?;

    rustlog::debug!(logger: logger, target: "worker", task = 42, "Processing request");
    rustlog::error!(logger: logger, target: "worker", "Request failed");
    logger.flush()?;
    Ok(())
}

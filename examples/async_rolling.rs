use rustlog::{Backpressure, Destination, Logger, Queue, RollingFile};
use std::{
    error::Error,
    num::{NonZeroU64, NonZeroUsize},
};

fn main() -> Result<(), Box<dyn Error>> {
    let dir = std::env::args_os()
        .nth(1)
        .ok_or("supply the rolling log directory")?;
    let files = RollingFile::new(
        dir,
        NonZeroU64::new(8 * 1024 * 1024).unwrap(),
        NonZeroUsize::new(4).unwrap(),
    )
    .prefix("worker")?;
    let queue = Queue::new(
        NonZeroUsize::new(256).unwrap(),
        NonZeroUsize::new(64 * 1024).unwrap(),
        Backpressure::Block,
    );
    let logger = Logger::builder()
        .destination(Destination::rolling(files).non_blocking(queue))
        .build()?;
    rustlog::info!(logger: logger, "worker started");
    logger.shutdown()?;
    Ok(())
}

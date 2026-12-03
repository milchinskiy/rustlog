use rustlog::{
    Destination, Field, FormatContext, Formatter, Level, LevelFilter, Logger, Metadata, Record,
    TextFormatter, Timestamp,
};
use std::{
    hint::black_box,
    io::{self, Write},
    thread,
    time::{Duration, Instant},
};

fn logger(level: LevelFilter, destinations: usize) -> Logger {
    (0..destinations)
        .fold(Logger::builder().level(level), |builder, _| {
            builder.destination(
                Destination::writer(io::sink())
                    .formatter(TextFormatter::default().timestamp(Timestamp::Off)),
            )
        })
        .build()
        .unwrap()
}

fn measure(name: &str, count: usize, run: impl FnOnce()) {
    let start = Instant::now();
    run();
    let secs = start.elapsed().as_secs_f64();
    println!(
        "{name:<28} {:>11.1} ns/record  ({count} records)",
        secs * 1e9 / count as f64
    );
}

fn main() {
    let count = std::env::var("RUSTLOG_BENCH_RECORDS")
        .ok()
        .map(|value| value.parse::<usize>().expect("positive iteration count"))
        .unwrap_or(100_000);
    if count < 4 {
        panic!("at least four records are required");
    }
    let formatter = TextFormatter::default();
    let fields = [Field::new("iteration", 42), Field::new("healthy", true)];
    let record = Record::new(
        Metadata::new(Level::Info, "bench"),
        format_args!("sample"),
        &fields,
    );
    let mut output = String::with_capacity(256);
    measure("text formatter / reused buffer", count, || {
        for _ in 0..count {
            formatter
                .format(black_box(&record), FormatContext::default(), &mut output)
                .unwrap();
            black_box(&output);
            output.clear();
        }
    });

    let off = logger(LevelFilter::Off, 1);
    let one = logger(LevelFilter::Info, 1);
    let two = logger(LevelFilter::Info, 2);
    let default = Logger::builder().writer(io::sink()).build().unwrap();
    for (name, logger) in [
        ("disabled", &off),
        ("simple / null writer", &one),
        ("default UTC formatter", &default),
        ("two destinations", &two),
    ] {
        measure(name, count, || {
            for i in 0..count {
                rustlog::info!(logger: logger, "record {}", black_box(i));
            }
        });
    }
    measure("structured fields", count, || {
        for i in 0..count {
            rustlog::info!(logger: one, iteration = black_box(i), healthy = true, "sample");
        }
    });
    for shared in [true, false] {
        let locals: Vec<_> = (0..4).map(|_| logger(LevelFilter::Info, 1)).collect();
        measure(
            if shared {
                "4 threads / shared logger"
            } else {
                "4 threads / separate loggers"
            },
            count / 4 * 4,
            || {
                thread::scope(|scope| {
                    for local in &locals {
                        let logger = if shared { &one } else { local };
                        scope.spawn(move || {
                            for i in 0..count / 4 {
                                rustlog::info!(logger: logger, "record {}", black_box(i));
                            }
                        });
                    }
                });
            },
        );
    }
    bench_file(count);
    let slow = Logger::builder()
        .destination(
            Destination::writer(SlowWriter)
                .formatter(TextFormatter::default().timestamp(Timestamp::Off)),
        )
        .build()
        .unwrap();
    let slow_count = count.min(1000) / 4 * 4;
    measure("4 threads / slow sync", slow_count, || {
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| repeat(&slow, slow_count / 4));
            }
        });
    });
    #[cfg(feature = "non-blocking")]
    {
        bench_queue(
            "worker / block",
            io::sink(),
            count,
            rustlog::Backpressure::Block,
        );
        bench_queue(
            "worker / drop newest",
            io::sink(),
            count,
            rustlog::Backpressure::DropNewest,
        );
        bench_queue(
            "worker / slow block",
            SlowWriter,
            slow_count,
            rustlog::Backpressure::Block,
        );
        bench_queue(
            "worker / slow drop newest",
            SlowWriter,
            slow_count,
            rustlog::Backpressure::DropNewest,
        );
    }
}

struct SlowWriter;
impl Write for SlowWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        thread::sleep(Duration::from_micros(50));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn repeat(logger: &Logger, count: usize) {
    for i in 0..count {
        rustlog::info!(logger: logger, "record {}", black_box(i));
    }
}

fn bench_file(count: usize) {
    let path = std::env::temp_dir().join(format!("rustlog-benchmark-{}.log", std::process::id()));
    let file = std::fs::OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(&path)
        .unwrap();
    let logger = Logger::builder()
        .destination(
            Destination::writer(file).formatter(TextFormatter::default().timestamp(Timestamp::Off)),
        )
        .build()
        .unwrap();
    measure("append file / OS cache", count, || {
        repeat(&logger, count);
        logger.flush().unwrap();
    });
    drop(logger);
    std::fs::remove_file(path).unwrap();
}

#[cfg(feature = "non-blocking")]
fn bench_queue(
    name: &str,
    writer: impl Write + Send + 'static,
    count: usize,
    policy: rustlog::Backpressure,
) {
    use rustlog::Queue;
    use std::num::NonZeroUsize;
    let queue = Queue::new(
        NonZeroUsize::new(256).unwrap(),
        NonZeroUsize::new(4096).unwrap(),
        policy,
    );
    let logger = Logger::builder()
        .destination(
            Destination::writer(writer)
                .formatter(TextFormatter::default().timestamp(Timestamp::Off))
                .non_blocking(queue),
        )
        .build()
        .unwrap();
    measure(name, count, || {
        repeat(&logger, count);
        logger.shutdown().unwrap();
    });
    println!("  dropped: {}", logger.stats().destinations()[0].dropped());
}

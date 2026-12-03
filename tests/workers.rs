#![cfg(feature = "non-blocking")]

mod support;
use rustlog::{
    Backpressure, Destination, Level, LogError, Logger, Metadata, Queue, TextFormatter, Timestamp,
};
use std::{
    io::{self, Write},
    num::NonZeroUsize,
    sync::mpsc,
    thread,
    time::Duration,
};
use support::Buffer;

fn queue(policy: Backpressure, limit: usize) -> Queue {
    Queue::new(
        NonZeroUsize::new(1).unwrap(),
        NonZeroUsize::new(limit).unwrap(),
        policy,
    )
}

fn sink(writer: impl Write + Send + 'static, policy: Backpressure, limit: usize) -> Destination {
    Destination::writer(writer)
        .formatter(
            TextFormatter::default()
                .timestamp(Timestamp::Off)
                .target(false)
                .level(false),
        )
        .non_blocking(queue(policy, limit))
}

fn emit(logger: &Logger, message: &str) -> Result<(), LogError> {
    logger.log(
        Metadata::new(Level::Info, "worker"),
        format_args!("{message}"),
        &[],
    )
}

struct Gate {
    output: Buffer,
    block_once: Option<(mpsc::SyncSender<()>, mpsc::Receiver<()>)>,
}

impl Write for Gate {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some((entered, release)) = self.block_once.take() {
            entered.send(()).unwrap();
            release.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        self.output.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn gated(policy: Backpressure) -> (Logger, Buffer, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (entered_tx, entered) = mpsc::sync_channel(1);
    let (release, release_rx) = mpsc::channel();
    let output = Buffer::default();
    let gate = Gate {
        output: output.clone(),
        block_once: Some((entered_tx, release_rx)),
    };
    let logger = Logger::builder()
        .destination(sink(gate, policy, 32))
        .build()
        .unwrap();
    (logger, output, entered, release)
}

#[test]
fn saturated_lossy_queue_rejects_newest_and_observes_limits() {
    let (logger, output, entered, release) = gated(Backpressure::DropNewest);
    emit(&logger, "first").unwrap();
    entered.recv_timeout(Duration::from_secs(10)).unwrap();
    emit(&logger, "queued").unwrap();
    let Err(LogError::Outputs(errors)) = emit(&logger, "dropped") else {
        panic!("expected saturation")
    };
    assert_eq!(errors[0].io_error().kind(), io::ErrorKind::WouldBlock);
    let Err(LogError::Outputs(errors)) = emit(&logger, &"a".repeat(32)) else {
        panic!("expected size limit")
    };
    assert_eq!(errors[0].io_error().kind(), io::ErrorKind::InvalidData);
    release.send(()).unwrap();
    logger.flush().unwrap();
    assert_eq!(logger.stats().destinations()[0].dropped(), 1);
    assert_eq!(logger.stats().destinations()[0].failures(), 1);
    logger.shutdown().unwrap();
    logger.shutdown().unwrap();
    assert!(
        emit(&logger, "closed")
            .unwrap_err()
            .to_string()
            .contains("closed")
    );
    assert_eq!(output.text(), "first\nqueued\n");
}

#[test]
fn blocking_queue_and_last_owner_drop_drain_in_fifo_order() {
    let (logger, output, entered, release) = gated(Backpressure::Block);
    emit(&logger, "first").unwrap();
    entered.recv_timeout(Duration::from_secs(10)).unwrap();
    emit(&logger, "second").unwrap();
    let (started_tx, started) = mpsc::channel();
    let (done_tx, done) = mpsc::channel();
    let owner = logger.clone();
    let producer = thread::spawn(move || {
        logger
            .log(
                Metadata::new(Level::Info, "worker"),
                format_args!("{}", Notify(started_tx)),
                &[],
            )
            .unwrap();
        done_tx.send(()).unwrap();
    });
    started.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(matches!(done.try_recv(), Err(mpsc::TryRecvError::Empty)));
    release.send(()).unwrap();
    producer.join().unwrap();
    drop(owner);
    assert_eq!(output.text(), "first\nsecond\nthird\n");
}

struct Notify(mpsc::Sender<()>);
impl std::fmt::Display for Notify {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.send(()).unwrap();
        out.write_str("third")
    }
}

struct FailOnce(bool);
impl Write for FailOnce {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if std::mem::replace(&mut self.0, false) {
            Err(io::ErrorKind::BrokenPipe.into())
        } else {
            Ok(bytes.len())
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn worker_failures_surface_at_barrier_and_shutdown() {
    let make = || {
        Logger::builder()
            .destination(sink(FailOnce(true), Backpressure::Block, 128))
            .build()
            .unwrap()
    };
    let logger = make();
    emit(&logger, "fails asynchronously").unwrap();
    let Err(LogError::Outputs(errors)) = logger.flush() else {
        panic!("expected worker error")
    };
    assert_eq!(errors[0].io_error().kind(), io::ErrorKind::BrokenPipe);
    emit(&logger, "succeeds").unwrap();
    logger.flush().unwrap();
    assert_eq!(logger.stats().destinations()[0].failures(), 1);
    logger.shutdown().unwrap();
    let logger = make();
    emit(&logger, "fails asynchronously").unwrap();
    assert!(logger.shutdown().is_err());
}

#[test]
fn invalid_queue_capacities_fail_before_a_worker_is_started() {
    let destination = Destination::writer(io::sink()).non_blocking(Queue::new(
        NonZeroUsize::MAX,
        NonZeroUsize::new(1024).unwrap(),
        Backpressure::DropNewest,
    ));
    let error = Logger::builder()
        .destination(destination)
        .build()
        .unwrap_err();
    assert_eq!(error.io_error().kind(), io::ErrorKind::InvalidInput);
}

fn kind(result: Result<(), LogError>) -> io::ErrorKind {
    let Err(LogError::Outputs(errors)) = result else {
        panic!("expected destination failure: {result:?}");
    };
    assert_eq!(errors.len(), 1);
    errors[0].io_error().kind()
}

const DEADLINE: Duration = Duration::from_secs(5);

#[test]
fn lossy_send_observes_closure_while_multiple_shutdowns_drain() {
    let (logger, output, entered, release) = gated(Backpressure::DropNewest);
    emit(&logger, "first").unwrap();
    entered.recv_timeout(DEADLINE).unwrap();
    emit(&logger, "queued").unwrap();
    let (finished, replies) = mpsc::channel();
    for _ in 0..3 {
        let logger = logger.clone();
        let finished = finished.clone();
        thread::spawn(move || finished.send(logger.shutdown()).unwrap());
    }

    let (closed, observed) = mpsc::channel();
    let producer = logger.clone();
    thread::spawn(move || {
        let until = std::time::Instant::now() + DEADLINE;
        loop {
            match kind(emit(&producer, "probe")) {
                io::ErrorKind::BrokenPipe => break,
                io::ErrorKind::WouldBlock if std::time::Instant::now() < until => {
                    thread::yield_now();
                }
                unexpected => panic!("unexpected enqueue result: {unexpected:?}"),
            }
        }
        closed.send(()).unwrap();
    });
    observed.recv_timeout(DEADLINE).unwrap();
    assert!(replies.try_recv().is_err(), "writer is still stalled");
    release.send(()).unwrap();
    for _ in 0..3 {
        replies.recv_timeout(DEADLINE).unwrap().unwrap();
    }
    assert_eq!(output.text(), "first\nqueued\n");
}

#[test]
fn closure_wakes_a_blocking_producer_before_drain_finishes() {
    let (logger, output, entered, release) = gated(Backpressure::Block);
    emit(&logger, "first").unwrap();
    entered.recv_timeout(DEADLINE).unwrap();
    emit(&logger, "queued").unwrap();
    let (rendered, started) = mpsc::channel();
    let (sent, send_result) = mpsc::channel();
    let producer = logger.clone();
    thread::spawn(move || {
        sent.send(producer.log(
            Metadata::new(Level::Info, "worker"),
            format_args!("{}", Notify(rendered)),
            &[],
        ))
        .unwrap();
    });
    started.recv_timeout(DEADLINE).unwrap();
    assert!(send_result.try_recv().is_err());
    let (finished, reply) = mpsc::channel();
    let shutdown = logger.clone();
    thread::spawn(move || finished.send(shutdown.shutdown()).unwrap());
    assert_eq!(
        kind(send_result.recv_timeout(DEADLINE).unwrap()),
        io::ErrorKind::BrokenPipe
    );
    assert!(reply.try_recv().is_err());
    release.send(()).unwrap();
    reply.recv_timeout(DEADLINE).unwrap().unwrap();
    assert_eq!(output.text(), "first\nqueued\n");
}

#[test]
fn accepted_flush_finishes_before_shutdown_and_drain_errors_are_shared() {
    struct FlushGate {
        block: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    }
    impl Write for FlushGate {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "drain write failed",
            ))
        }
        fn flush(&mut self) -> io::Result<()> {
            if let Some((entered, release)) = self.block.take() {
                entered.send(()).unwrap();
                release.recv_timeout(DEADLINE).unwrap();
            }
            Ok(())
        }
    }
    let (entered, flushing) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let logger = Logger::builder()
        .retain_errors(true)
        .destination(sink(
            FlushGate {
                block: Some((entered, gate)),
            },
            Backpressure::DropNewest,
            32,
        ))
        .build()
        .unwrap();
    let (barrier, reply) = mpsc::channel();
    let flusher = logger.clone();
    thread::spawn(move || barrier.send(flusher.flush()).unwrap());
    flushing.recv_timeout(DEADLINE).unwrap();
    emit(&logger, "accepted before closure").unwrap();
    assert_eq!(kind(emit(&logger, "dropped")), io::ErrorKind::WouldBlock);
    let (finished, replies) = mpsc::channel();
    for _ in 0..2 {
        let logger = logger.clone();
        let finished = finished.clone();
        thread::spawn(move || finished.send(logger.shutdown()).unwrap());
    }
    let (closed, observed) = mpsc::channel();
    let producer = logger.clone();
    thread::spawn(move || {
        let end = std::time::Instant::now() + DEADLINE;
        while kind(emit(&producer, "probe")) == io::ErrorKind::WouldBlock {
            assert!(std::time::Instant::now() < end);
            thread::yield_now();
        }
        closed.send(()).unwrap();
    });
    observed.recv_timeout(DEADLINE).unwrap();
    let late_flusher = logger.clone();
    thread::spawn(move || finished.send(late_flusher.flush()).unwrap());
    release.send(()).unwrap();
    reply.recv_timeout(DEADLINE).unwrap().unwrap();
    for _ in 0..3 {
        assert_eq!(
            kind(replies.recv_timeout(DEADLINE).unwrap()),
            io::ErrorKind::StorageFull
        );
    }
    assert_eq!(logger.stats().destinations()[0].failures(), 2);
    let diagnostics = logger.diagnostics();
    assert!(
        diagnostics
            .iter()
            .any(|entry| entry.is_drop() && entry.background())
    );
    // The closed probe is independent of the drain, and the last write runs after it.
    assert!(
        diagnostics
            .iter()
            .any(|entry| entry.operation() == rustlog::Operation::Write
                && entry.background()
                && entry.detail().contains("drain write failed"))
    );
}

#[test]
fn final_handle_destroyed_by_its_worker_still_flushes() {
    struct LastOwner {
        owner: mpsc::Receiver<Logger>,
        drained: mpsc::Sender<()>,
    }
    impl Write for LastOwner {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            drop(self.owner.recv_timeout(DEADLINE).unwrap());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            self.drained.send(()).unwrap();
            Ok(())
        }
    }
    let (owner, receive) = mpsc::channel();
    let (drained, finished) = mpsc::channel();
    let logger = Logger::builder()
        .destination(sink(
            LastOwner {
                owner: receive,
                drained,
            },
            Backpressure::Block,
            32,
        ))
        .build()
        .unwrap();
    emit(&logger, "last").unwrap();
    owner.send(logger).unwrap();
    finished.recv_timeout(DEADLINE).unwrap();
}

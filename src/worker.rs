//! One worker owns each background writer. Putting flush barriers in the same
//! FIFO as records lets each flush report errors up to its place in the queue.
//! Insertion and closure use one mutex. Condition waits release it, and the
//! elected joiner publishes one result after joining outside the mutex.

use crate::{
    Operation,
    diagnostic::Retained,
    output::{Entry, Writer, catch},
};

use std::{
    collections::VecDeque,
    fmt, io,
    num::NonZeroUsize,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle, ThreadId},
};

/// Policy when every queue slot is occupied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backpressure {
    /// Wait for a free slot on the logging thread.
    Block,
    /// Reject the record with `WouldBlock` and increment the destination drop
    /// counter.
    DropNewest,
}

/// Queue limits for a background destination.
///
/// Backpressure applies per destination. In addition to queued entries and
/// one record in flight at the worker, each blocked producer can hold a
/// formatted record outside the queue. Oversized records return `InvalidData`
/// under either policy.
#[derive(Clone, Copy, Debug)]
pub struct Queue {
    slots: NonZeroUsize,
    max_record_bytes: NonZeroUsize,
    policy: Backpressure,
}

impl Queue {
    /// Sets queue capacity and the formatted byte ceiling per record,
    /// including the final newline. Records and flush barriers use the same
    /// slots. The worker may hold one extra in-flight record.
    /// Logger construction rejects capacities greater than 1,048,576 slots.
    #[must_use]
    pub const fn new(
        slots: NonZeroUsize,
        max_record_bytes: NonZeroUsize,
        policy: Backpressure,
    ) -> Self {
        Self {
            slots,
            max_record_bytes,
            policy,
        }
    }

    /// Maximum formatted length in bytes, including the final newline.
    #[must_use]
    pub const fn max_record_bytes(self) -> NonZeroUsize {
        self.max_record_bytes
    }
}

enum Message {
    Record(String),
    Flush(SyncSender<io::Result<()>>),
}

struct State {
    queue: VecDeque<Message>,
    closed: bool,
    join: Option<JoinHandle<io::Result<()>>>,
    finished: Option<Result<(), Arc<SharedError>>>,
}

// Preserve the first drain result for concurrent shutdown and flush callers.
#[derive(Debug)]
struct SharedError(Option<io::Error>);

impl fmt::Display for SharedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.0.as_ref().unwrap(), f)
    }
}

impl std::error::Error for SharedError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.as_ref().map(|error| error as _)
    }
}

impl Drop for SharedError {
    fn drop(&mut self) {
        let _entry = Entry::enter();
        let error = self.0.take();
        let _ = catch(|| drop(error));
    }
}

fn report(result: &Result<(), Arc<SharedError>>) -> io::Result<()> {
    result.as_ref().copied().map_err(|shared| {
        let error = shared.0.as_ref().unwrap();
        match error.raw_os_error() {
            Some(code) => io::Error::from_raw_os_error(code),
            None => io::Error::new(error.kind(), Arc::clone(shared)),
        }
    })
}

struct Mailbox {
    state: Mutex<State>,
    readable: Condvar,
    space: Condvar,
    done: Condvar,
    slots: usize,
    failures: AtomicU64,
}

impl Mailbox {
    fn receive(&self) -> Option<Message> {
        let mut state = self.state.lock().unwrap();
        while state.queue.is_empty() && !state.closed {
            state = self.readable.wait(state).unwrap();
        }
        let was_full = state.queue.len() == self.slots;
        let message = state.queue.pop_front();
        drop(state);
        // Producers sleep only when full. Wake every waiter on this transition,
        // since the worker may free more slots before any producer runs.
        if was_full {
            self.space.notify_all();
        }
        message
    }

    fn enqueue(&self, message: Message, block: bool) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        while !state.closed && state.queue.len() == self.slots {
            if !block {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "output queue is full",
                ));
            }
            state = self.space.wait(state).unwrap();
        }
        if state.closed {
            return Err(disconnected());
        }
        let was_empty = state.queue.is_empty();
        state.queue.push_back(message);
        drop(state);
        if was_empty {
            self.readable.notify_one();
        }
        Ok(())
    }
}

pub(crate) struct Worker {
    mailbox: Arc<Mailbox>,
    thread: ThreadId,
    policy: Backpressure,
}

fn disconnected() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "output worker is closed")
}

impl Worker {
    pub(crate) fn spawn(writer: Writer, queue: Queue, diagnostics: Retained) -> io::Result<Self> {
        if queue.slots.get() > 1_048_576 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "output queue exceeds 1,048,576 slots",
            ));
        }
        let mailbox = Arc::new(Mailbox {
            state: Mutex::new(State {
                queue: VecDeque::new(),
                closed: false,
                join: None,
                finished: None,
            }),
            readable: Condvar::new(),
            space: Condvar::new(),
            done: Condvar::new(),
            slots: queue.slots.get(),
            failures: AtomicU64::new(0),
        });
        let worker_mailbox = Arc::clone(&mailbox);
        let join = thread::Builder::new()
            .name("rustlog-output".into())
            .spawn(move || {
                let _entry = Entry::enter();
                let result = catch(|| run(writer, &worker_mailbox, &diagnostics));
                match result {
                    Ok(result) => result,
                    Err(()) => {
                        {
                            let mut state = worker_mailbox
                                .state
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            state.closed = true;
                            state.queue.clear();
                            worker_mailbox.space.notify_all();
                        }
                        worker_mailbox.failures.fetch_add(1, Ordering::Relaxed);
                        let error = io::Error::other("output worker panicked");
                        diagnostics.io(Operation::Shutdown, &error);
                        Err(error)
                    }
                }
            })?;
        let thread = join.thread().id();
        mailbox.state.lock().unwrap().join = Some(join);
        Ok(Self {
            mailbox,
            thread,
            policy: queue.policy,
        })
    }

    pub(crate) fn failures(&self) -> u64 {
        self.mailbox.failures.load(Ordering::Relaxed)
    }

    pub(crate) fn send(&self, text: String) -> io::Result<()> {
        self.mailbox
            .enqueue(Message::Record(text), self.policy == Backpressure::Block)
    }

    pub(crate) fn flush(&self) -> io::Result<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        match self.mailbox.enqueue(Message::Flush(tx), true) {
            Ok(()) => rx.recv().unwrap_or_else(|_| self.shutdown()),
            Err(_) => self.shutdown(),
        }
    }

    pub(crate) fn close(&self) {
        let mut state = self.mailbox.state.lock().unwrap();
        if !state.closed {
            state.closed = true;
            drop(state);
            self.mailbox.space.notify_all();
            self.mailbox.readable.notify_one();
        }
    }

    pub(crate) fn shutdown(&self) -> io::Result<()> {
        self.close();
        let mut state = self.mailbox.state.lock().unwrap();
        if self.thread == thread::current().id() {
            // Final logger destruction from writer code cannot join this worker.
            // Dropping the handle detaches it; it still owns the mailbox and drains.
            return Err(io::Error::other("output worker cannot join itself"));
        }
        let Some(join) = state.join.take() else {
            while state.finished.is_none() {
                state = self.mailbox.done.wait(state).unwrap();
            }
            return report(state.finished.as_ref().unwrap());
        };
        drop(state);

        let result = match join.join() {
            Ok(result) => result.map_err(|error| Arc::new(SharedError(Some(error)))),
            Err(payload) => {
                let _ = catch(|| drop(payload));
                self.mailbox.failures.fetch_add(1, Ordering::Relaxed);
                Err(Arc::new(SharedError(Some(io::Error::other(
                    "output worker panicked",
                )))))
            }
        };
        let report = report(&result);
        self.mailbox.state.lock().unwrap().finished = Some(result);
        self.mailbox.done.notify_all();
        report
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _entry = Entry::enter();
        let _ = self.shutdown();
    }
}

fn run(mut writer: Writer, mailbox: &Mailbox, diagnostics: &Retained) -> io::Result<()> {
    let mut quarantined = false;
    let mut pending = None;
    let mut operate = |operation, f: fn(&mut Writer, &[u8]) -> io::Result<()>, bytes: &[u8]| {
        let result = if quarantined {
            Err(io::Error::other("writer quarantined after panic"))
        } else {
            catch(|| f(&mut writer, bytes)).unwrap_or_else(|()| {
                quarantined = true;
                Err(io::Error::other("writer panicked"))
            })
        };
        if let Err(error) = &result {
            mailbox.failures.fetch_add(1, Ordering::Relaxed);
            diagnostics.io(operation, error);
        }
        result
    };

    let flush = |writer: &mut Writer, _: &[u8]| writer.flush();
    while let Some(msg) = mailbox.receive() {
        match msg {
            Message::Record(text) => {
                let result = operate(Operation::Write, Writer::write_record, text.as_bytes());
                if pending.is_none() {
                    pending = result.err();
                } else {
                    let _ = catch(|| drop(result));
                }
            }
            Message::Flush(reply) => {
                let result = operate(Operation::Flush, flush, &[]);
                if let Err(unsent) = reply.send(prefer_write_error(pending.take(), result)) {
                    let _ = catch(|| drop(unsent));
                }
            }
        }
    }
    let result = operate(Operation::Shutdown, flush, &[]);
    prefer_write_error(pending, result)
}

fn prefer_write_error(pending: Option<io::Error>, flush: io::Result<()>) -> io::Result<()> {
    if let Some(error) = pending {
        let _ = catch(|| drop(flush));
        Err(error)
    } else {
        flush
    }
}

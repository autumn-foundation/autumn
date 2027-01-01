//! The JSON log's way to stdout.
//!
//! A `write` for each log line is a large part of the cost of a small request:
//! the worker thread makes the system call, wakes the reader of the pipe, and
//! holds the process-wide stdout lock while it does. While the server accepts
//! requests, lines are therefore collected and one thread writes them, at most
//! [`LINGER`] later.
//!
//! - Lines keep their order, and none is dropped. When [`MAX_PENDING_BYTES`]
//!   are waiting, the caller writes them itself, so a reader that stops
//!   reading still slows the app down and does not grow its memory.
//! - A `WARN` or `ERROR` line is written before the log call returns, and so is
//!   every line before it. So the reason for an exit is never lost.
//! - Before the server accepts requests, and from the moment shutdown begins,
//!   every line is written at once.
//!
//! A process that is killed or calls `std::process::exit` can lose the `INFO`
//! lines of its last [`LINGER`].
//! `log.buffered = false` writes every line at once.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tracing::{Level, Metadata};
use tracing_subscriber::fmt::MakeWriter;

/// How long the first line of a batch waits for more lines.
const LINGER: Duration = Duration::from_millis(5);

/// The most bytes that wait for the writer thread.
const MAX_PENDING_BYTES: usize = 1024 * 1024;

static STDOUT: LineOutput<Stdout> = LineOutput::new(Stdout);

/// Whether `log.buffered` allows batches in this process.
static BATCHES_ALLOWED: AtomicBool = AtomicBool::new(false);

/// The writer for the JSON layer. `buffered` is `log.buffered`.
pub fn stdout(buffered: bool) -> StdoutLines {
    BATCHES_ALLOWED.store(buffered, Ordering::Relaxed);
    StdoutLines
}

/// Collect lines until the guard is dropped or [`stop_batches`] is called.
///
/// Does nothing unless the JSON layer is installed with `log.buffered`.
pub fn batch_while_serving() -> Batches {
    if BATCHES_ALLOWED.load(Ordering::Relaxed) {
        STDOUT.start(LINGER);
    }
    Batches
}

/// Write what is waiting, and write every later line at once.
pub fn stop_batches() {
    STDOUT.stop();
}

/// Ends the batches when dropped. See [`batch_while_serving`].
#[must_use]
#[derive(Debug)]
pub struct Batches;

impl Drop for Batches {
    fn drop(&mut self) {
        stop_batches();
    }
}

/// `io::stdout()`, as a value that a `static` can hold.
struct Stdout;

impl Write for Stdout {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        io::stdout().write(bytes)
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        io::stdout().write_all(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stdout().flush()
    }
}

/// Lines on their way to `W`.
struct LineOutput<W> {
    pending: Mutex<Pending>,
    /// Signalled when a line starts a batch, and when batches stop.
    changed: Condvar,
    /// Locked before `pending` by everyone who writes, so lines go out in the
    /// order in which they came in.
    sink: Mutex<Sink<W>>,
}

struct Pending {
    bytes: Vec<u8>,
    batching: bool,
}

struct Sink<W> {
    out: W,
    /// The batch being written. It swaps places with `Pending::bytes`, so
    /// neither buffer is allocated again.
    batch: Vec<u8>,
}

/// A panic while a lock is held leaves only whole lines behind it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<W: Write> LineOutput<W> {
    const fn new(out: W) -> Self {
        Self {
            pending: Mutex::new(Pending {
                bytes: Vec::new(),
                batching: false,
            }),
            changed: Condvar::new(),
            sink: Mutex::new(Sink {
                out,
                batch: Vec::new(),
            }),
        }
    }

    /// Queue `line` if it can wait, else write it after all lines before it.
    fn push(&self, line: &[u8], can_wait: bool) -> io::Result<()> {
        if can_wait {
            let mut pending = lock(&self.pending);
            if pending.batching && pending.bytes.len() + line.len() <= MAX_PENDING_BYTES {
                let starts_batch = pending.bytes.is_empty();
                pending.bytes.extend_from_slice(line);
                drop(pending);
                if starts_batch {
                    self.changed.notify_one();
                }
                return Ok(());
            }
        }
        self.write_pending_and(line)
    }

    #[allow(
        clippy::significant_drop_tightening,
        reason = "the lock is held to the end: it is what keeps lines in order"
    )]
    fn write_pending_and(&self, line: &[u8]) -> io::Result<()> {
        let mut sink = lock(&self.sink);
        let Sink { out, batch } = &mut *sink;
        std::mem::swap(&mut lock(&self.pending).bytes, batch);
        let written = if batch.is_empty() {
            Ok(())
        } else {
            out.write_all(batch)
        };
        batch.clear();
        written?;
        if !line.is_empty() {
            out.write_all(line)?;
        }
        out.flush()
    }

    /// Write batches until they stop. The body of the writer thread.
    fn write_batches(&self, linger: Duration) {
        loop {
            let mut pending = lock(&self.pending);
            while pending.bytes.is_empty() {
                if !pending.batching {
                    return;
                }
                pending = self
                    .changed
                    .wait(pending)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if pending.batching {
                // An early wake only makes this batch smaller.
                pending = self
                    .changed
                    .wait_timeout(pending, linger)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            drop(pending);
            // As in the stock layer, a line that stdout does not take is lost.
            let _ = self.write_pending_and(&[]);
        }
    }

    fn stop(&self) {
        lock(&self.pending).batching = false;
        self.changed.notify_all();
        let _ = self.write_pending_and(&[]);
    }
}

impl<W: Write + Send + 'static> LineOutput<W> {
    fn start(&'static self, linger: Duration) {
        if std::mem::replace(&mut lock(&self.pending).batching, true) {
            return;
        }
        let thread = std::thread::Builder::new()
            .name("autumn-log".to_owned())
            .spawn(move || self.write_batches(linger));
        if thread.is_err() {
            // With no thread to write them, lines must not wait.
            self.stop();
        }
    }
}

/// The [`MakeWriter`] of the JSON layer.
#[derive(Clone, Copy, Debug)]
pub struct StdoutLines;

impl MakeWriter<'_> for StdoutLines {
    type Writer = StdoutLine;

    fn make_writer(&self) -> StdoutLine {
        StdoutLine { can_wait: false }
    }

    fn make_writer_for(&self, meta: &Metadata<'_>) -> StdoutLine {
        StdoutLine {
            can_wait: can_wait(*meta.level()),
        }
    }
}

fn can_wait(level: Level) -> bool {
    level > Level::WARN
}

/// Writes one log line to stdout. The layer gives it the whole line at once.
#[derive(Debug)]
pub struct StdoutLine {
    can_wait: bool,
}

impl Write for StdoutLine {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        STDOUT.push(line, self.can_wait).map(|()| line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        STDOUT.write_pending_and(&[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::mpsc;

    /// Far longer than any test: a batch then goes out only for another reason.
    const NEVER: Duration = Duration::from_secs(3600);

    /// Records each `write_all` as one entry.
    #[derive(Clone, Default)]
    struct Writes(Arc<Mutex<Vec<String>>>);

    impl Writes {
        fn all(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }

        fn text(&self) -> String {
            self.all().concat()
        }
    }

    impl Write for Writes {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let text = String::from_utf8(bytes.to_vec()).unwrap();
            self.0.lock().unwrap().push(text);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn output() -> (&'static LineOutput<Writes>, Writes) {
        let writes = Writes::default();
        let output = Box::leak(Box::new(LineOutput::new(writes.clone())));
        (output, writes)
    }

    #[test]
    fn only_lines_below_warn_wait() {
        assert!(!can_wait(Level::ERROR));
        assert!(!can_wait(Level::WARN));
        assert!(can_wait(Level::INFO));
        assert!(can_wait(Level::DEBUG));
        assert!(can_wait(Level::TRACE));
    }

    #[test]
    fn a_line_is_written_at_once_when_not_batching() {
        let (output, writes) = output();
        output.push(b"a\n", true).unwrap();
        assert_eq!(writes.all(), ["a\n"]);
    }

    #[test]
    fn a_line_that_cannot_wait_takes_the_waiting_lines_with_it() {
        let (output, writes) = output();
        output.start(NEVER);
        output.push(b"info 1\n", true).unwrap();
        output.push(b"info 2\n", true).unwrap();
        assert!(writes.all().is_empty());
        output.push(b"error\n", false).unwrap();
        assert_eq!(writes.text(), "info 1\ninfo 2\nerror\n");
        output.stop();
    }

    #[test]
    fn stop_writes_the_waiting_lines_and_later_lines_go_out_at_once() {
        let (output, writes) = output();
        output.start(NEVER);
        output.push(b"waiting\n", true).unwrap();
        output.stop();
        assert_eq!(writes.text(), "waiting\n");
        output.push(b"later\n", true).unwrap();
        assert_eq!(writes.text(), "waiting\nlater\n");
    }

    #[test]
    fn the_thread_writes_a_quiet_line_after_the_linger() {
        struct Notify(mpsc::Sender<String>);
        impl Write for Notify {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                let _ = self.0.send(String::from_utf8(bytes.to_vec()).unwrap());
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let (sender, written) = mpsc::channel();
        let output: &'static LineOutput<Notify> =
            Box::leak(Box::new(LineOutput::new(Notify(sender))));
        output.start(Duration::from_millis(1));
        // Two lines, one after the other: the thread must also see the second
        // batch after it slept.
        for line in ["first\n", "second\n"] {
            output.push(line.as_bytes(), true).unwrap();
            let got = written.recv_timeout(Duration::from_secs(30));
            assert_eq!(got.as_deref(), Ok(line));
        }
        output.stop();
    }

    #[test]
    fn a_full_queue_is_written_by_the_caller() {
        let (output, writes) = output();
        output.start(NEVER);
        let half = vec![b'x'; MAX_PENDING_BYTES / 2];
        output.push(&half, true).unwrap();
        output.push(&half, true).unwrap();
        assert!(writes.all().is_empty());
        output.push(b"one more\n", true).unwrap();
        let text = writes.text();
        assert_eq!(text.len(), 2 * half.len() + "one more\n".len());
        assert!(text.ends_with("one more\n"));
        output.stop();
    }

    #[test]
    fn no_line_is_lost_and_each_thread_keeps_its_order() {
        const THREADS: usize = 4;
        const LINES: usize = 2_000;
        let (output, writes) = output();
        output.start(Duration::from_micros(50));
        std::thread::scope(|scope| {
            for thread in 0..THREADS {
                scope.spawn(move || {
                    for line in 0..LINES {
                        let text = format!("{thread} {line}\n");
                        output.push(text.as_bytes(), line % 97 != 0).unwrap();
                    }
                });
            }
        });
        output.stop();

        let text = writes.text();
        let mut next = [0; THREADS];
        for line in text.lines() {
            let (thread, number) = line.split_once(' ').unwrap();
            let next = &mut next[thread.parse::<usize>().unwrap()];
            assert_eq!(number.parse::<usize>().unwrap(), *next);
            *next += 1;
        }
        assert_eq!(next, [LINES; THREADS]);
    }

    #[test]
    fn a_second_start_changes_nothing() {
        let (output, writes) = output();
        output.start(NEVER);
        output.start(NEVER);
        output.push(b"x\n", true).unwrap();
        output.stop();
        assert_eq!(writes.text(), "x\n");
    }
}

//! The non-blocking line writer: log lines go into a bounded queue (lines and bytes) drained by one
//! std thread into a sink (buffered stderr in production). A full queue drops the line and counts it,
//! so a slow log collector never blocks a tokio worker: observability chooses availability over
//! completeness. The drain thread writes one notice (the caller's `notice` text, `ZN-V904` in the
//! server) at most once per [`NOTICE_EVERY`] while lines are being dropped.
//!
//! The queue and the drain thread swap two deques, each made with room for [`PREALLOCATED`] lines (or
//! the queue's bound when lower), so in steady state queuing a line allocates nothing beyond the line
//! itself: a deque grows only when a backlog is longer than it has ever been.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::error::ObsError;

/// Most lines a queue may be set to hold.
pub const MAX_LINES: usize = 1 << 20;
/// Most bytes a queue may be set to hold.
pub const MAX_BYTES: usize = 1 << 30;
/// Least bytes a queue may be set to hold (one long line fits).
pub const MIN_BYTES: usize = 1 << 16;
/// How often, at most, the drop notice is written.
pub const NOTICE_EVERY: Duration = Duration::from_secs(10);
/// Lines each of the two deques has room for from the start (fewer when the queue holds fewer).
pub const PREALLOCATED: usize = 1024;

/// Writes the drop notice for `n` lines dropped since the last one.
pub type Notice = fn(u64) -> Vec<u8>;

struct State {
    lines: VecDeque<Vec<u8>>,
    bytes: usize,
    writing: bool,
    stop: bool,
}

struct Shared {
    state: Mutex<State>,
    ready: Condvar,
    idle: Condvar,
    max_lines: usize,
    max_bytes: usize,
    dropped: AtomicU64,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A bounded line queue. Cheap to clone; clones share the queue.
#[derive(Clone)]
pub struct LineQueue {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for LineQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LineQueue")
            .field("max_lines", &self.shared.max_lines)
            .field("max_bytes", &self.shared.max_bytes)
            .field("dropped", &self.dropped())
            .finish_non_exhaustive()
    }
}

impl LineQueue {
    /// A queue of at most `lines` lines (1 to [`MAX_LINES`]) and `bytes` bytes ([`MIN_BYTES`] to
    /// [`MAX_BYTES`]). Nothing is written until [`LineQueue::drain`] starts.
    ///
    /// # Errors
    /// `ZN-V901` for a bound outside its range.
    pub fn new(lines: usize, bytes: usize) -> Result<Self, ObsError> {
        if !(1..=MAX_LINES).contains(&lines) {
            return Err(ObsError::Settings(format!(
                "log queue lines {lines}: expected 1 to {MAX_LINES}"
            )));
        }
        if !(MIN_BYTES..=MAX_BYTES).contains(&bytes) {
            return Err(ObsError::Settings(format!(
                "log queue bytes {bytes}: expected {MIN_BYTES} to {MAX_BYTES}"
            )));
        }
        Ok(Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    lines: VecDeque::with_capacity(lines.min(PREALLOCATED)),
                    bytes: 0,
                    writing: false,
                    stop: false,
                }),
                ready: Condvar::new(),
                idle: Condvar::new(),
                max_lines: lines,
                max_bytes: bytes,
                dropped: AtomicU64::new(0),
            }),
        })
    }

    /// Queues `line`; `false` (and counted) when the queue is full or closed. Callers that do not
    /// care which find the drop in [`LineQueue::dropped`].
    #[allow(clippy::must_use_candidate)]
    pub fn push(&self, line: Vec<u8>) -> bool {
        let mut state = self.shared.lock();
        if state.stop
            || state.lines.len() >= self.shared.max_lines
            || state.bytes.saturating_add(line.len()) > self.shared.max_bytes
        {
            drop(state);
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        state.bytes += line.len();
        state.lines.push_back(line);
        drop(state);
        self.shared.ready.notify_one();
        true
    }

    /// Lines dropped since start.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    /// Lines waiting now.
    #[must_use]
    pub fn len(&self) -> usize {
        self.shared.lock().lines.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Waits at most `wait` until every queued line is written; `true` when it was.
    #[must_use]
    pub fn flush(&self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        let mut state = self.shared.lock();
        while !state.lines.is_empty() || state.writing {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .shared
                .idle
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }

    /// Refuses new lines, then waits at most `wait` for the queued ones and ends the drain thread.
    #[must_use]
    pub fn close(&self, wait: Duration) -> bool {
        self.shared.lock().stop = true;
        self.shared.ready.notify_all();
        self.flush(wait)
    }

    /// Starts the one thread that writes queued lines into `sink`.
    ///
    /// # Errors
    /// The operating system's error when the thread cannot start.
    pub fn drain(
        &self,
        sink: Box<dyn Write + Send>,
        notice: Notice,
    ) -> std::io::Result<JoinHandle<()>> {
        let shared = self.shared.clone();
        std::thread::Builder::new()
            .name("zn-log".into())
            .spawn(move || run(&shared, sink, notice))
    }
}

fn run(shared: &Shared, mut sink: Box<dyn Write + Send>, notice: Notice) {
    // Swapped with the queue's deque each round, so neither is ever made again.
    let mut batch: VecDeque<Vec<u8>> = VecDeque::with_capacity(shared.max_lines.min(PREALLOCATED));
    let mut reported = 0u64;
    let mut last_notice: Option<Instant> = None;
    let due = |reported: u64, last: Option<Instant>| {
        shared.dropped.load(Ordering::Relaxed) > reported
            && last.is_none_or(|t| t.elapsed() >= NOTICE_EVERY)
    };
    loop {
        let mut state = shared.lock();
        while state.lines.is_empty() && !state.stop && !due(reported, last_notice) {
            // Wakes at least once per notice period, so drops are reported while nothing else is
            // written.
            state = shared
                .ready
                .wait_timeout(state, NOTICE_EVERY)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        std::mem::swap(&mut batch, &mut state.lines);
        state.bytes = 0;
        state.writing = true;
        let stop = state.stop;
        drop(state);
        // A sink that fails loses the line, like a full queue; there is nowhere else to report it.
        for line in batch.drain(..) {
            let _ = sink.write_all(&line);
        }
        let dropped = shared.dropped.load(Ordering::Relaxed);
        if due(reported, last_notice) {
            let _ = sink.write_all(&notice(dropped - reported));
            reported = dropped;
            last_notice = Some(Instant::now());
        }
        let _ = sink.flush();
        let mut state = shared.lock();
        state.writing = false;
        let done = stop && state.lines.is_empty();
        drop(state);
        shared.idle.notify_all();
        if done {
            return;
        }
    }
}

/// A sink that keeps what is written, for tests: clones share the bytes.
#[derive(Debug, Clone, Default)]
pub struct Memory(Arc<Mutex<Vec<u8>>>);

impl Memory {
    /// Everything written so far, as text (lossy).
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    }
}

impl Write for Memory {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(n: u64) -> Vec<u8> {
        format!("dropped {n}\n").into_bytes()
    }

    #[test]
    fn bounds_are_checked() {
        for (lines, bytes) in [
            (0, MIN_BYTES),
            (MAX_LINES + 1, MIN_BYTES),
            (1, MIN_BYTES - 1),
            (1, MAX_BYTES + 1),
        ] {
            let e = LineQueue::new(lines, bytes).err();
            assert_eq!(e.map(|e| e.code()), Some("ZN-V901"), "{lines} {bytes}");
        }
        assert!(LineQueue::new(1, MIN_BYTES).is_ok());
        assert!(LineQueue::new(MAX_LINES, MAX_BYTES).is_ok());
    }

    #[test]
    fn lines_stop_at_their_limit_and_drops_are_counted() -> Result<(), ObsError> {
        let q = LineQueue::new(2, MIN_BYTES)?;
        assert!(q.push(b"a\n".to_vec()));
        assert!(q.push(b"b\n".to_vec()));
        assert!(!q.push(b"c\n".to_vec()), "one above the line limit");
        assert_eq!((q.len(), q.dropped()), (2, 1));
        let sink = Memory::default();
        let thread = q.drain(Box::new(sink.clone()), notice);
        assert!(thread.is_ok());
        assert!(q.flush(Duration::from_secs(5)));
        assert_eq!(sink.text(), "a\nb\ndropped 1\n");
        assert!(q.is_empty());
        Ok(())
    }

    #[test]
    fn bytes_stop_at_their_limit() -> Result<(), ObsError> {
        let q = LineQueue::new(10, MIN_BYTES)?;
        assert!(q.push(vec![b'x'; MIN_BYTES - 1]));
        assert!(q.push(vec![b'y'; 1]), "exactly at the byte limit");
        assert!(!q.push(vec![b'z'; 1]), "one above");
        assert_eq!(q.dropped(), 1);
        let big = LineQueue::new(10, MIN_BYTES)?;
        assert!(
            !big.push(vec![b'x'; MIN_BYTES + 1]),
            "a line larger than the queue"
        );
        Ok(())
    }

    #[test]
    fn the_deques_keep_their_room_so_steady_state_allocates_nothing() -> Result<(), ObsError> {
        let q = LineQueue::new(MAX_LINES, MAX_BYTES)?;
        let room = || q.shared.lock().lines.capacity();
        assert!(room() >= PREALLOCATED);
        let sink = Memory::default();
        let thread = q.drain(Box::new(sink.clone()), notice).ok();
        for round in 0..3 {
            for _ in 0..10 {
                assert!(q.push(b"x\n".to_vec()));
            }
            assert!(q.flush(Duration::from_secs(5)));
            assert!(
                room() >= PREALLOCATED,
                "round {round}: a deque was made again"
            );
        }
        assert_eq!(sink.text(), "x\n".repeat(30));
        assert!(q.close(Duration::from_secs(5)));
        assert_eq!(thread.map(JoinHandle::join).map(|r| r.is_ok()), Some(true));
        let small = LineQueue::new(4, MIN_BYTES)?;
        assert!(
            small.shared.lock().lines.capacity() < PREALLOCATED,
            "bounded by the queue"
        );
        Ok(())
    }

    #[test]
    fn flush_is_bounded_and_close_ends_the_thread() -> Result<(), ObsError> {
        let q = LineQueue::new(4, MIN_BYTES)?;
        assert!(q.push(b"a\n".to_vec()));
        // No drain thread: the flush gives up at its bound.
        let started = Instant::now();
        assert!(!q.flush(Duration::from_millis(50)));
        assert!(started.elapsed() < Duration::from_secs(2));
        let sink = Memory::default();
        let thread = q.drain(Box::new(sink.clone()), notice).ok();
        assert!(q.close(Duration::from_secs(5)));
        // The thread ends before the late line: `close` returns once the queue is idle, and a drain
        // thread still finishing its last round would report the refused line as a drop.
        assert_eq!(thread.map(JoinHandle::join).map(|r| r.is_ok()), Some(true));
        assert!(!q.push(b"late\n".to_vec()), "a closed queue refuses lines");
        assert_eq!(sink.text(), "a\n");
        assert!(format!("{q:?}").contains("dropped: 1"));
        Ok(())
    }
}

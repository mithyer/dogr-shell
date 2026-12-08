//! The writer queue shared by the adapters: encoded frames waiting for one writer thread, bounded by bytes, and the
//! bounded join of a thread. Moved here from the herdr connection so that the Rex adapter uses the same queue.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The frames waiting for the writer thread, bounded by bytes.
pub(crate) struct WriterQueue {
    /// The queue and its flag.
    state: Mutex<QueueState>,
    /// Wakes the writer thread.
    wake: Condvar,
    /// How many bytes an ordinary frame may add to.
    limit: usize,
}

/// The queue's content.
struct QueueState {
    /// Encoded frames in the order they go out.
    items: VecDeque<Vec<u8>>,
    /// Their total size.
    bytes: usize,
    /// Set when the connection ends; the queue is then empty and stays so.
    closed: bool,
}

/// Why a frame could not be queued.
pub(crate) enum PushError {
    /// The queue holds its limit.
    Full,
    /// The connection ended.
    Closed,
}

impl WriterQueue {
    /// Makes an empty queue.
    ///
    /// # Parameters
    /// - `limit`: the byte limit for ordinary frames.
    pub(crate) fn new(limit: usize) -> Self {
        WriterQueue {
            state: Mutex::new(QueueState {
                items: VecDeque::new(),
                bytes: 0,
                closed: false,
            }),
            wake: Condvar::new(),
            limit,
        }
    }

    /// Adds several encoded frames together: all of them or, when they do not fit, none (an input must never be
    /// queued in half).
    ///
    /// # Parameters
    /// - `frames`: the encoded frames, in the order they go out.
    // Only the herdr-core attachments queue several frames at once; a build with the `rex` feature alone has no caller.
    #[cfg_attr(not(feature = "herdr"), allow(dead_code))]
    pub(crate) fn push_all(&self, frames: Vec<Vec<u8>>) -> Result<(), PushError> {
        let total: usize = frames.iter().map(Vec::len).sum();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return Err(PushError::Closed);
        }
        if state.bytes.saturating_add(total) > self.limit {
            return Err(PushError::Full);
        }
        state.bytes += total;
        state.items.extend(frames);
        self.wake.notify_one();
        Ok(())
    }

    /// Adds one encoded frame.
    ///
    /// # Parameters
    /// - `frame`: the bytes.
    /// - `force`: add it even when the queue is full. Used for small control frames (credit, close, hello) that
    ///   must not be lost because a large input is waiting; their number is bounded by what was received.
    pub(crate) fn push(&self, frame: Vec<u8>, force: bool) -> Result<(), PushError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return Err(PushError::Closed);
        }
        if !force && state.bytes.saturating_add(frame.len()) > self.limit {
            return Err(PushError::Full);
        }
        state.bytes += frame.len();
        state.items.push_back(frame);
        self.wake.notify_one();
        Ok(())
    }

    /// Waits for the next frame; `None` once the queue is closed.
    pub(crate) fn pop(&self) -> Option<Vec<u8>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if state.closed {
                return None;
            }
            if let Some(frame) = state.items.pop_front() {
                state.bytes -= frame.len();
                return Some(frame);
            }
            state = self.wake.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Whether no frame is waiting. A frame the writer thread has taken but not yet written is not counted.
    // Only the Rex data streams ask this; a build with the `herdr` feature alone has no caller.
    #[cfg_attr(not(feature = "rex"), allow(dead_code))]
    pub(crate) fn is_empty(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .is_empty()
    }

    /// Closes the queue and drops what was waiting: the transport is being shut down anyway.
    pub(crate) fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        state.items.clear();
        state.bytes = 0;
        self.wake.notify_all();
    }
}

/// Waits for a thread to end, but not longer than `wait`.
///
/// # Parameters
/// - `handle`: the thread.
/// - `wait`: the longest wait.
///
/// # Returns
/// Whether the thread ended in time. A thread that did not is left running; it ends by itself once its blocking
/// call returns.
pub(crate) fn join_bounded(handle: JoinHandle<()>, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    handle.join().is_ok()
}

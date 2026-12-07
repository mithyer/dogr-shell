//! Resource limits (design section 7.3).
//!
//! Every limit is a field of [`Limits`] and is checked before memory is allocated, with checked arithmetic.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Which limit was exceeded. Carried by errors and by the end of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    /// One frame's payload (herdr: the protocol's own maximum is 16 MiB).
    FramePayload,
    /// One line of the hello reply or of an event stream.
    Line,
    /// Calls waiting for a reply on one connection.
    PendingCalls,
    /// Bytes waiting in the writer queue of a connection.
    WriterQueue,
    /// Bytes received on a stream and not yet acknowledged by the consumer (D12).
    InFlightBytes,
    /// A whole file upload.
    UploadBytes,
    /// Terminal records (or machines) a stream or a list describes.
    Records,
}

/// The limits of one connection. [`Limits::default`] holds the values the desktop works with today.
// TEST:herdr_wire[limits_are_checked_before_allocating]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// The largest frame payload that is read or written. herdr-core refuses more than 16 MiB itself.
    pub frame_payload: usize,
    /// The largest line (the hello reply, one event line, a child's error output line).
    pub line_bytes: usize,
    /// How many calls may wait for a reply at once.
    pub pending_calls: usize,
    /// How many bytes may wait in the writer queue before a send fails with `LimitExceeded`.
    pub writer_queue_bytes: usize,
    /// How much of a child process's error output is kept for the error message.
    pub diagnostic_bytes: usize,
    /// How long a call waits when the caller gave no timeout of its own.
    pub call_timeout: Duration,
    /// How long the whole startup (spawn, hello reply) may take.
    pub handshake_timeout: Duration,
    /// How long `close` waits for each of its threads before it reports them as abandoned.
    pub join_wait: Duration,
    /// The largest file `put_file` accepts in one call. herdr-core itself refuses more than 8 MiB.
    pub upload_bytes: usize,
    /// The most terminal records an event stream or a list may describe.
    pub records: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            frame_payload: 16 << 20,
            line_bytes: 1 << 20,
            pending_calls: 256,
            writer_queue_bytes: 64 << 20,
            diagnostic_bytes: 64 << 10,
            call_timeout: Duration::from_secs(10),
            handshake_timeout: Duration::from_secs(10),
            join_wait: Duration::from_secs(2),
            upload_bytes: 8 << 20,
            records: 20_000,
        }
    }
}

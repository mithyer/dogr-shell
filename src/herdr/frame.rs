//! The frames of herdr-core's framed mode (`schema/README.md`, "Framed mode").
//!
//! Every frame is `[channel u32 LE][kind u8][len u32 LE][payload]`. The payload is at most 16 MiB; the limit is
//! checked when a frame is read, before anything is allocated for it, and when one is written.
//!
//! DOGR: the layout and the kind numbers come from herdr-app `src/hc.rs` at 2d1464e (Apache-2.0, see NOTICE). The
//! length check and the incremental read are new.

use std::io::{self, BufRead, Read};

/// The size of the fixed header in bytes.
pub const HEADER: usize = 9;

/// Frame kinds.
pub mod kind {
    /// Channel 0: one JSON-RPC message; other channels: stream bytes.
    pub const DATA: u8 = 0;
    /// A `u32` LE count of bytes the receiver consumed.
    pub const CREDIT: u8 = 1;
    /// The channel is over; from the core it carries a JSON reason.
    pub const CLOSE: u8 = 2;
    /// `u16` LE columns, `u16` LE rows.
    pub const RESIZE: u8 = 3;
    /// One byte: 1 focus gained, 0 focus lost.
    pub const FOCUS: u8 = 4;
    /// JSON display facts.
    pub const FACTS: u8 = 5;
    /// Terminal-generated reply bytes (not human activity).
    pub const AUTOMATIC_INPUT: u8 = 6;
    /// `u16` LE columns, `u16` LE rows, flags (`bit 0`: this viewer leads).
    pub const SIZE_CONTROL: u8 = 7;
}

/// One frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// The channel; 0 carries JSON-RPC.
    pub channel: u32,
    /// The kind, see [`kind`].
    pub kind: u8,
    /// The payload.
    pub payload: Vec<u8>,
}

/// Why a frame could not be read or written.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug)]
#[non_exhaustive]
pub enum FrameError {
    /// The stream failed.
    Io(io::Error),
    /// The header names a payload above the limit (nothing was allocated for it).
    TooLarge {
        /// The length the header names.
        len: u64,
    },
    /// The stream ended inside a frame.
    Truncated,
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::Io(e) => write!(f, "stream error: {}", e.kind()),
            FrameError::TooLarge { len } => write!(f, "a frame of {len} bytes is over the limit"),
            FrameError::Truncated => f.write_str("the stream ended inside a frame"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Builds the bytes of one frame.
///
/// # Parameters
/// - `channel`: the channel.
/// - `kind`: the frame kind.
/// - `payload`: the payload.
/// - `max`: the largest payload accepted.
///
/// # Errors
/// [`FrameError::TooLarge`] when the payload is over `max` (or does not fit the header's `u32`).
// TEST:herdr_wire[frames_round_trip_and_refuse_oversize]
pub fn encode(channel: u32, kind: u8, payload: &[u8], max: usize) -> Result<Vec<u8>, FrameError> {
    if payload.len() > max || u32::try_from(payload.len()).is_err() {
        return Err(FrameError::TooLarge {
            len: payload.len() as u64,
        });
    }
    let mut out = Vec::with_capacity(HEADER + payload.len());
    out.extend_from_slice(&channel.to_le_bytes());
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Reads one line of plain mode (the hello reply), without its line break.
///
/// The line is refused as soon as it passes `max` bytes, so a stream that never sends a line break cannot make the
/// buffer grow.
///
/// # Parameters
/// - `reader`: the buffered stream. Bytes after the line stay in its buffer, so the same reader goes on with frames.
/// - `max`: the longest line accepted, not counting the line break.
///
/// # Returns
/// `Ok(None)` when the stream ended cleanly before any byte, `Ok(Some(line))` otherwise.
///
/// # Errors
/// [`FrameError::TooLarge`] for a line over the limit, [`FrameError::Truncated`] when the stream ends inside the
/// line, [`FrameError::Io`] for any other failure.
// TEST:herdr_wire[hello_line_is_read_with_a_limit]
pub fn read_line(reader: &mut impl BufRead, max: usize) -> Result<Option<Vec<u8>>, FrameError> {
    let mut line = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Ok(buffer) => buffer,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(FrameError::Io(e)),
        };
        if available.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Err(FrameError::Truncated)
            };
        }
        let (take, found) = match available.iter().position(|b| *b == b'\n') {
            Some(i) => (i, true),
            None => (available.len(), false),
        };
        if line.len() + take > max {
            return Err(FrameError::TooLarge {
                len: (line.len() + take) as u64,
            });
        }
        line.extend_from_slice(&available[..take]);
        reader.consume(take + usize::from(found));
        if found {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(line));
        }
    }
}

/// Reads one frame.
///
/// The payload buffer grows as bytes arrive, so a header that promises a large payload which never comes does not
/// allocate it.
///
/// # Parameters
/// - `reader`: the stream.
/// - `max`: the largest payload accepted.
///
/// # Returns
/// `Ok(None)` when the stream ended cleanly before a header, `Ok(Some(frame))` otherwise.
///
/// # Errors
/// [`FrameError::TooLarge`] for a header over the limit, [`FrameError::Truncated`] for a stream that ends inside a
/// frame, [`FrameError::Io`] for any other failure.
// TEST:herdr_wire[frames_round_trip_and_refuse_oversize]
pub fn read_frame(reader: &mut impl Read, max: usize) -> Result<Option<Frame>, FrameError> {
    let mut header = [0u8; HEADER];
    let mut got = 0;
    while got < HEADER {
        match reader.read(&mut header[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(FrameError::Truncated),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(FrameError::Io(e)),
        }
    }
    let channel = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let len = u32::from_le_bytes([header[5], header[6], header[7], header[8]]) as usize;
    if len > max {
        return Err(FrameError::TooLarge { len: len as u64 });
    }
    let mut payload = Vec::new();
    match reader.take(len as u64).read_to_end(&mut payload) {
        Ok(n) if n == len => Ok(Some(Frame {
            channel,
            kind: header[4],
            payload,
        })),
        Ok(_) => Err(FrameError::Truncated),
        Err(e) => Err(FrameError::Io(e)),
    }
}

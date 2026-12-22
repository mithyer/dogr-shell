//! One framed connection to herdr-core (design sections 3, 6 and 7).
//!
//! A connection owns two threads: a reader that parses frames and routes them, and a writer that drains a bounded
//! queue onto the transport. Callers never touch the transport. Every wait has a limit: a call waits for its
//! deadline or its cancel token, a stream holds at most its byte budget (see `channel.rs`), and `close` joins its
//! threads with a bounded wait.
//!
//! DOGR: the thread layout and the request framing come from herdr-app `src/hc.rs` at 2d1464e (Apache-2.0, see
//! NOTICE). The limits, the cancel token, the outcome rules for lost replies and the bounded close are new.

use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::channel::{
    Channel, ChannelConfig, ChannelCore, ChannelEnd, ChannelItem, MAX_PENDING_RESIZES, Sink,
    SizeStart,
};
use super::errors::rpc_error;
use super::frame::{self, Frame, FrameError, kind};
use crate::cancel::{CallOptions, CancelToken};
use crate::error::{ActionRequired, Error, ErrorKind};
use crate::limits::{LimitKind, Limits};
use crate::model::{BackendInfo, BackendKind, Capability, CapabilityScope, ScopedCapability};
use crate::queue::{PushError, WriterQueue, join_bounded};
use crate::transport::{Closer, Transport, TransportParts};

/// The first thing sent on every connection: plain mode, one line. The core's reply switches both sides to frames.
const HELLO_LINE: &[u8] =
    b"{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"hello\",\"params\":{\"framed\":true}}\n";

/// How often a waiting call looks at its cancel token.
const SLICE: Duration = Duration::from_millis(25);

/// Why a connection ended.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CloseReason {
    /// The caller closed it (or dropped the last handle).
    Local,
    /// The stream ended or failed under the reader: the core went away.
    Lost,
    /// Writing to the core failed.
    WriterFailed,
    /// The core broke the protocol; the text holds no secrets.
    Protocol(String),
    /// A limit was exceeded.
    LimitExceeded(LimitKind),
}

/// Whether a connection can still be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    /// The handshake is done and the connection works.
    Ready,
    /// The connection ended; nothing can be sent.
    Closed(CloseReason),
}

/// What [`Connection::close`] could stop in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloseReport {
    /// The reader thread ended within the limit.
    pub reader_joined: bool,
    /// The writer thread ended within the limit.
    pub writer_joined: bool,
}

/// How a connection is opened.
#[derive(Debug, Clone, Default)]
pub struct OpenOptions {
    /// The limits of the connection.
    pub limits: Limits,
    /// Stops the startup when cancelled; the attempt then fails with `Cancelled`.
    pub cancel: Option<CancelToken>,
}

/// What became of one frame of a stream.
enum Delivery {
    /// Delivered or ignored.
    Done,
    /// The core closed the channel, with this reason.
    Ended(Value),
    /// The channel went past its budget: it is ended and the core is told to close it.
    OverLimit,
    /// The consumer dropped its end: the core is told to close the channel.
    ConsumerGone,
}

/// What the reader hands to a waiting call.
enum Reply {
    /// The result of an ordinary call.
    Result(Value),
    /// The result of a call that opened a channel, and the channel's receiving end.
    Opened(Value, ChannelCore),
    /// The core answered with an error object.
    Rpc(Value),
    /// The core's answer could not be used (for example, no channel number); the text holds no secrets.
    Invalid(String),
    /// The connection ended before the answer came.
    Failed(CloseReason),
}

/// A call waiting for its reply.
struct Pending {
    /// Where the reply goes.
    tx: Sender<Reply>,
    /// The method, for messages.
    method: String,
    /// Set when the call opens a channel: how to open it, plus how the size tracking starts when `size_control` is
    /// requested.
    open: Option<(ChannelConfig, Option<SizeStart>)>,
    /// The caller stopped waiting. A channel the reply opens is closed again at once.
    abandoned: bool,
}

/// What the reader and the callers share under one lock.
struct State {
    /// Set once; never cleared.
    closed: Option<CloseReason>,
    /// Calls waiting for a reply, by request id.
    pending: HashMap<u64, Pending>,
    /// Open channels, by channel number.
    channels: HashMap<u32, Sink>,
}

impl State {
    /// Ends one channel: removes it, marks it detached and tells its consumer.
    ///
    /// # Parameters
    /// - `id`: the channel number.
    /// - `end`: why it ended.
    ///
    /// # Returns
    /// Whether the channel existed.
    fn end_channel(&mut self, id: u32, end: ChannelEnd) -> bool {
        let Some(sink) = self.channels.remove(&id) else {
            return false;
        };
        sink.flow.finish(&end);
        let _ = sink.tx.send(ChannelItem::End(end));
        true
    }
}

/// What the two threads and every handle of one connection share.
pub(crate) struct Shared {
    /// The limits.
    limits: Limits,
    /// Frames for the writer thread.
    queue: WriterQueue,
    /// Calls, channels and the closed flag.
    state: Mutex<State>,
    /// Signalled when the connection closes.
    closed_cv: Condvar,
    /// The next request id (0 is the hello).
    next_id: AtomicU64,
    /// Shuts the transport down.
    closer: Arc<dyn Closer>,
}

impl Shared {
    /// Makes the shared state of a new connection.
    ///
    /// # Parameters
    /// - `limits`: the limits.
    /// - `closer`: shuts the transport down.
    fn new(limits: Limits, closer: Arc<dyn Closer>) -> Self {
        Shared {
            queue: WriterQueue::new(limits.writer_queue_bytes),
            limits,
            state: Mutex::new(State {
                closed: None,
                pending: HashMap::new(),
                channels: HashMap::new(),
            }),
            closed_cv: Condvar::new(),
            next_id: AtomicU64::new(1),
            closer,
        }
    }

    /// Locks the state, going on after a panic of another thread: the data is plain maps.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ends the connection. Only the first call has an effect.
    ///
    /// Every waiting call is answered, every channel gets its last item, the writer queue is closed and the
    /// transport is shut down, so both threads leave their blocking calls.
    ///
    /// # Parameters
    /// - `reason`: why it ended.
    // TEST:herdr_wire[writer_failure_fails_waiting_calls_and_streams]
    fn fail(&self, reason: CloseReason) {
        let (pending, channels) = {
            let mut state = self.lock();
            if state.closed.is_some() {
                return;
            }
            state.closed = Some(reason.clone());
            (
                std::mem::take(&mut state.pending),
                std::mem::take(&mut state.channels),
            )
        };
        for (_, call) in pending {
            let _ = call.tx.send(Reply::Failed(reason.clone()));
        }
        let end = match &reason {
            CloseReason::Local => ChannelEnd::Detached,
            CloseReason::Lost | CloseReason::WriterFailed => ChannelEnd::Lost,
            CloseReason::Protocol(text) => ChannelEnd::Protocol(text.clone()),
            CloseReason::LimitExceeded(limit) => ChannelEnd::LimitExceeded(*limit),
        };
        for (_, sink) in channels {
            sink.flow.finish(&end);
            let _ = sink.tx.send(ChannelItem::End(end.clone()));
        }
        self.queue.close();
        self.closer.close();
        self.closed_cv.notify_all();
    }

    /// Why the connection ended; `Local` when it has not (the caller only asks after a failed send).
    pub(crate) fn close_reason(&self) -> CloseReason {
        self.lock().closed.clone().unwrap_or(CloseReason::Local)
    }

    /// Queues one frame.
    ///
    /// # Parameters
    /// - `channel`: the channel.
    /// - `kind`: the frame kind.
    /// - `payload`: the payload.
    ///
    /// # Errors
    /// `LimitExceeded` when the payload is over the frame limit or the writer queue is full, `Closed` (or the
    /// connection's own failure) when it ended.
    pub(crate) fn send_frame(&self, channel: u32, kind: u8, payload: &[u8]) -> Result<(), Error> {
        let frame =
            frame::encode(channel, kind, payload, self.limits.frame_payload).map_err(|_| {
                Error::new(
                    ErrorKind::LimitExceeded,
                    format!("a frame of {} bytes is over the limit", payload.len()),
                )
            })?;
        match self.queue.push(frame, false) {
            Ok(()) => Ok(()),
            Err(PushError::Full) => Err(super::channel::queue_error(self, true)),
            Err(PushError::Closed) => Err(super::channel::queue_error(self, false)),
        }
    }

    /// Queues bytes as one unit: cut into frames of at most 1 MiB that are queued together or not at all, so a
    /// large input is never half sent.
    ///
    /// # Parameters
    /// - `channel`: the channel.
    /// - `kind`: the frame kind.
    /// - `bytes`: the bytes.
    ///
    /// # Errors
    /// `LimitExceeded` when the writer queue cannot take all of it, `Closed` (or the connection's own failure) when
    /// the connection ended.
    pub(crate) fn send_frames(&self, channel: u32, kind: u8, bytes: &[u8]) -> Result<(), Error> {
        let piece = self.limits.frame_payload.clamp(1, 1 << 20);
        let mut frames = Vec::with_capacity(bytes.len() / piece + 1);
        for part in bytes.chunks(piece) {
            frames.push(
                frame::encode(channel, kind, part, self.limits.frame_payload).map_err(|_| {
                    Error::new(
                        ErrorKind::LimitExceeded,
                        format!("a frame of {} bytes is over the limit", part.len()),
                    )
                })?,
            );
        }
        match self.queue.push_all(frames) {
            Ok(()) => Ok(()),
            Err(PushError::Full) => Err(super::channel::queue_error(self, true)),
            Err(PushError::Closed) => Err(super::channel::queue_error(self, false)),
        }
    }

    /// Sends credit to the core for one channel. A closed connection is not an error here.
    ///
    /// # Parameters
    /// - `channel`: the channel.
    /// - `bytes`: how many bytes of credit.
    pub(crate) fn send_credit(&self, channel: u32, bytes: u32) {
        if let Ok(frame) = frame::encode(channel, kind::CREDIT, &bytes.to_le_bytes(), 4) {
            let _ = self.queue.push(frame, true);
        }
    }

    /// Queues a small control frame even when the queue is full; a closed connection is not an error here.
    ///
    /// # Parameters
    /// - `frame`: the encoded frame.
    pub(crate) fn send_control(&self, frame: Vec<u8>) {
        let _ = self.queue.push(frame, true);
    }

    /// Forgets a channel without telling its consumer (the consumer detached it itself).
    ///
    /// # Parameters
    /// - `id`: the channel number.
    pub(crate) fn remove_channel(&self, id: u32) {
        self.lock().channels.remove(&id);
    }

    /// Sends an empty CLOSE for a channel the library does not want any more.
    ///
    /// # Parameters
    /// - `id`: the channel number.
    fn send_close(&self, id: u32) {
        if let Ok(frame) = frame::encode(id, kind::CLOSE, &[], 0) {
            self.send_control(frame);
        }
    }

    /// Routes one frame from the core.
    ///
    /// # Parameters
    /// - `frame`: the frame.
    fn route(&self, frame: Frame) {
        if frame.channel == 0 {
            self.route_reply(&frame);
        } else {
            self.route_stream(frame);
        }
    }

    /// Hands a JSON-RPC message on channel 0 to the call that waits for it. Messages with no waiting call (late
    /// replies of calls that timed out, notifications) are dropped.
    ///
    /// # Parameters
    /// - `frame`: a frame of channel 0.
    // TEST:herdr_wire[a_late_attach_reply_closes_its_channel]
    fn route_reply(&self, frame: &Frame) {
        if frame.kind != kind::DATA {
            return;
        }
        let Ok(message) = serde_json::from_slice::<Value>(&frame.payload) else {
            return;
        };
        let Some(id) = message.get("id").and_then(Value::as_u64) else {
            return;
        };
        let mut state = self.lock();
        let Some(call) = state.pending.remove(&id) else {
            return;
        };
        let reply = if let Err(problem) = check_envelope(&message) {
            Reply::Invalid(problem.to_owned())
        } else if let Some(error) = message.get("error") {
            Reply::Rpc(error.clone())
        } else {
            // `check_envelope` has seen the field: an absent result never becomes a `null` one here.
            let result = message.get("result").cloned().unwrap_or(Value::Null);
            match call.open {
                None => Reply::Result(result),
                Some((config, size_control)) => {
                    let number = result
                        .get("channel")
                        .and_then(Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok())
                        .filter(|n| *n != 0);
                    match number {
                        None => {
                            Reply::Invalid(format!("{} returned no usable channel", call.method))
                        }
                        Some(number) if call.abandoned => {
                            // Nobody waits any more: give the channel back instead of leaving it open.
                            self.send_close(number);
                            return;
                        }
                        Some(number) if state.channels.contains_key(&number) => Reply::Invalid(
                            format!("{} returned a channel that is already open", call.method),
                        ),
                        Some(number) => {
                            let (core, sink) = ChannelCore::new(number, config);
                            // Enable `size_control` before inserting `sink` so immediate `SIZE_CONTROL` frames see it.
                            if size_control.is_some()
                                && result.get("size_control").and_then(Value::as_bool) == Some(true)
                            {
                                sink.flow.configure_size_control(size_control);
                            }
                            state.channels.insert(number, sink);
                            Reply::Opened(result, core)
                        }
                    }
                }
            }
        };
        // Sent while the lock is held: a caller that finds its call gone under the lock knows the reply is
        // already in its queue.
        if let Err(mpsc::SendError(Reply::Opened(_, core))) = call.tx.send(reply) {
            state.channels.remove(&core.id);
            self.send_close(core.id);
        }
    }

    /// Queues one resize notification onto a stream channel within `MAX_PENDING_RESIZES`.
    ///
    /// # Parameters
    /// - `sink`: the channel sink.
    /// - `cols`: grid width in cells.
    /// - `rows`: grid height in cells.
    fn queue_resize(sink: &Sink, cols: u16, rows: u16) -> Delivery {
        if sink.flow.resizes.fetch_add(1, Ordering::SeqCst) >= MAX_PENDING_RESIZES {
            Delivery::OverLimit
        } else {
            let _ = sink.tx.send(ChannelItem::Resize { cols, rows });
            Delivery::Done
        }
    }

    /// Delivers a frame of a stream channel to its consumer, within the channel's byte budget.
    ///
    /// # Parameters
    /// - `frame`: a frame of a channel other than 0.
    // TEST:herdr_wire[a_burst_is_held_back_until_acknowledged]
    fn route_stream(&self, frame: Frame) {
        let mut state = self.lock();
        let channel = frame.channel;
        let delivery = {
            let Some(sink) = state.channels.get(&channel) else {
                return;
            };
            match frame.kind {
                kind::DATA => {
                    let len = frame.payload.len();
                    let total = sink
                        .flow
                        .in_flight
                        .fetch_add(len, Ordering::SeqCst)
                        .saturating_add(len);
                    if total > sink.flow.budget {
                        Delivery::OverLimit
                    } else if sink.tx.send(ChannelItem::Data(frame.payload)).is_err() {
                        Delivery::ConsumerGone
                    } else {
                        Delivery::Done
                    }
                }
                kind::CLOSE => {
                    let reason = serde_json::from_slice(&frame.payload).unwrap_or(Value::Null);
                    Delivery::Ended(reason)
                }
                kind::RESIZE if frame.payload.len() == 4 => {
                    let cols = u16::from_le_bytes([frame.payload[0], frame.payload[1]]);
                    let rows = u16::from_le_bytes([frame.payload[2], frame.payload[3]]);
                    Self::queue_resize(sink, cols, rows)
                }
                kind::SIZE_CONTROL if frame.payload.len() >= 5 => {
                    if sink.flow.size_control.load(Ordering::SeqCst) {
                        let cols = u16::from_le_bytes([frame.payload[0], frame.payload[1]]);
                        let rows = u16::from_le_bytes([frame.payload[2], frame.payload[3]]);
                        let leads = (frame.payload[4] & 1) != 0;
                        sink.flow.leads.store(leads, Ordering::SeqCst);
                        let packed = if cols > 0 && rows > 0 {
                            (u32::from(cols) << 16) | u32::from(rows)
                        } else {
                            0
                        };
                        let prev = sink.flow.last_size.swap(packed, Ordering::SeqCst);
                        if packed != 0 && prev != packed {
                            Self::queue_resize(sink, cols, rows)
                        } else {
                            Delivery::Done
                        }
                    } else {
                        Delivery::Done
                    }
                }
                _ => Delivery::Done,
            }
        };
        match delivery {
            Delivery::Done => {}
            Delivery::Ended(reason) => {
                state.end_channel(channel, ChannelEnd::Closed(reason));
            }
            Delivery::OverLimit => {
                state.end_channel(channel, ChannelEnd::LimitExceeded(LimitKind::InFlightBytes));
                self.send_close(channel);
            }
            Delivery::ConsumerGone => {
                state.channels.remove(&channel);
                self.send_close(channel);
            }
        }
    }
}

/// The error for a connection that ended.
///
/// # Parameters
/// - `reason`: why it ended.
pub(crate) fn closed_error(reason: &CloseReason) -> Error {
    match reason {
        CloseReason::Local => Error::new(ErrorKind::Closed, "the connection was closed"),
        CloseReason::Lost => Error::new(ErrorKind::Closed, "the connection to the core was lost"),
        CloseReason::WriterFailed => Error::new(ErrorKind::Closed, "writing to the core failed"),
        CloseReason::Protocol(text) => Error::new(ErrorKind::Protocol, text.clone()),
        CloseReason::LimitExceeded(limit) => Error::new(
            ErrorKind::LimitExceeded,
            format!("the connection ended: a limit was exceeded ({limit:?})"),
        ),
    }
}

/// Runs the writer thread: frames from the queue to the transport, until the queue closes or a write fails.
///
/// # Parameters
/// - `shared`: the connection's shared state.
/// - `writer`: the transport's write side.
fn writer_main(shared: Arc<Shared>, mut writer: Box<dyn Write + Send>) {
    while let Some(frame) = shared.queue.pop() {
        if writer
            .write_all(&frame)
            .and_then(|()| writer.flush())
            .is_err()
        {
            shared.fail(CloseReason::WriterFailed);
            return;
        }
    }
}

/// Checks the envelope of a JSON-RPC reply: the version marker, and exactly one of `result` and `error`.
///
/// A matching id alone must not turn a damaged message into a successful `null` answer, or a contradictory one into
/// an ordinary refusal by the core. A present `result` of `null` is valid.
///
/// * `message` - the parsed reply.
///
/// Returns what is wrong with it, for the error text.
// TEST:herdr_boundaries[a_reply_requires_a_result_or_an_error, a_reply_requires_the_jsonrpc_v2_marker,
// a_reply_cannot_have_both_a_result_and_an_error, an_explicit_null_rpc_result_is_valid]
fn check_envelope(message: &Value) -> Result<(), &'static str> {
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err("the reply does not carry the JSON-RPC version 2.0");
    }
    match (message.get("result"), message.get("error")) {
        (Some(_), Some(_)) => Err("the reply has both a result and an error"),
        (None, None) => Err("the reply has neither a result nor an error"),
        _ => Ok(()),
    }
}

/// Reads the hello reply and checks it.
///
/// # Parameters
/// - `reader`: the buffered read side; frames follow on the same reader.
/// - `limits`: the limits.
///
/// # Returns
/// The hello's `result`, or the error to report and the reason to end the connection with.
fn read_hello(
    reader: &mut impl std::io::BufRead,
    limits: &Limits,
) -> Result<Value, (Error, CloseReason)> {
    let line = match frame::read_line(reader, limits.line_bytes) {
        Ok(Some(line)) => line,
        Ok(None) => {
            return Err((
                Error::new(
                    ErrorKind::Closed,
                    "the connection ended before the hello reply",
                ),
                CloseReason::Lost,
            ));
        }
        Err(FrameError::TooLarge { .. }) => {
            return Err((
                Error::new(
                    ErrorKind::LimitExceeded,
                    "the hello reply is over the line limit",
                ),
                CloseReason::LimitExceeded(LimitKind::Line),
            ));
        }
        Err(_) => {
            return Err((
                Error::new(
                    ErrorKind::Closed,
                    "the connection ended before the hello reply",
                ),
                CloseReason::Lost,
            ));
        }
    };
    let protocol = |text: &str| {
        (
            Error::new(ErrorKind::Protocol, text),
            CloseReason::Protocol(text.to_owned()),
        )
    };
    let Ok(message) = serde_json::from_slice::<Value>(&line) else {
        return Err(protocol("bad hello reply from the core"));
    };
    if let Some(error) = message.get("error") {
        return Err((rpc_error("hello", error), CloseReason::Local));
    }
    let Some(result) = message.get("result").cloned() else {
        return Err(protocol("the hello reply has no result"));
    };
    if result.get("framed") != Some(&Value::Bool(true)) {
        return Err(protocol("the core did not switch to framed mode"));
    }
    Ok(result)
}

/// Runs the reader thread: the handshake, then frames until the stream ends.
///
/// # Parameters
/// - `shared`: the connection's shared state.
/// - `reader`: the transport's read side.
/// - `hello_tx`: where the handshake's result goes.
fn reader_main(
    shared: Arc<Shared>,
    reader: Box<dyn Read + Send>,
    hello_tx: Sender<Result<Value, Error>>,
) {
    let mut reader = BufReader::new(reader);
    match read_hello(&mut reader, &shared.limits) {
        Ok(result) => {
            let _ = hello_tx.send(Ok(result));
        }
        Err((error, reason)) => {
            let _ = hello_tx.send(Err(error));
            shared.fail(reason);
            return;
        }
    }
    loop {
        match frame::read_frame(&mut reader, shared.limits.frame_payload) {
            Ok(Some(frame)) => shared.route(frame),
            Ok(None) | Err(FrameError::Truncated | FrameError::Io(_)) => {
                shared.fail(CloseReason::Lost);
                return;
            }
            Err(FrameError::TooLarge { .. }) => {
                shared.fail(CloseReason::LimitExceeded(LimitKind::FramePayload));
                return;
            }
        }
    }
}

/// Turns the child's error output into the error a person should see, when it is the core's own JSON error.
///
/// # Parameters
/// - `text`: what the child wrote to its error output.
///
/// # Returns
/// The error built from `{"error":{"message":...,"hint":...}}`, or `None` for any other text.
// TEST:herdr_wire[startup_errors_keep_the_cores_message_and_hint]
pub(crate) fn startup_error(text: &str) -> Option<Error> {
    let reply: Value = serde_json::from_str(text.trim()).ok()?;
    let error = reply.get("error")?;
    let message = error.get("message")?.as_str()?;
    let message = match error
        .get("hint")
        .and_then(Value::as_str)
        .filter(|h| !h.is_empty())
    {
        Some(hint) => format!("{message}\n\n{hint}"),
        None => message.to_owned(),
    };
    let mut out = Error::new(ErrorKind::Transport, message);
    out.backend_kind = error.get("kind").and_then(Value::as_str).map(str::to_owned);
    Some(out)
}

/// Turns an I/O error of opening a transport into the typed error. The text names the kind of failure only: the
/// platform's own message can hold a path.
///
/// # Parameters
/// - `error`: what the transport reported.
fn open_error(error: &std::io::Error) -> Error {
    let mut out = Error::new(
        ErrorKind::Transport,
        format!("cannot open the connection: {}", error.kind()),
    );
    if error.kind() == std::io::ErrorKind::NotFound {
        out.action = Some(ActionRequired::BackendMissing);
    }
    out
}

/// The thread handles of a connection, taken by `close`.
type Threads = (JoinHandle<()>, JoinHandle<()>);

/// What every clone of a [`Connection`] shares. Dropping the last clone closes the connection.
struct Owner {
    /// The shared state.
    shared: Arc<Shared>,
    /// The hello's `result`.
    hello: Value,
    /// The backend the caller says it connected to. It only names the backend in [`Connection::info`]: what the
    /// connection can do comes from the methods and features the hello lists, never from this label.
    kind: BackendKind,
    /// The reader and the writer thread, until `close` takes them.
    threads: Mutex<Option<Threads>>,
}

impl Owner {
    /// Ends the connection and waits for its threads, within the limit.
    fn close(&self) -> CloseReport {
        self.shared.fail(CloseReason::Local);
        let threads = self
            .threads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let wait = self.shared.limits.join_wait;
        match threads {
            Some((reader, writer)) => CloseReport {
                reader_joined: join_bounded(reader, wait),
                writer_joined: join_bounded(writer, wait),
            },
            None => CloseReport {
                reader_joined: true,
                writer_joined: true,
            },
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.close();
    }
}

/// A connection to herdr-core. Cheap to clone; every clone is the same connection, which ends when the last clone
/// (and the last channel on it) is dropped or when [`Connection::close`] is called.
#[derive(Clone)]
pub struct Connection {
    /// The shared owner.
    owner: Arc<Owner>,
}

impl Connection {
    /// Opens a connection: starts the transport, switches the core to framed mode and checks its reply.
    ///
    /// The whole startup is limited by `Limits::handshake_timeout` and can be cancelled. A failure ends the
    /// transport (a child process is killed) before this returns.
    ///
    /// # Parameters
    /// - `transport`: how to reach the core.
    /// - `options`: the limits and the cancel token.
    ///
    /// # Errors
    /// `Transport` when the transport cannot start or the core's own startup error is on the child's error output,
    /// `Timeout` when no hello reply came in time, `Cancelled`, `Closed` when the stream ended first, `Protocol`
    /// for a reply that is not a framed-mode hello, or the core's own error for a refused hello.
    // TEST:herdr_wire[hello_handshake_and_refusals]
    pub fn open(transport: Box<dyn Transport>, options: OpenOptions) -> Result<Connection, Error> {
        Self::open_as(transport, options, BackendKind::Herdr)
    }

    /// Opens a connection to a backend of the herdr family that is not herdr-core itself (dogr-backend), and names
    /// it in [`Connection::info`] as `kind`.
    ///
    /// The wire is the same as for [`Connection::open`]; only the label differs. The caller says which backend it
    /// started because the hello does not say it (D58): what the connection can do is read from the hello's methods
    /// and features, so a wrong label cannot switch a call on or off, it can only mislead the version check.
    ///
    /// # Parameters
    /// - `transport`: how to reach the backend.
    /// - `options`: the limits and the cancel token.
    /// - `kind`: the backend the transport leads to; it must speak the herdr protocol
    ///   ([`BackendKind::speaks_herdr`]).
    ///
    /// # Errors
    /// `Unsupported` (with the action `InvalidInput`) when `kind` does not speak the herdr protocol (Rex); otherwise the same as
    /// [`Connection::open`].
    // TEST:herdr_wire[the_connection_carries_the_kind_it_was_opened_as]
    pub fn open_as(
        transport: Box<dyn Transport>,
        options: OpenOptions,
        kind: BackendKind,
    ) -> Result<Connection, Error> {
        if !kind.speaks_herdr() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!("{} does not speak the herdr protocol", kind.as_str()),
            )
            .with_action(ActionRequired::InvalidInput));
        }
        let OpenOptions { limits, cancel } = options;
        let TransportParts {
            reader,
            writer,
            closer,
            diagnostics,
        } = transport.open().map_err(|e| open_error(&e))?;
        let shared = Arc::new(Shared::new(limits.clone(), closer));
        // The hello line is the first thing the writer sends.
        shared.send_control(HELLO_LINE.to_vec());
        let (hello_tx, hello_rx) = mpsc::channel();
        let started = (|| -> std::io::Result<Threads> {
            let for_writer = shared.clone();
            let writer_thread = std::thread::Builder::new()
                .name("dogr-shell-writer".into())
                .spawn(move || writer_main(for_writer, writer))?;
            let for_reader = shared.clone();
            let reader_thread = std::thread::Builder::new()
                .name("dogr-shell-reader".into())
                .spawn(move || reader_main(for_reader, reader, hello_tx));
            match reader_thread {
                Ok(reader_thread) => Ok((reader_thread, writer_thread)),
                Err(e) => {
                    shared.fail(CloseReason::Local);
                    let _ = join_bounded(writer_thread, limits.join_wait);
                    Err(e)
                }
            }
        })();
        let threads = match started {
            Ok(threads) => threads,
            Err(e) => {
                shared.fail(CloseReason::Local);
                return Err(open_error(&e));
            }
        };
        let deadline = Instant::now() + limits.handshake_timeout;
        let outcome = loop {
            if cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
                break Err(Error::new(
                    ErrorKind::Cancelled,
                    "the connection attempt was cancelled",
                ));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Err(Error::new(
                    ErrorKind::Timeout,
                    "no hello reply from the core in time",
                ));
            }
            match hello_rx.recv_timeout(left.min(SLICE)) {
                Ok(result) => break result,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    break Err(Error::new(
                        ErrorKind::Closed,
                        "the connection ended during the handshake",
                    ));
                }
            }
        };
        match outcome {
            Ok(hello) => Ok(Connection {
                owner: Arc::new(Owner {
                    shared,
                    hello,
                    kind,
                    threads: Mutex::new(Some(threads)),
                }),
            }),
            Err(error) => {
                // End the transport first: a killed child closes its error output, so the read below does not wait.
                shared.fail(CloseReason::Local);
                let _ = join_bounded(threads.0, limits.join_wait);
                let _ = join_bounded(threads.1, limits.join_wait);
                let child_error = (error.kind != ErrorKind::Cancelled)
                    .then(|| {
                        diagnostics.and_then(|d| startup_error(&d.text(Duration::from_secs(1))))
                    })
                    .flatten();
                Err(child_error.unwrap_or(error))
            }
        }
    }

    /// The shared state, for the channel code.
    pub(crate) fn shared(&self) -> &Shared {
        &self.owner.shared
    }

    /// The `result` of the core's hello: `generation`, `version`, `core`, `methods`, `features`.
    pub fn hello(&self) -> &Value {
        &self.owner.hello
    }

    /// The backend this connection was opened as ([`BackendKind::Herdr`] unless [`Connection::open_as`] said
    /// otherwise).
    pub fn kind(&self) -> BackendKind {
        self.owner.kind
    }

    /// The limits this connection works with.
    pub fn limits(&self) -> &Limits {
        &self.owner.shared.limits
    }

    /// Whether the core's hello lists a method.
    ///
    /// # Parameters
    /// - `method`: the method name, for example `terminal.attach`.
    pub fn has_method(&self, method: &str) -> bool {
        Self::lists(&self.owner.hello, "methods", method)
    }

    /// Whether the core's hello advertises a feature.
    ///
    /// # Parameters
    /// - `feature`: the feature name, for example `automatic_input`.
    pub fn has_feature(&self, feature: &str) -> bool {
        Self::lists(&self.owner.hello, "features", feature)
    }

    /// Whether `hello[key]` is an array that holds `name`.
    fn lists(hello: &Value, key: &str, name: &str) -> bool {
        hello
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|list| list.iter().any(|v| v.as_str() == Some(name)))
    }

    /// Whether the connection works or how it ended.
    pub fn state(&self) -> ConnectionState {
        match &self.owner.shared.lock().closed {
            None => ConnectionState::Ready,
            Some(reason) => ConnectionState::Closed(reason.clone()),
        }
    }

    /// Waits until the connection ends.
    ///
    /// # Parameters
    /// - `timeout`: the longest wait.
    ///
    /// # Returns
    /// The reason when the connection ended within the wait, `None` when it still works.
    pub fn wait_closed(&self, timeout: Duration) -> Option<CloseReason> {
        let shared = &self.owner.shared;
        let deadline = Instant::now() + timeout;
        let mut state = shared.lock();
        loop {
            if let Some(reason) = &state.closed {
                return Some(reason.clone());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            state = shared
                .closed_cv
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Ends the connection: waiting calls fail, channels end, the transport is shut down (a child process is
    /// killed and reaped) and both threads are joined within `Limits::join_wait`. Doing it twice is harmless.
    ///
    /// # Returns
    /// Which threads ended in time; one that did not is left to end by itself.
    // TEST:herdr_wire[close_is_idempotent_and_bounded]
    pub fn close(&self) -> CloseReport {
        self.owner.close()
    }

    /// Sends one request and waits for the reply.
    ///
    /// # Parameters
    /// - `method`: the JSON-RPC method.
    /// - `params`: its parameters.
    /// - `options`: the deadline, the cancel token, and whether the call changes something.
    ///
    /// # Errors
    /// The core's own error mapped by `rpc_error`; `Timeout`, `Cancelled`, `Closed`, `LimitExceeded`; and, for a
    /// call marked `mutating` whose reply is lost, `OutcomeUnknown`: the request may have been applied and is
    /// never repeated by the library.
    // TEST:herdr_wire[calls_time_out_cancel_and_report_unknown_outcomes]
    pub fn call(&self, method: &str, params: Value, options: CallOptions) -> Result<Value, Error> {
        match self.request(method, params, &options, None)? {
            Reply::Result(value) => Ok(value),
            _ => Err(Error::new(
                ErrorKind::Protocol,
                format!("{method}: unexpected reply"),
            )),
        }
    }

    /// Sends a request whose reply names a channel (`terminal.attach`, `events.subscribe`) and opens that channel.
    ///
    /// The channel exists before any of its frames can arrive, so none is lost. When the caller stops waiting
    /// first, the channel the late reply opens is closed again by the library.
    ///
    /// # Parameters
    /// - `method`: the JSON-RPC method.
    /// - `params`: its parameters.
    /// - `options`: as for [`Connection::call`].
    /// - `config`: the extra credit and the acknowledgement mode of the new channel.
    ///
    /// # Errors
    /// As for [`Connection::call`], and `Protocol` when the reply has no usable channel number.
    // TEST:herdr_wire[a_late_attach_reply_closes_its_channel]
    pub fn open_channel(
        &self,
        method: &str,
        params: Value,
        options: CallOptions,
        config: ChannelConfig,
    ) -> Result<Channel, Error> {
        self.open_channel_with(method, params, options, config, None)
    }

    /// Calls a method that opens a stream channel, optionally tracking `SIZE_CONTROL` on it before frames arrive.
    ///
    /// # Parameters
    /// - `method`: the JSON-RPC method.
    /// - `params`: its parameters.
    /// - `options`: as for [`Connection::call`].
    /// - `config`: the extra credit and the acknowledgement mode of the new channel.
    /// - `size_control`: how the tracking starts when `size_control` is negotiated.
    ///
    /// # Returns
    /// The opened [`Channel`].
    pub(super) fn open_channel_with(
        &self,
        method: &str,
        params: Value,
        options: CallOptions,
        config: ChannelConfig,
        size_control: Option<SizeStart>,
    ) -> Result<Channel, Error> {
        match self.request(method, params, &options, Some((config, size_control)))? {
            Reply::Opened(result, core) => {
                let channel = Channel::new(core, self.clone(), result);
                if config.extra_credit > 0 {
                    channel.handle().grant(config.extra_credit)?;
                }
                Ok(channel)
            }
            _ => Err(Error::new(
                ErrorKind::Protocol,
                format!("{method}: unexpected reply"),
            )),
        }
    }

    /// Sends a request and waits for its reply (the common part of `call` and `open_channel`).
    ///
    /// # Parameters
    /// - `method`: the JSON-RPC method.
    /// - `params`: its parameters.
    /// - `options`: the deadline and the cancel token.
    /// - `open`: set when the reply opens a channel.
    ///
    /// # Returns
    /// `Reply::Result` or `Reply::Opened`; every other reply becomes an error.
    fn request(
        &self,
        method: &str,
        params: Value,
        options: &CallOptions,
        open: Option<(ChannelConfig, Option<SizeStart>)>,
    ) -> Result<Reply, Error> {
        let shared = self.shared();
        if options.cancelled() {
            return Err(Error::new(
                ErrorKind::Cancelled,
                format!("{method}: cancelled before it was sent"),
            ));
        }
        let id = shared.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        {
            let mut state = shared.lock();
            if let Some(reason) = &state.closed {
                return Err(closed_error(reason));
            }
            if state.pending.len() >= shared.limits.pending_calls {
                return Err(Error::new(
                    ErrorKind::LimitExceeded,
                    "too many calls are waiting for a reply",
                ));
            }
            state.pending.insert(
                id,
                Pending {
                    tx,
                    method: method.to_owned(),
                    open,
                    abandoned: false,
                },
            );
        }
        let body =
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        if let Err(error) = shared.send_frame(0, kind::DATA, body.as_bytes()) {
            shared.lock().pending.remove(&id);
            return Err(error);
        }
        let deadline = Instant::now() + options.timeout.unwrap_or(shared.limits.call_timeout);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let slice = if options.cancel.is_some() {
                left.min(SLICE)
            } else {
                left
            };
            match rx.recv_timeout(slice) {
                Ok(reply) => return self.finish(method, options, reply),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(closed_error(&shared.close_reason()));
                }
                Err(RecvTimeoutError::Timeout) => {
                    let cancelled = options.cancelled();
                    if !cancelled && Instant::now() < deadline {
                        continue;
                    }
                    return self.give_up(method, options, id, &rx, cancelled);
                }
            }
        }
    }

    /// Ends the wait of a call that ran out of time or was cancelled.
    ///
    /// # Parameters
    /// - `method`: the method, for the message.
    /// - `options`: the call's options.
    /// - `id`: the request id.
    /// - `rx`: where the reply would arrive.
    /// - `cancelled`: whether the cancel token ended the wait (otherwise the deadline did).
    fn give_up(
        &self,
        method: &str,
        options: &CallOptions,
        id: u64,
        rx: &Receiver<Reply>,
        cancelled: bool,
    ) -> Result<Reply, Error> {
        let mut state = self.shared().lock();
        match state.pending.get(&id).map(|call| call.open.is_some()) {
            // A channel may still be opened by the late reply: keep the entry so that it can be closed again.
            Some(true) => {
                if let Some(call) = state.pending.get_mut(&id) {
                    call.abandoned = true;
                }
            }
            Some(false) => {
                state.pending.remove(&id);
            }
            None => {
                // The reply was routed while this call was giving up (it is sent under the lock): take it.
                drop(state);
                if let Ok(reply) = rx.try_recv() {
                    return self.finish(method, options, reply);
                }
            }
        }
        Err(if options.mutating {
            let how = if cancelled {
                "was cancelled"
            } else {
                "got no reply"
            };
            Error::new(
                ErrorKind::OutcomeUnknown,
                format!("{method}: the call {how}; the request may have been applied"),
            )
        } else if cancelled {
            Error::new(ErrorKind::Cancelled, format!("{method}: cancelled"))
        } else {
            Error::new(
                ErrorKind::Timeout,
                format!("{method}: no reply from the core in time"),
            )
        })
    }

    /// Turns a reply into the call's result or error.
    ///
    /// # Parameters
    /// - `method`: the method, for messages.
    /// - `options`: the call's options (a mutating call whose connection ended reports an unknown outcome).
    /// - `reply`: what the reader delivered.
    fn finish(&self, method: &str, options: &CallOptions, reply: Reply) -> Result<Reply, Error> {
        match reply {
            Reply::Result(_) | Reply::Opened(..) => Ok(reply),
            Reply::Rpc(error) => Err(rpc_error(method, &error)),
            // A reply that cannot be used leaves a mutating request with an unknown outcome, as a lost one does.
            Reply::Invalid(text) if options.mutating => Err(Error::new(
                ErrorKind::OutcomeUnknown,
                format!("{method}: {text}; the request may have been applied"),
            )),
            Reply::Invalid(text) => {
                Err(Error::new(ErrorKind::Protocol, format!("{method}: {text}")))
            }
            Reply::Failed(reason) if options.mutating => Err(Error::new(
                ErrorKind::OutcomeUnknown,
                format!(
                    "{method}: the connection ended before the reply ({reason:?}); the request may have been applied"
                ),
            )),
            Reply::Failed(reason) => Err(closed_error(&reason)),
        }
    }

    /// What the core is and what it can do, read from its hello.
    ///
    /// Connection-wide capabilities follow the methods the core lists; what a core confirms only for one attached
    /// terminal (`automatic_input`, `resize_notifications`) is listed with the `Attachment` scope, so a caller
    /// cannot take it for a property of the whole connection.
    // TEST:herdr_wire[hello_handshake_and_refusals]
    pub fn info(&self) -> BackendInfo {
        const BY_METHOD: &[(Capability, &str)] = &[
            (Capability::TerminalAttach, "terminal.attach"),
            (Capability::BinaryInput, "terminal.attach"),
            (Capability::ObserveOnly, "terminal.attach"),
            (Capability::Documents, "doc.get"),
            (Capability::MachineAdmin, "machine.add"),
            (Capability::MachineExec, "machine.exec"),
            (Capability::TerminalAdmin, "terminal.run"),
            (Capability::AgentStatus, "events.subscribe"),
            // A client puts a file with the single call `terminal.put`; `put_begin` and its pieces are for cores
            // talking to each other and are not offered to a client.
            (Capability::FileTransfer, "terminal.put"),
        ];
        // Paged history and its search are the extension of dogr-backend: each needs its methods AND the feature the
        // backend announces for them, so a backend that lists the method but runs without the stored history (or
        // the other way round) does not claim it.
        // TEST:history_wire[the_capabilities_follow_the_hello]
        const HISTORY_METHODS: &[&str] = &[
            "terminal.history.fetch",
            "terminal.history.metrics",
            "terminal.history.copy",
        ];
        let hello = self.hello();
        let mut capabilities: Vec<ScopedCapability> = BY_METHOD
            .iter()
            .filter(|(_, method)| self.has_method(method))
            .map(|(capability, _)| ScopedCapability {
                capability: *capability,
                scope: CapabilityScope::Connection,
            })
            .collect();
        for (capability, feature) in [
            (Capability::AutomaticReplies, "automatic_input"),
            (Capability::ResizeNotifications, "resize_notifications"),
        ] {
            if self.has_feature(feature) {
                capabilities.push(ScopedCapability {
                    capability,
                    scope: CapabilityScope::Attachment,
                });
            }
        }
        if HISTORY_METHODS.iter().all(|m| self.has_method(m)) && self.has_feature("paged_history") {
            capabilities.push(ScopedCapability {
                capability: Capability::PagedHistory,
                scope: CapabilityScope::Connection,
            });
        }
        if self.has_method("terminal.history.search") && self.has_feature("disk_search") {
            capabilities.push(ScopedCapability {
                capability: Capability::HistorySearch,
                scope: CapabilityScope::Connection,
            });
        }
        // A search by regular expression is a parameter of the same call, so the method is the search's own and the
        // feature is what tells a core that reads it from one that would take the pattern for a literal.
        // TEST:history_wire[a_regular_expression_needs_a_backend_that_announces_it]
        if self.has_method("terminal.history.search")
            && self.has_feature("disk_search")
            && self.has_feature("regex_search")
        {
            capabilities.push(ScopedCapability {
                capability: Capability::RegexSearch,
                scope: CapabilityScope::Connection,
            });
        }
        // The report of the folder questions rides on `server.status`, which every real core lists, so the feature is
        // what tells a core that watches the questions (a dogr-backend run from its app on a Mac) from one that does not.
        // TEST:access_wire[a_core_that_does_not_announce_the_report_is_not_asked]
        if self.has_method("server.status") && self.has_feature("folder_access") {
            capabilities.push(ScopedCapability {
                capability: Capability::FolderAccess,
                scope: CapabilityScope::Connection,
            });
        }
        // A method of its own, so the method list alone tells it.
        // TEST:resume_wire[a_core_without_the_method_is_not_asked]
        if self.has_method("terminal.resume_args") {
            capabilities.push(ScopedCapability {
                capability: Capability::ResumeArgs,
                scope: CapabilityScope::Connection,
            });
        }
        BackendInfo {
            kind: self.kind(),
            version: hello
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            generation: hello
                .get("generation")
                .and_then(Value::as_u64)
                .and_then(|g| u32::try_from(g).ok()),
            revision: None,
            capabilities,
        }
    }
}

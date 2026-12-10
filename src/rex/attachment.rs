//! Attaching to one terminal block of a Rex server (design section 6): the ticket of `data.connect`, the data
//! WebSocket and its handshake become the neutral [`Attachment`].
//!
//! DOGR: written from Rex's own documentation (`llms.txt`, "Data Connections" and "Handshake Messages") and checked
//! against a live server (docs/rex-live-research.md). Nothing here is derived from another project's code.
//!
//! What Rex does differently from herdr, and what the adapter makes of it:
//!
//! * The first item is a `Restore` (a Ghostty snapshot), then ordinary output and Rex's own messages
//!   (`Resize`, `Theme`, `Exited`). The decoder in `terminal.rs` produces them; this file owns the sockets.
//! * Input is not a stream. A client types with `com.superlogical.terminal.write` (UTF-8 text only, decision D11),
//!   pastes with `block.event`, and every call is answered on the control connection. A small executor thread sends
//!   them one at a time, so the order of the calls is the order of the typing, and a call that fails after it was
//!   accepted comes back as `StreamItem::InputFailed` (decision D15).
//! * Rex answers a program's terminal queries itself, so automatic replies are dropped on purpose (decision D23).
//! * A data connection that drops can be continued: the server keeps the stream for the time its WELCOME names,
//!   and a RESUME with the exact count of bytes used carries on. The pump thread does this without any item.
//! * There is no credit: a slow consumer is held back by the sockets themselves (the reader thread blocks), and
//!   the server cuts a client that falls too far behind with close code 1013, which is `EndReason::Overrun`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::control::RexConnection;
use super::handshake::{self, Reply, Welcome};
use super::terminal::StreamDecoder;
use super::ws::{Incoming, Link, LinkConfig, LinkEnd, WsReader};
use crate::attachment::{Attachment, AttachmentControl, ItemSource, next_generation};
use crate::cancel::{CallOptions, CancelToken};
use crate::error::{ActionRequired, Error, ErrorKind};
use crate::limits::{LimitKind, Limits};
use crate::model::{Capability, Size};
use crate::stream::{
    AckMode, AttachMode, AttachOptions, AutomaticOutcome, DisplayFacts, EndReason, Input,
    InputError, OwnershipOutcome, ResizeOutcome, SizeClaim, StreamItem, Ticket,
};

/// The path of a terminal's data connection.
const DATA_PATH: &str = "/api/data";

/// The block method that types UTF-8 text.
const WRITE_METHOD: &str = "com.superlogical.terminal.write";

/// The block method that asks for a size.
const RESIZE_METHOD: &str = "com.superlogical.terminal.resize";

/// The session method that claims blocks for the calling client (it then drives their size).
const OWN_METHOD: &str = "session.own_block";

/// The session method that gives up the calling client's claim on blocks.
const DISOWN_METHOD: &str = "session.disown_block";

/// The largest message the data reader accepts. Rex sends at most 64 KiB; the rest is tolerance.
const MAX_DATA_MESSAGE: usize = 1 << 20;

/// How many raw messages wait between the reader thread and the pump. Small on purpose: once it is full the reader
/// stops reading and the socket pushes back on the server.
const RAW_QUEUE: usize = 4;

/// How often a waiting thread looks at its flags.
const SLICE: Duration = Duration::from_millis(25);

/// How long the pump waits for room before it looks at the detach flag again (a safety net: room and detach both
/// wake it).
const ROOM_WAIT: Duration = Duration::from_millis(100);

/// The most items the stream holds before the pump stops reading.
const MAX_QUEUED_ITEMS: usize = 4096;

/// The output a stream may hold, not counting `extra_credit`, before the pump stops reading (decision D12).
const BASE_BUDGET: usize = 256 << 10;

/// The most inputs the executor queue holds.
const MAX_JOBS: usize = 4096;

/// How long a resume waits after its first failed dial, doubling up to [`RESUME_MAX_DELAY`].
const RESUME_FIRST_DELAY: Duration = Duration::from_millis(200);

/// The longest wait between two dials of a resume.
const RESUME_MAX_DELAY: Duration = Duration::from_secs(1);

/// What the reader thread of a data connection hands to the pump.
enum Raw {
    /// One binary message of the stream.
    Message(Vec<u8>),
    /// The connection ended; nothing follows.
    End(LinkEnd),
}

/// The reader loop of a data connection. It runs on the link's reader thread.
///
/// # Parameters
/// - `tx`: where the messages go. A full channel blocks the reader, which is the back-pressure of the stream.
/// - `reader`: the receiving half of the link.
fn data_reader(tx: SyncSender<Raw>, mut reader: WsReader) {
    let end = loop {
        match reader.read() {
            Ok(Incoming::Binary(bytes)) => {
                if tx.send(Raw::Message(bytes)).is_err() {
                    // The pump is gone; it closes the link itself.
                    return;
                }
            }
            Ok(Incoming::Text(_)) => {
                break LinkEnd::Protocol("a data stream carried a text message".into());
            }
            Err(end) => break end,
        }
    };
    let _ = tx.send(Raw::End(end));
}

/// One open data connection: its link and the channel its reader fills.
struct DataLink {
    /// Where the reader's messages arrive. Declared first so it is dropped first and wakes a reader that is blocked
    /// in `send`.
    rx: Receiver<Raw>,
    /// The WebSocket.
    link: Link,
}

impl DataLink {
    /// Ends the connection and waits (bounded) for its threads.
    ///
    /// # Parameters
    /// - `graceful`: whether to send a close frame with status 1000 first. A Rex data stream ends for good only when
    ///   the client closes this way; any other close leaves it waiting for a resume.
    // TEST:rex_data[detach_closes_the_stream_with_1000]
    fn finish(self, graceful: bool) {
        let DataLink { rx, link } = self;
        drop(rx);
        if graceful {
            link.close_gracefully();
        } else {
            link.close();
        }
    }
}

/// Opens a data connection and runs its handshake.
///
/// # Parameters
/// - `conn`: the control connection; its dialer makes the transport.
/// - `first`: the HELLO or RESUME message.
/// - `deadline`: when the whole open (dial, upgrade, handshake) must be over.
/// - `cancel`: stops the open when cancelled.
///
/// # Returns
/// The open connection and the server's WELCOME.
///
/// # Errors
/// `Transport` when the server cannot be reached, `Timeout` and `Cancelled` while waiting, `Closed` when the line
/// ends before the WELCOME, `Protocol` for a malformed answer, and the error of a REJECT as
/// [`handshake::reject_error`] maps it.
// TEST:rex_data[the_handshake_sends_hello_and_reads_the_welcome, a_reject_is_an_error]
fn open_link(
    conn: &RexConnection,
    first: &[u8],
    deadline: Instant,
    cancel: Option<&CancelToken>,
) -> Result<(DataLink, Welcome), Error> {
    let limits = conn.limits();
    let transport = conn.dialer().dial().map_err(|e| {
        let mut out = Error::new(
            ErrorKind::Transport,
            format!("cannot reach the server: {}", e.kind()),
        );
        out.action = Some(ActionRequired::Unreachable);
        out
    })?;
    let (tx, rx) = mpsc::sync_channel(RAW_QUEUE);
    let (link, _diagnostics) = Link::connect(
        transport,
        LinkConfig {
            host: "rex".into(),
            path: DATA_PATH,
            subprotocol: handshake::DATA_SUBPROTOCOL,
            max_message: MAX_DATA_MESSAGE,
            queue_bytes: limits.writer_queue_bytes,
            handshake_timeout: limits.handshake_timeout,
            join_wait: limits.join_wait,
            cancel: cancel.cloned(),
            thread_name: "dogr-shell-rex-data",
        },
        move |reader| data_reader(tx, reader),
    )?;
    let data = DataLink { rx, link };
    match handshake_on(&data, first, deadline, cancel) {
        Ok(welcome) => Ok((data, welcome)),
        Err(error) => {
            data.finish(false);
            Err(error)
        }
    }
}

/// Sends the first message and reads the server's answer.
///
/// # Parameters
/// - `data`: the connection, just upgraded.
/// - `first`: the HELLO or RESUME.
/// - `deadline`: when the answer must be there.
/// - `cancel`: stops the wait.
fn handshake_on(
    data: &DataLink,
    first: &[u8],
    deadline: Instant,
    cancel: Option<&CancelToken>,
) -> Result<Welcome, Error> {
    if data.link.send_binary(first).is_err() {
        return Err(Error::new(
            ErrorKind::Closed,
            "the data connection ended before the handshake was sent",
        ));
    }
    let bytes = loop {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(Error::new(
                ErrorKind::Cancelled,
                "the data handshake was cancelled",
            ));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Error::new(
                ErrorKind::Timeout,
                "the server did not answer the data handshake in time",
            ));
        }
        match data.rx.recv_timeout(left.min(SLICE)) {
            Ok(Raw::Message(bytes)) => break bytes,
            Ok(Raw::End(end)) => return Err(early_end_error(&end)),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(Error::new(
                    ErrorKind::Closed,
                    "the data connection ended before the WELCOME",
                ));
            }
        }
    };
    match handshake::parse_reply(&bytes) {
        Ok(Reply::Welcome(welcome)) => Ok(welcome),
        Ok(Reply::Reject(reason)) => Err(handshake::reject_error(reason)),
        Err(text) => Err(Error::new(ErrorKind::Protocol, text)),
    }
}

/// The error for a data connection that ended before its WELCOME.
///
/// # Parameters
/// - `end`: how it ended.
fn early_end_error(end: &LinkEnd) -> Error {
    match end {
        LinkEnd::Closed { code, .. } => {
            let mut error = Error::new(
                ErrorKind::Closed,
                format!("the server closed the data connection before the WELCOME (status {code})"),
            );
            error.backend_code = Some(i64::from(*code));
            error
        }
        LinkEnd::Lost(_) => Error::new(
            ErrorKind::Closed,
            "the data connection was lost before the WELCOME",
        ),
        LinkEnd::Protocol(text) => Error::new(ErrorKind::Protocol, text.clone()),
        LinkEnd::TooBig => Error::new(
            ErrorKind::LimitExceeded,
            "the first message of the data connection is too large",
        ),
    }
}

/// What a connection that ended means for the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Next {
    /// Continue the same stream on a new connection.
    Resume,
    /// The stream is over.
    Finish(EndReason, Option<String>),
}

/// Reads how a data connection ended (Rex's close table, "Data Connections").
///
/// A close the table does not know is `Lost` with a note: guessing `Closed` could stop a client from attaching again
/// to a terminal that still runs.
///
/// # Parameters
/// - `end`: how the connection ended.
// TEST:rex::attachment::tests[a_close_is_classified_by_the_documented_table]
fn classify(end: LinkEnd) -> Next {
    match end {
        LinkEnd::Closed { code: 1000, .. } => Next::Finish(EndReason::StreamEnded, None),
        LinkEnd::Closed { code: 4000, .. } => Next::Finish(EndReason::Closed, None),
        LinkEnd::Closed { code: 1013, .. } => Next::Finish(EndReason::Overrun, None),
        LinkEnd::Closed { code: 1001, reason } if reason == "keepalive timeout" => Next::Resume,
        LinkEnd::Closed { code: 1001, reason } => Next::Finish(
            EndReason::Lost,
            Some(capped(&format!("the server stopped the stream: {reason}"))),
        ),
        LinkEnd::Closed { code: 1008, .. } => Next::Finish(
            EndReason::Protocol("the server has no data provider for this stream".into()),
            None,
        ),
        LinkEnd::Closed { code: 1011, .. } => Next::Finish(
            EndReason::Lost,
            Some("the server's data provider failed".into()),
        ),
        LinkEnd::Closed { code, reason } => Next::Finish(
            EndReason::Lost,
            Some(capped(&format!(
                "the server closed the stream with status {code}: {reason}"
            ))),
        ),
        LinkEnd::Lost(_) => Next::Resume,
        LinkEnd::Protocol(text) => Next::Finish(EndReason::Protocol(text), None),
        LinkEnd::TooBig => Next::Finish(EndReason::LimitExceeded(LimitKind::FramePayload), None),
    }
}

/// Cuts a text to 200 characters so a note can never grow without bound.
///
/// # Parameters
/// - `text`: the text.
fn capped(text: &str) -> String {
    text.chars().take(200).collect()
}

/// The stream's queue and counters, shared by the consumer, the pump and the executor.
struct State {
    /// Items waiting for the consumer, in order.
    items: VecDeque<StreamItem>,
    /// Output bytes handed to the queue and not yet acknowledged (restores are not counted: the snapshot has its own
    /// limit).
    in_flight: usize,
    /// Why the stream ended, once the pump has said so.
    end: Option<EndReason>,
    /// What the end said that `EndReason` cannot hold.
    note: Option<String>,
}

/// What the three sides of one attachment share.
struct Shared {
    /// The queue.
    state: Mutex<State>,
    /// Signals the consumer: an item arrived.
    ready: Condvar,
    /// Signals the pump: room appeared, or the attachment was detached.
    room: Condvar,
    /// Set when the consumer detached.
    detached: AtomicBool,
    /// Cancelled on detach and when the stream ends: stops the executor's calls and the pump's waits.
    cancel: CancelToken,
    /// The output the queue may hold before the pump stops reading.
    budget: usize,
    /// When credit goes back.
    ack: AckMode,
}

impl Shared {
    /// Locks the state; a poisoned lock is still usable, because the state is always left consistent.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queues items for the consumer. Nothing is queued after the stream's end.
    ///
    /// # Parameters
    /// - `items`: the items, in order.
    fn push(&self, items: Vec<StreamItem>) {
        if items.is_empty() {
            return;
        }
        let mut state = self.lock();
        if state.end.is_some() {
            return;
        }
        for item in items {
            if let StreamItem::Output(bytes) = &item {
                state.in_flight += bytes.len();
            }
            state.items.push_back(item);
        }
        drop(state);
        self.ready.notify_all();
    }

    /// Queues the last item. Saying it twice does nothing.
    ///
    /// # Parameters
    /// - `reason`: why the stream ended.
    /// - `note`: what the end said that `reason` cannot hold.
    fn push_end(&self, reason: EndReason, note: Option<String>) {
        let mut state = self.lock();
        if state.end.is_some() {
            return;
        }
        state.end = Some(reason.clone());
        state.note = note;
        state.items.push_back(StreamItem::Ended(reason));
        drop(state);
        self.ready.notify_all();
        // The executor has nothing left to do once the stream is over.
        self.cancel.cancel();
    }

    /// Whether the consumer detached.
    fn is_detached(&self) -> bool {
        self.detached.load(Ordering::SeqCst)
    }

    /// Waits until the queue has room for one more message.
    ///
    /// # Returns
    /// `true` when the pump may read, `false` when the consumer detached.
    fn wait_room(&self) -> bool {
        let mut state = self.lock();
        loop {
            if self.is_detached() {
                return false;
            }
            if state.in_flight < self.budget && state.items.len() < MAX_QUEUED_ITEMS {
                return true;
            }
            state = self
                .room
                .wait_timeout(state, ROOM_WAIT)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Ends the attachment from the consumer's side. Never blocks: the pump and the executor close the sockets.
    fn detach(&self) {
        self.detached.store(true, Ordering::SeqCst);
        self.cancel.cancel();
        self.ready.notify_all();
        self.room.notify_all();
    }

    /// Why an input can no longer be accepted, if the attachment is over.
    fn ended_error(&self) -> Option<InputError> {
        if self.is_detached() {
            return Some(InputError::Ended(EndReason::Detached));
        }
        self.lock().end.clone().map(InputError::Ended)
    }
}

/// Makes sure the stream gets its last item even when the pump thread dies without one.
struct EndGuard(Arc<Shared>);

impl Drop for EndGuard {
    fn drop(&mut self) {
        self.0.push_end(
            EndReason::Lost,
            Some("the stream's thread stopped".to_string()),
        );
    }
}

/// How the pump goes on after a message or the end of a connection.
struct Pump {
    /// The control connection: its dialer opens the new connections of a resume.
    conn: RexConnection,
    /// The shared queue.
    shared: Arc<Shared>,
    /// The open data connection; `None` only while a resume dials.
    data: Option<DataLink>,
    /// Turns bytes into items and counts what was used.
    decoder: StreamDecoder,
    /// The latest WELCOME: its token continues the stream.
    welcome: Welcome,
    /// The limits of the connection.
    limits: Limits,
}

impl Pump {
    /// Reads the stream until it ends or the consumer detaches.
    // TEST:rex_data[output_resize_and_the_end_arrive_in_order, a_dropped_line_is_resumed_with_the_exact_count]
    fn run(mut self) {
        let _guard = EndGuard(self.shared.clone());
        loop {
            if !self.shared.wait_room() {
                // A graceful close ends the stream for good on the server.
                self.close_data(true);
                return;
            }
            let mut slice = SLICE;
            if let Some(left) = self.decoder.snapshot_time_left(Instant::now()) {
                if left.is_zero() {
                    self.finish(EndReason::LimitExceeded(LimitKind::Snapshot), None, true);
                    return;
                }
                slice = slice.min(left);
            }
            let received = match &self.data {
                Some(data) => data.rx.recv_timeout(slice),
                None => return,
            };
            let keep_going = match received {
                Ok(Raw::Message(bytes)) => self.take(&bytes),
                Ok(Raw::End(end)) => self.ended(end),
                Err(RecvTimeoutError::Timeout) => true,
                Err(RecvTimeoutError::Disconnected) => {
                    self.ended(LinkEnd::Lost("the reader thread ended".into()))
                }
            };
            if !keep_going {
                return;
            }
        }
    }

    /// Feeds one message to the decoder and queues the items it gives.
    ///
    /// # Parameters
    /// - `bytes`: the message.
    ///
    /// # Returns
    /// Whether the pump goes on.
    fn take(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return true;
        }
        let mut items = Vec::new();
        let result = self.decoder.feed(bytes, &mut items);
        self.shared.push(items);
        match result {
            Ok(()) => true,
            Err(reason) => {
                // The stream is damaged or over a limit; ending it for good tells the server not to wait for a resume.
                self.finish(reason, None, true);
                false
            }
        }
    }

    /// Reacts to the end of a connection.
    ///
    /// # Parameters
    /// - `end`: how it ended.
    ///
    /// # Returns
    /// Whether the pump goes on (the stream was resumed on a new connection).
    fn ended(&mut self, end: LinkEnd) -> bool {
        if self.shared.is_detached() {
            self.close_data(true);
            return false;
        }
        match classify(end) {
            Next::Finish(reason, note) => {
                self.finish(reason, note, false);
                false
            }
            Next::Resume => match self.resume() {
                Ok(()) => true,
                Err((reason, note)) => {
                    self.finish(reason, note, false);
                    false
                }
            },
        }
    }

    /// Ends the stream: tells the consumer first, then closes the connection (which can take a moment).
    ///
    /// # Parameters
    /// - `reason`: why it ended.
    /// - `note`: what the end said that `reason` cannot hold.
    /// - `graceful`: whether the close tells the server the stream is over.
    fn finish(&mut self, reason: EndReason, note: Option<String>, graceful: bool) {
        self.shared.push_end(reason, note);
        self.close_data(graceful);
    }

    /// Closes the open connection, if any.
    ///
    /// # Parameters
    /// - `graceful`: as for [`DataLink::finish`].
    fn close_data(&mut self, graceful: bool) {
        if let Some(data) = self.data.take() {
            data.finish(graceful);
        }
    }

    /// Continues the stream on a new connection (RESUME), invisible to the consumer.
    ///
    /// The server keeps the stream for the time its WELCOME named. Dials that fail for a reason that may pass are
    /// repeated inside that time; anything else (a REJECT, a changed nonce) ends the stream.
    ///
    /// # Errors
    /// The reason and note to end the stream with.
    // TEST:rex_data[a_dropped_line_is_resumed_with_the_exact_count, a_stream_that_cannot_be_resumed_is_lost]
    fn resume(&mut self) -> Result<(), (EndReason, Option<String>)> {
        self.close_data(false);
        let started = Instant::now();
        let window = self.welcome.keep;
        let mut delay = RESUME_FIRST_DELAY;
        loop {
            if self.shared.is_detached() {
                return Err((EndReason::Detached, None));
            }
            let left = window.saturating_sub(started.elapsed());
            if left.is_zero() {
                return Err((
                    EndReason::Lost,
                    Some("the stream could not be resumed in time".into()),
                ));
            }
            let deadline = Instant::now() + left.min(self.limits.handshake_timeout);
            // The count is read again for every try: it is exact, and a failed try used no bytes.
            let frame = handshake::resume(&self.welcome.token, self.decoder.fed());
            match open_link(&self.conn, &frame, deadline, Some(&self.shared.cancel)) {
                Ok((data, welcome)) => {
                    if welcome.nonce != self.welcome.nonce {
                        data.finish(true);
                        return Err((
                            EndReason::Protocol("the channel nonce changed across a resume".into()),
                            None,
                        ));
                    }
                    self.data = Some(data);
                    self.welcome = welcome;
                    return Ok(());
                }
                Err(error)
                    if matches!(
                        error.kind,
                        ErrorKind::Transport | ErrorKind::Timeout | ErrorKind::Closed
                    ) =>
                {
                    self.sleep(delay);
                    delay = (delay * 2).min(RESUME_MAX_DELAY);
                }
                Err(error) => {
                    return Err((
                        EndReason::Lost,
                        Some(capped(&format!(
                            "the stream could not be resumed: {}",
                            error.message
                        ))),
                    ));
                }
            }
        }
    }

    /// Sleeps, but wakes early when the consumer detaches.
    ///
    /// # Parameters
    /// - `total`: how long to sleep.
    fn sleep(&self, total: Duration) {
        let end = Instant::now() + total;
        while !self.shared.is_detached() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            std::thread::sleep(left.min(SLICE));
        }
    }
}

/// One input waiting for the executor.
enum Job {
    /// Text to type (already checked to be UTF-8).
    Write {
        /// The receipt `send` returned.
        ticket: Ticket,
        /// The text.
        text: String,
    },
    /// Pasted text.
    Paste {
        /// The receipt `send` returned.
        ticket: Ticket,
        /// The text.
        text: String,
    },
    /// The client's view gained or lost focus.
    Focus(bool),
    /// A size request.
    Resize {
        /// Columns.
        cols: u16,
        /// Rows.
        rows: u16,
        /// The cell size in pixels, when known.
        cell_px: Option<(u16, u16)>,
    },
    /// A claim on the block's size. It stays in its place between the resizes around it, so that a resize after
    /// the claim reaches the server as the owner's.
    Claim(SizeClaim),
    /// The claim on the block's size is given up.
    Release,
}

/// What the executor does with one call, after it merged the jobs that can go together.
// TEST:rex_data[a_size_claim_is_an_ordered_call]
enum Batch {
    /// Type this text; every ticket in the list gets the result.
    Write(Vec<Ticket>, String),
    /// Paste this text.
    Paste(Ticket, String),
    /// Focus change.
    Focus(bool),
    /// Resize (the last of a run of resizes).
    Resize(u16, u16, Option<(u16, u16)>),
    /// Claim the size.
    Claim(SizeClaim),
    /// Give the claim up.
    Release,
}

/// The executor's queue.
struct InputState {
    /// The jobs, oldest first.
    jobs: VecDeque<Job>,
    /// The bytes of the text jobs waiting.
    bytes: usize,
    /// Set when the attachment is over; the executor then stops.
    closed: bool,
    /// The number of the next ticket. Counted here, under the lock, so a refused input leaves no gap.
    next_ticket: u64,
}

/// Why a job could not be queued.
enum PushFail {
    /// The queue holds its limit; nothing was queued.
    Full,
    /// The input could never fit.
    TooBig,
    /// The executor was stopped.
    Closed,
}

/// The ordered queue of inputs and the signal for its executor thread.
struct Inputs {
    /// The queue.
    state: Mutex<InputState>,
    /// Wakes the executor.
    wake: Condvar,
    /// The most text bytes the queue holds.
    limit: usize,
}

impl Inputs {
    /// Makes an empty queue.
    ///
    /// # Parameters
    /// - `limit`: the most text bytes it may hold (the connection's writer queue size).
    fn new(limit: usize) -> Inputs {
        Inputs {
            state: Mutex::new(InputState {
                jobs: VecDeque::new(),
                bytes: 0,
                closed: false,
                next_ticket: 1,
            }),
            wake: Condvar::new(),
            limit,
        }
    }

    /// Locks the queue.
    fn lock(&self) -> MutexGuard<'_, InputState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queues a job that has a ticket.
    ///
    /// # Parameters
    /// - `cost`: the text bytes the job holds.
    /// - `make`: builds the job from its ticket.
    ///
    /// # Returns
    /// The ticket.
    fn push(&self, cost: usize, make: impl FnOnce(Ticket) -> Job) -> Result<Ticket, PushFail> {
        if cost > self.limit {
            return Err(PushFail::TooBig);
        }
        let mut state = self.lock();
        if state.closed {
            return Err(PushFail::Closed);
        }
        if state.jobs.len() >= MAX_JOBS || state.bytes + cost > self.limit {
            return Err(PushFail::Full);
        }
        let ticket = Ticket(state.next_ticket);
        state.next_ticket += 1;
        state.bytes += cost;
        state.jobs.push_back(make(ticket));
        drop(state);
        self.wake.notify_one();
        Ok(ticket)
    }

    /// Queues a focus or resize job. A resize that follows a resize replaces it: only the last size matters.
    ///
    /// # Parameters
    /// - `job`: the job.
    fn push_plain(&self, job: Job) -> Result<(), PushFail> {
        let mut state = self.lock();
        if state.closed {
            return Err(PushFail::Closed);
        }
        if matches!(job, Job::Resize { .. })
            && matches!(state.jobs.back(), Some(Job::Resize { .. }))
        {
            state.jobs.pop_back();
        }
        if state.jobs.len() >= MAX_JOBS {
            return Err(PushFail::Full);
        }
        state.jobs.push_back(job);
        drop(state);
        self.wake.notify_one();
        Ok(())
    }

    /// Stops the executor.
    fn close(&self) {
        self.lock().closed = true;
        self.wake.notify_all();
    }

    /// Waits for the next call to make.
    ///
    /// Adjacent text jobs go together in one call (up to `chunk` bytes), and a run of resizes becomes the last of them.
    ///
    /// # Parameters
    /// - `chunk`: the most text bytes of one call.
    ///
    /// # Returns
    /// The batch, or `None` when the queue was closed.
    // TEST:rex_data[typed_text_is_merged_into_one_write, a_run_of_resizes_is_one_call]
    fn next(&self, chunk: usize) -> Option<Batch> {
        let mut state = self.lock();
        loop {
            if state.closed {
                return None;
            }
            if !state.jobs.is_empty() {
                break;
            }
            state = self.wake.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        let first = state.jobs.pop_front()?;
        Some(match first {
            Job::Write { ticket, text } => {
                state.bytes -= text.len();
                let mut tickets = vec![ticket];
                let mut merged = text;
                while let Some(Job::Write { text, .. }) = state.jobs.front() {
                    if merged.len() + text.len() > chunk {
                        break;
                    }
                    if let Some(Job::Write { ticket, text }) = state.jobs.pop_front() {
                        state.bytes -= text.len();
                        tickets.push(ticket);
                        merged.push_str(&text);
                    }
                }
                Batch::Write(tickets, merged)
            }
            Job::Paste { ticket, text } => {
                state.bytes -= text.len();
                Batch::Paste(ticket, text)
            }
            Job::Focus(focused) => Batch::Focus(focused),
            Job::Claim(claim) => Batch::Claim(claim),
            Job::Release => Batch::Release,
            Job::Resize {
                mut cols,
                mut rows,
                mut cell_px,
            } => {
                while let Some(Job::Resize { .. }) = state.jobs.front() {
                    if let Some(Job::Resize {
                        cols: c,
                        rows: r,
                        cell_px: p,
                    }) = state.jobs.pop_front()
                    {
                        (cols, rows, cell_px) = (c, r, p);
                    }
                }
                Batch::Resize(cols, rows, cell_px)
            }
        })
    }
}

/// Cuts a text into pieces of at most `max` bytes without splitting a character.
///
/// # Parameters
/// - `text`: the text.
/// - `max`: the most bytes of one piece; at least 4 (the longest character), smaller values are raised to 4.
///
/// # Returns
/// The pieces in order; none is empty, and together they are the whole text.
// TEST:rex::attachment::tests[text_is_split_on_character_boundaries]
fn split_text(text: &str, max: usize) -> Vec<&str> {
    let max = max.max(4);
    let mut pieces = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut end = max.min(rest.len());
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (piece, tail) = rest.split_at(end);
        pieces.push(piece);
        rest = tail;
    }
    pieces
}

/// What a failed input call means for the client.
///
/// # Parameters
/// - `error`: what the call said.
/// - `written_any`: whether an earlier piece of the same input already went through, so that the input is partly
///   applied and the outcome is not known whatever the error says.
// TEST:rex_data[a_failed_write_comes_back_as_input_failed]
fn input_failure(error: &Error, written_any: bool) -> InputError {
    if written_any {
        return InputError::OutcomeUnknown;
    }
    match error.kind {
        ErrorKind::OutcomeUnknown => InputError::OutcomeUnknown,
        ErrorKind::Closed | ErrorKind::Transport => InputError::Ended(EndReason::Lost),
        ErrorKind::NotFound => InputError::Ended(EndReason::Closed),
        _ => InputError::Unsupported(error.message.clone()),
    }
}

/// The thread that makes the calls of an attachment's input, one after the other.
struct Executor {
    /// The control connection.
    conn: RexConnection,
    /// The session of the block.
    session_id: String,
    /// The block.
    block_id: String,
    /// The queue.
    inputs: Arc<Inputs>,
    /// The attachment's shared state: failures go to its queue, and its token stops the calls.
    shared: Arc<Shared>,
}

impl Executor {
    /// The options of every call: the connection's deadline, a token that detach cancels, and the promise that the
    /// call changes the terminal (so a lost reply is `OutcomeUnknown` and the call is never repeated).
    fn options(&self) -> CallOptions {
        CallOptions::with_timeout(self.conn.limits().call_timeout)
            .mutating()
            .with_cancel(self.shared.cancel.clone())
    }

    /// Makes the calls until the queue is closed.
    // TEST:rex_data[typed_text_is_merged_into_one_write, a_failed_write_comes_back_as_input_failed]
    fn run(self) {
        // One call carries at most this many bytes of text. JSON can make a byte up to six (`\u00XX`), and the rest of
        // the request (ids, names) fits well inside the margin.
        let chunk = (self.conn.max_send().saturating_sub(1024) / 6).max(256);
        while let Some(batch) = self.inputs.next(chunk) {
            if self.shared.cancel.is_cancelled() {
                return;
            }
            match batch {
                Batch::Write(tickets, text) => {
                    if let Err((error, written_any)) = self.write(&text, chunk) {
                        let failure = input_failure(&error, written_any);
                        self.shared.push(
                            tickets
                                .into_iter()
                                .map(|ticket| StreamItem::InputFailed {
                                    ticket,
                                    error: failure.clone(),
                                })
                                .collect(),
                        );
                    }
                }
                Batch::Paste(ticket, text) => {
                    let event = json!({"type": "paste", "payload": {"text": text}});
                    if let Err(error) = self.event(event) {
                        self.shared.push(vec![StreamItem::InputFailed {
                            ticket,
                            error: input_failure(&error, false),
                        }]);
                    }
                }
                // A focus or a resize has no ticket, so a failure has nowhere to go: the next resize or focus
                // simply asks again, and the real size arrives as a `Resize` item.
                Batch::Focus(focused) => {
                    let action = if focused { "in" } else { "out" };
                    let _ = self.event(json!({"type": "focus", "payload": {"action": action}}));
                }
                Batch::Resize(cols, rows, cell_px) => {
                    let _ = self.conn.block_call(
                        &self.session_id,
                        &self.block_id,
                        RESIZE_METHOD,
                        resize_args(cols, rows, cell_px),
                        self.options(),
                    );
                }
                // A claim has no ticket either: whether it worked shows as the block's owner in the world, and
                // asking again is the caller's choice.
                Batch::Claim(claim) => {
                    let _ = self.ownership(OWN_METHOD, Some(claim));
                }
                Batch::Release => {
                    let _ = self.ownership(DISOWN_METHOD, None);
                }
            }
        }
    }

    /// Claims or gives up the claim on this attachment's block. The call is for this one block only, so that a
    /// terminal that another view of the same client shows is not touched.
    ///
    /// # Parameters
    /// - `method`: `session.own_block` or `session.disown_block`.
    /// - `claim`: how to claim; `None` for the release, which has no mode.
    // TEST:rex_data[a_size_claim_is_an_ordered_call]
    fn ownership(&self, method: &str, claim: Option<SizeClaim>) -> Result<(), Error> {
        let mut payload = json!({
            "session_id": self.session_id,
            "block_ids": [self.block_id],
        });
        if let Some(claim) = claim {
            payload["mode"] = json!(match claim {
                SizeClaim::Take => "take",
                SizeClaim::Request => "request",
            });
        }
        self.conn
            .session_call(&self.session_id, method, payload, self.options())
            .map(|_| ())
    }

    /// Types a text, in as many calls as the server's size limit needs.
    ///
    /// # Parameters
    /// - `text`: the text.
    /// - `chunk`: the most bytes of one call.
    ///
    /// # Errors
    /// The failed call's error and whether an earlier call of this text had already gone through.
    fn write(&self, text: &str, chunk: usize) -> Result<(), (Error, bool)> {
        let mut written_any = false;
        for piece in split_text(text, chunk) {
            self.conn
                .block_call(
                    &self.session_id,
                    &self.block_id,
                    WRITE_METHOD,
                    json!({"data": piece}),
                    self.options(),
                )
                .map_err(|error| (error, written_any))?;
            written_any = true;
        }
        Ok(())
    }

    /// Sends one `block.event`.
    ///
    /// # Parameters
    /// - `event`: the event object (`type` and `payload`).
    fn event(&self, event: Value) -> Result<(), Error> {
        self.conn
            .session_call(
                &self.session_id,
                "block.event",
                json!({
                    "session_id": self.session_id,
                    "block_id": self.block_id,
                    "event": event,
                }),
                self.options(),
            )
            .map(|_| ())
    }
}

/// The arguments of a resize call. The cell size goes only when both sides are known and above zero: the server
/// wants both or neither.
///
/// # Parameters
/// - `cols`: columns.
/// - `rows`: rows.
/// - `cell_px`: the cell size in pixels, when known.
// TEST:rex_data[attach_sends_the_size_before_asking_for_the_stream]
fn resize_args(cols: u16, rows: u16, cell_px: Option<(u16, u16)>) -> Value {
    let mut args = json!({"columns": cols, "rows": rows});
    if let Some((w, h)) = cell_px.filter(|(w, h)| *w > 0 && *h > 0) {
        args["cell_width_px"] = json!(w);
        args["cell_height_px"] = json!(h);
    }
    args
}

/// The size and cell size this client last asked for.
struct Wanted {
    /// Columns and rows.
    size: (u16, u16),
    /// The cell size in pixels, when known.
    cell_px: Option<(u16, u16)>,
}

/// The calls of one Rex attachment.
struct RexControl {
    /// The shared queue and flags.
    shared: Arc<Shared>,
    /// The input queue; `None` for an observer, which never types.
    inputs: Option<Arc<Inputs>>,
    /// The size last asked for.
    wanted: Mutex<Wanted>,
    /// The most bytes of one request the server accepts, for the paste check.
    max_send: usize,
}

impl RexControl {
    /// The input queue, or the refusal an attachment without one gives.
    fn inputs(&self) -> Result<&Arc<Inputs>, InputError> {
        if let Some(error) = self.shared.ended_error() {
            return Err(error);
        }
        self.inputs
            .as_ref()
            .ok_or_else(|| InputError::Unsupported("this attachment only observes".into()))
    }

    /// Turns a failed queueing into the error a client sees.
    ///
    /// # Parameters
    /// - `fail`: why it failed.
    fn push_error(&self, fail: PushFail) -> InputError {
        match fail {
            PushFail::Full => InputError::Full,
            PushFail::TooBig => {
                InputError::Unsupported("the input is larger than the writer queue".into())
            }
            PushFail::Closed => self
                .shared
                .ended_error()
                .unwrap_or(InputError::Ended(EndReason::Lost)),
        }
    }

    /// Locks the wanted size.
    fn wanted(&self) -> MutexGuard<'_, Wanted> {
        self.wanted.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl AttachmentControl for RexControl {
    // TEST:rex_data[typed_text_is_merged_into_one_write, input_that_is_not_utf8_is_refused, a_paste_is_a_block_event]
    fn send(&self, input: Input) -> Result<Ticket, InputError> {
        let inputs = self.inputs()?;
        match input {
            Input::Bytes(bytes) => {
                // Rex's `write` takes text (decision D11): bytes that are not UTF-8 cannot be typed, and refusing
                // them here is better than a server error after the input was accepted.
                let text = String::from_utf8(bytes).map_err(|_| {
                    InputError::Unsupported(
                        "Rex types UTF-8 text only; these bytes are not valid UTF-8".into(),
                    )
                })?;
                let cost = text.len();
                inputs
                    .push(cost, |ticket| Job::Write { ticket, text })
                    .map_err(|fail| self.push_error(fail))
            }
            Input::Paste { text, .. } => {
                // The server knows whether the program turned on bracketed paste, so the client's hint is not used.
                let escaped = serde_json::to_string(&text).map_or(usize::MAX, |s| s.len());
                if escaped.saturating_add(1024) > self.max_send {
                    return Err(InputError::Unsupported(
                        "this paste is larger than the server accepts in one message".into(),
                    ));
                }
                let cost = text.len();
                inputs
                    .push(cost, |ticket| Job::Paste { ticket, text })
                    .map_err(|fail| self.push_error(fail))
            }
        }
    }

    // TEST:rex_data[automatic_replies_are_dropped_on_purpose]
    fn send_automatic(&self, _bytes: &[u8]) -> Result<AutomaticOutcome, InputError> {
        // Rex answers a program's color and cell-size queries itself (decision D23). A client's own answer would
        // reach the program as typing.
        Ok(AutomaticOutcome::Suppressed)
    }

    // TEST:rex_data[a_run_of_resizes_is_one_call]
    fn resize(&self, cols: u16, rows: u16) -> Result<ResizeOutcome, InputError> {
        let inputs = self.inputs()?;
        let cell_px = {
            let mut wanted = self.wanted();
            wanted.size = (cols, rows);
            wanted.cell_px
        };
        inputs
            .push_plain(Job::Resize {
                cols,
                rows,
                cell_px,
            })
            .map_err(|fail| self.push_error(fail))?;
        // Rex applies the size at once only when this client owns the block, and does not say which case it was.
        Ok(ResizeOutcome::Accepted)
    }

    // TEST:rex_data[focus_is_a_block_event]
    fn set_focus(&self, focused: bool) -> Result<(), InputError> {
        self.inputs()?
            .push_plain(Job::Focus(focused))
            .map_err(|fail| self.push_error(fail))
    }

    // TEST:rex_data[a_size_claim_is_an_ordered_call]
    fn claim_size(&self, claim: SizeClaim) -> Result<OwnershipOutcome, InputError> {
        self.inputs()?
            .push_plain(Job::Claim(claim))
            .map_err(|fail| self.push_error(fail))?;
        Ok(OwnershipOutcome::Accepted)
    }

    // TEST:rex_data[a_size_claim_is_an_ordered_call]
    fn release_size(&self) -> Result<OwnershipOutcome, InputError> {
        self.inputs()?
            .push_plain(Job::Release)
            .map_err(|fail| self.push_error(fail))?;
        Ok(OwnershipOutcome::Accepted)
    }

    // TEST:rex_data[a_new_cell_size_is_sent_with_the_size]
    fn set_display_facts(&self, facts: &DisplayFacts) -> Result<(), InputError> {
        // Only the cell size is sent: the server owns the terminal's colors and reports them as `Theme` items.
        let Some(inputs) = self.inputs.as_ref() else {
            return Ok(());
        };
        let job = {
            let mut wanted = self.wanted();
            if wanted.cell_px == facts.cell_px {
                return Ok(());
            }
            wanted.cell_px = facts.cell_px;
            Job::Resize {
                cols: wanted.size.0,
                rows: wanted.size.1,
                cell_px: wanted.cell_px,
            }
        };
        inputs.push_plain(job).map_err(|fail| self.push_error(fail))
    }

    // TEST:rex_data[output_is_held_back_until_acknowledged]
    fn acknowledge(&self, bytes: usize) {
        let mut state = self.shared.lock();
        state.in_flight = state.in_flight.saturating_sub(bytes);
        drop(state);
        self.shared.room.notify_all();
    }

    fn in_flight(&self) -> usize {
        self.shared.lock().in_flight
    }

    // TEST:rex_data[detach_closes_the_stream_with_1000]
    fn detach(&self) {
        self.shared.detach();
        if let Some(inputs) = &self.inputs {
            inputs.close();
        }
    }
}

/// What a consumer's wait found.
enum Poll {
    /// An item.
    Item(StreamItem),
    /// Nothing yet.
    Empty,
    /// The `Ended` item was already handed out.
    Done,
}

/// The items of one Rex attachment.
struct RexSource {
    /// The shared queue.
    shared: Arc<Shared>,
    /// Whether the `Ended` item was handed out; nothing follows it.
    finished: bool,
}

impl RexSource {
    /// Takes the next item, waiting until `deadline` for it.
    ///
    /// After the consumer detached only `Ended(Detached)` is handed out, so a consumer that detached never sees output
    /// that was still on its way.
    ///
    /// # Parameters
    /// - `deadline`: when to stop waiting; `None` takes only what is there.
    fn poll(&mut self, deadline: Option<Instant>) -> Poll {
        if self.finished {
            return Poll::Done;
        }
        let mut state = self.shared.lock();
        loop {
            if self.shared.is_detached() {
                self.finished = true;
                state.items.clear();
                return Poll::Item(StreamItem::Ended(EndReason::Detached));
            }
            if let Some(item) = state.items.pop_front() {
                match &item {
                    StreamItem::Output(bytes) if self.shared.ack == AckMode::OnTake => {
                        state.in_flight = state.in_flight.saturating_sub(bytes.len());
                        self.shared.room.notify_all();
                    }
                    StreamItem::Ended(_) => self.finished = true,
                    _ => {}
                }
                return Poll::Item(item);
            }
            let Some(deadline) = deadline else {
                return Poll::Empty;
            };
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Poll::Empty;
            }
            state = self
                .shared
                .ready
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

impl ItemSource for RexSource {
    fn recv_timeout(&mut self, timeout: Duration) -> Result<StreamItem, RecvTimeoutError> {
        match self.poll(Some(Instant::now() + timeout)) {
            Poll::Item(item) => Ok(item),
            Poll::Empty => Err(RecvTimeoutError::Timeout),
            Poll::Done => Err(RecvTimeoutError::Disconnected),
        }
    }

    fn try_recv(&mut self) -> Result<StreamItem, TryRecvError> {
        match self.poll(None) {
            Poll::Item(item) => Ok(item),
            Poll::Empty => Err(TryRecvError::Empty),
            Poll::Done => Err(TryRecvError::Disconnected),
        }
    }

    fn end_note(&self) -> Option<String> {
        self.shared.lock().note.clone()
    }
}

impl RexConnection {
    /// Attaches to one terminal block and returns its stream.
    ///
    /// The call attaches the connection to the session when needed, asks for the terminal's size (a controller only),
    /// gets a ticket, opens the data connection and waits for the server's WELCOME. The first item of the stream is
    /// the terminal's `Restore` (a Ghostty snapshot).
    ///
    /// # Parameters
    /// - `session_id`: the session that holds the block.
    /// - `block_id`: the terminal block.
    /// - `size`: this client's grid size. A controller asks for it before the stream opens, so the snapshot is
    ///   right-sized; an observer's size changes nothing.
    /// - `options`: the mode, the credit and the display facts (only the cell size is used; the server owns the
    ///   colors). `history_lines` does not apply: the snapshot carries the server's scrollback.
    /// - `call`: the deadline and the cancel token of the attach (`call.timeout` also bounds the data handshake).
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` when `size` has no columns or no rows (nothing is sent);
    /// `NotFound` for an unknown session or block; `Conflict` when this client already has a data connection to the
    /// block; `Transport`, `Timeout`, `Cancelled` and `Closed` while connecting; the other kinds as the REJECT reasons
    /// of the handshake (its REJECT frame) and the control calls map them.
    // TEST:rex_data[the_handshake_sends_hello_and_reads_the_welcome, an_observer_changes_nothing,
    // attach_sends_the_size_before_asking_for_the_stream, a_reject_is_an_error]
    pub fn attach_block(
        &self,
        session_id: &str,
        block_id: &str,
        size: Size,
        options: &AttachOptions,
        call: CallOptions,
    ) -> Result<Attachment, Error> {
        if size.cols == 0 || size.rows == 0 {
            return Err(Error::new(
                ErrorKind::Protocol,
                "a size needs columns and rows above zero",
            )
            .with_action(ActionRequired::InvalidInput));
        }
        let control = options.mode == AttachMode::Control;
        let reading = CallOptions {
            mutating: false,
            ..call.clone()
        };
        if control {
            self.block_call(
                session_id,
                block_id,
                RESIZE_METHOD,
                resize_args(size.cols, size.rows, options.display.cell_px),
                CallOptions {
                    mutating: true,
                    ..call.clone()
                },
            )?;
        }
        let reply = self.session_call(
            session_id,
            "data.connect",
            json!({
                "session_id": session_id,
                "block_id": block_id,
                "data_ref_id": handshake::DATA_REF,
                "subprotocol": handshake::DATA_SUBPROTOCOL,
            }),
            reading,
        )?;
        let ticket = reply
            .get("ticket")
            .and_then(Value::as_str)
            .and_then(handshake::decode_ticket)
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::Protocol,
                    "the server's ticket is not 22 base64url characters",
                )
            })?;
        let limits = self.limits().clone();
        let deadline = Instant::now() + call.timeout.unwrap_or(limits.handshake_timeout);
        let (data, welcome) = open_link(
            self,
            &handshake::hello(&ticket),
            deadline,
            call.cancel.as_ref(),
        )?;

        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                items: VecDeque::new(),
                in_flight: 0,
                end: None,
                note: None,
            }),
            ready: Condvar::new(),
            room: Condvar::new(),
            detached: AtomicBool::new(false),
            cancel: CancelToken::new(),
            budget: BASE_BUDGET.saturating_add(options.extra_credit),
            ack: options.ack,
        });
        let inputs = control.then(|| Arc::new(Inputs::new(limits.writer_queue_bytes)));
        let pump = Pump {
            conn: self.clone(),
            shared: shared.clone(),
            data: Some(data),
            decoder: StreamDecoder::new(welcome.nonce, limits.clone(), Instant::now()),
            welcome,
            limits,
        };
        spawn("dogr-shell-rex-pump", move || pump.run())?;
        if let Some(inputs) = &inputs {
            let executor = Executor {
                conn: self.clone(),
                session_id: session_id.to_owned(),
                block_id: block_id.to_owned(),
                inputs: inputs.clone(),
                shared: shared.clone(),
            };
            if let Err(error) = spawn("dogr-shell-rex-input", move || executor.run()) {
                // Without its executor the attachment could not type; end it instead of handing out half of one.
                shared.detach();
                return Err(error);
            }
        }
        let control_side = RexControl {
            shared: shared.clone(),
            inputs,
            wanted: Mutex::new(Wanted {
                size: (size.cols, size.rows),
                cell_px: options.display.cell_px,
            }),
            max_send: self.max_send(),
        };
        Ok(Attachment::new(
            next_generation(),
            options.mode,
            vec![Capability::ResizeNotifications],
            Box::new(RexSource {
                shared,
                finished: false,
            }),
            Box::new(control_side),
        ))
    }
}

/// Starts a named thread that nobody joins: it ends by itself when its stream ends.
///
/// # Parameters
/// - `name`: the thread's name.
/// - `body`: what it runs.
///
/// # Errors
/// `Transport` when the system cannot start a thread.
fn spawn(name: &str, body: impl FnOnce() + Send + 'static) -> Result<(), Error> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(body)
        .map(|_| ())
        .map_err(|e| {
            Error::new(
                ErrorKind::Transport,
                format!("cannot start a thread: {}", e.kind()),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_close_is_classified_by_the_documented_table() {
        let closed = |code: u16, reason: &str| LinkEnd::Closed {
            code,
            reason: reason.into(),
        };
        assert_eq!(
            classify(closed(1000, "")),
            Next::Finish(EndReason::StreamEnded, None)
        );
        assert_eq!(
            classify(closed(4000, "block closed")),
            Next::Finish(EndReason::Closed, None)
        );
        assert_eq!(
            classify(closed(1013, "data reconnect required")),
            Next::Finish(EndReason::Overrun, None)
        );
        assert_eq!(classify(closed(1001, "keepalive timeout")), Next::Resume);
        assert!(matches!(
            classify(closed(1001, "data provider canceled")),
            Next::Finish(EndReason::Lost, Some(_))
        ));
        assert!(matches!(
            classify(closed(1008, "data provider unavailable")),
            Next::Finish(EndReason::Protocol(_), None)
        ));
        assert!(matches!(
            classify(closed(1011, "data provider failed")),
            Next::Finish(EndReason::Lost, Some(_))
        ));
        // A code the table does not know is `Lost` with a note, never `Closed`.
        assert!(matches!(
            classify(closed(4321, "what")),
            Next::Finish(EndReason::Lost, Some(_))
        ));
        assert_eq!(classify(LinkEnd::Lost("reset".into())), Next::Resume);
        assert_eq!(
            classify(LinkEnd::Protocol("bad".into())),
            Next::Finish(EndReason::Protocol("bad".into()), None)
        );
        assert_eq!(
            classify(LinkEnd::TooBig),
            Next::Finish(EndReason::LimitExceeded(LimitKind::FramePayload), None)
        );
    }

    #[test]
    fn text_is_split_on_character_boundaries() {
        assert_eq!(split_text("", 8), Vec::<&str>::new());
        assert_eq!(split_text("abcdef", 4), vec!["abcd", "ef"]);
        // Two-byte and four-byte characters are never cut in the middle.
        let text = "aé😀é";
        for max in 4..12 {
            let pieces = split_text(text, max);
            assert_eq!(pieces.concat(), text, "max {max}");
            assert!(pieces.iter().all(|p| !p.is_empty() && p.len() <= max));
        }
        // A limit below the longest character is raised, so the loop always advances.
        assert_eq!(split_text("😀😀", 1), vec!["😀", "😀"]);
    }

    #[test]
    fn the_cell_size_goes_only_as_a_pair() {
        assert_eq!(
            resize_args(80, 24, None),
            json!({"columns": 80, "rows": 24})
        );
        assert_eq!(
            resize_args(80, 24, Some((9, 18))),
            json!({"columns": 80, "rows": 24, "cell_width_px": 9, "cell_height_px": 18})
        );
        assert_eq!(
            resize_args(80, 24, Some((9, 0))),
            json!({"columns": 80, "rows": 24})
        );
    }

    #[test]
    fn inputs_merge_and_refuse_by_the_queue_rules() {
        let inputs = Inputs::new(10);
        let write = |text: &str| {
            let text = text.to_owned();
            inputs.push(text.len(), |ticket| Job::Write { ticket, text })
        };
        assert_eq!(write("abc").ok(), Some(Ticket(1)));
        assert_eq!(write("def").ok(), Some(Ticket(2)));
        // 6 bytes are waiting; 5 more do not fit, and a refused input leaves no gap in the tickets.
        assert!(matches!(write("ghijk"), Err(PushFail::Full)));
        assert!(matches!(write("01234567890"), Err(PushFail::TooBig)));
        assert_eq!(write("g").ok(), Some(Ticket(3)));
        let Some(Batch::Write(tickets, text)) = inputs.next(100) else {
            panic!("a write batch");
        };
        assert_eq!(tickets, vec![Ticket(1), Ticket(2), Ticket(3)]);
        assert_eq!(text, "abcdefg");
        inputs.close();
        assert!(inputs.next(100).is_none());
        assert!(matches!(write("x"), Err(PushFail::Closed)));
    }
}

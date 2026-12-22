//! Byte streams on channels other than 0: terminal attachments and the event subscription (design sections 6.1,
//! 6.5 and decision D12).
//!
//! The reader thread of a connection delivers frames to a channel's queue and must never block on it. The bound
//! is a byte budget: the core sends only what the viewer has given credit for, so the bytes received and not yet
//! acknowledged can never legitimately exceed the credit the viewer granted. A stream that goes past its budget is
//! ended with `LimitExceeded`; no queue drops terminal bytes silently.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use super::connection::{Connection, Shared, closed_error};
use super::frame::{self, kind};
use crate::error::{Error, ErrorKind};
use crate::limits::LimitKind;

// The acknowledgement mode is a backend-neutral type (it is part of `AttachOptions`); it stays reachable here.
pub use crate::stream::AckMode;

/// How a channel is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChannelConfig {
    /// Credit given to the core at once, on top of its own initial credit. A burst of output then waits in the
    /// viewer's queue (bounded by the budget) and not in the core, which throws a backlog over 4 MiB away.
    pub extra_credit: usize,
    /// When credit goes back to the core.
    pub ack: AckMode,
}

/// How the tracking of a terminal's size owner starts on a channel (`size_control` of dogr-backend).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SizeStart {
    /// The columns the attach asked for.
    pub(crate) cols: u16,
    /// The rows the attach asked for.
    pub(crate) rows: u16,
    /// Whether this viewer counts as the size leader until the core's first `SIZE_CONTROL` frame tells: `true` for an
    /// attach that takes the size, `false` for a passive one (a resize sent before that frame must not take it).
    // TEST:herdr_attach[a_passive_attach_does_not_take_the_size]
    pub(crate) leads: bool,
}

impl ChannelConfig {
    /// The credit every stream starts with, given by the core itself (256 KiB).
    pub const CORE_CREDIT: usize = 256 << 10;
    /// Bytes allowed over the credit before a stream is ended: one frame's worth of rounding in the core.
    const SLACK: usize = 64 << 10;

    /// The most bytes a well-behaved core can have outstanding, plus a little slack: the stream's byte budget.
    pub(crate) fn budget(&self) -> usize {
        Self::CORE_CREDIT
            .saturating_add(self.extra_credit)
            .saturating_add(Self::SLACK)
    }
}

/// Why a channel ended.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ChannelEnd {
    /// The core closed the channel; the payload is its reason (a program that exited, a removed terminal).
    Closed(Value),
    /// The connection to the core dropped. The program most likely still runs: attaching again may work.
    Lost,
    /// The caller closed the connection.
    Detached,
    /// A limit was exceeded.
    LimitExceeded(LimitKind),
    /// The core broke the protocol; the text holds no secrets.
    Protocol(String),
}

/// One ordered item of a channel.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ChannelItem {
    /// Stream bytes. Counted against the budget until acknowledged.
    Data(Vec<u8>),
    /// The core told an observer that the grid size changed. Ordered with the data around it.
    Resize {
        /// Columns.
        cols: u16,
        /// Rows.
        rows: u16,
    },
    /// The channel is over; nothing follows.
    End(ChannelEnd),
}

/// What the reader thread and the consumer share about one channel's flow.
pub(crate) struct Flow {
    /// Bytes received and not yet acknowledged.
    pub(crate) in_flight: AtomicUsize,
    /// The most `in_flight` may reach.
    pub(crate) budget: usize,
    /// Resize items queued and not yet taken. They carry no stream bytes, so they have their own small bound.
    pub(crate) resizes: AtomicUsize,
    /// Set once the channel was detached on purpose or ended.
    pub(crate) detached: AtomicBool,
    /// Whether `SIZE_CONTROL` frames drive size ownership on this channel (`dogr-backend`).
    pub(crate) size_control: AtomicBool,
    /// Whether the core last reported this viewer as the size leader (`SIZE_CONTROL` bit 0).
    pub(crate) leads: AtomicBool,
    /// Packed `(cols << 16) | rows` of the last size observed or attached with (`0` while unset).
    pub(crate) last_size: AtomicU32,
    /// Why the channel ended, set together with `detached` by whoever ended it first. A sender that finds the
    /// channel gone reads it to say why.
    pub(crate) end: Mutex<Option<ChannelEnd>>,
}

impl Flow {
    /// Marks the channel as over and remembers why. Only the first reason is kept.
    ///
    /// # Parameters
    /// - `end`: why the channel ended.
    ///
    /// # Returns
    /// `true` when this call ended the channel, `false` when it was over already (its reason is unchanged).
    pub(crate) fn finish(&self, end: &ChannelEnd) -> bool {
        let first = {
            let mut slot = self.end.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some(end.clone());
                true
            } else {
                false
            }
        };
        // After the reason, so a sender that sees the flag finds the reason too.
        self.detached.store(true, Ordering::SeqCst);
        first
    }

    /// Configures `SIZE_CONTROL` tracking on this channel before frames arrive on it.
    ///
    /// # Parameters
    /// - `start`: how the tracking starts, or `None` when `SIZE_CONTROL` frames do not drive the size leadership.
    pub(crate) fn configure_size_control(&self, start: Option<SizeStart>) {
        self.size_control.store(start.is_some(), Ordering::SeqCst);
        self.leads
            .store(start.is_some_and(|start| start.leads), Ordering::SeqCst);
        // An attach always asks for a grid with cells, so the packed size of a tracked channel is never 0.
        let packed = start.map_or(0, |start| {
            (u32::from(start.cols) << 16) | u32::from(start.rows)
        });
        self.last_size.store(packed, Ordering::SeqCst);
    }
}

/// The most resize items one channel may hold untaken.
pub(crate) const MAX_PENDING_RESIZES: usize = 1024;

/// The reader thread's end of a channel.
pub(crate) struct Sink {
    /// Where items go.
    pub(crate) tx: Sender<ChannelItem>,
    /// The flow accounting shared with the consumer.
    pub(crate) flow: Arc<Flow>,
}

/// What the reader hands to the caller of `open_channel`: everything but the connection.
pub(crate) struct ChannelCore {
    /// The channel number.
    pub(crate) id: u32,
    /// The item queue.
    pub(crate) rx: Receiver<ChannelItem>,
    /// The flow accounting.
    pub(crate) flow: Arc<Flow>,
    /// The configuration it was opened with.
    pub(crate) config: ChannelConfig,
}

impl ChannelCore {
    /// Makes the two ends of a new channel.
    ///
    /// # Parameters
    /// - `id`: the channel number the core chose.
    /// - `config`: how the channel was opened.
    pub(crate) fn new(id: u32, config: ChannelConfig) -> (ChannelCore, Sink) {
        let (tx, rx) = std::sync::mpsc::channel();
        let flow = Arc::new(Flow {
            in_flight: AtomicUsize::new(0),
            budget: config.budget(),
            resizes: AtomicUsize::new(0),
            detached: AtomicBool::new(false),
            size_control: AtomicBool::new(false),
            leads: AtomicBool::new(false),
            last_size: AtomicU32::new(0),
            end: Mutex::new(None),
        });
        (
            ChannelCore {
                id,
                rx,
                flow: flow.clone(),
                config,
            },
            Sink { tx, flow },
        )
    }
}

/// The sending and control side of a channel. Cheap to clone; every clone refers to the same channel and keeps the
/// connection alive.
#[derive(Clone)]
pub struct ChannelHandle {
    /// The channel number.
    id: u32,
    /// The connection the channel lives on.
    conn: Connection,
    /// The flow accounting.
    flow: Arc<Flow>,
}

impl ChannelHandle {
    /// The channel number on the wire.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Queues one frame for the writer thread.
    ///
    /// # Errors
    /// `Closed` when the channel was detached or the connection ended, `LimitExceeded` when the payload is over
    /// the frame limit or the writer queue is full.
    fn send(&self, kind: u8, payload: &[u8]) -> Result<(), Error> {
        self.ensure_open()?;
        self.conn.shared().send_frame(self.id, kind, payload)
    }

    /// Fails with `Closed` when the channel is over, whatever ended it (a detach, the core's close, a lost line).
    ///
    /// Every send asks this first, an empty one included: an empty input has nothing to write, but it must not
    /// report success for a stream that no longer exists.
    // TEST:herdr_boundaries[empty_input_cannot_succeed_after_the_attachment_is_dropped,
    // empty_automatic_reply_cannot_be_queued_after_detach]
    fn ensure_open(&self) -> Result<(), Error> {
        if self.flow.detached.load(Ordering::SeqCst) {
            return Err(Error::new(ErrorKind::Closed, "the channel was detached"));
        }
        Ok(())
    }

    /// Why the channel ended, once it has (the core closed it, the connection dropped, or a side detached it).
    pub fn ended(&self) -> Option<ChannelEnd> {
        self.flow
            .end
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Sends bytes to the program as one unit: split into frames that are queued together or not at all.
    ///
    /// # Parameters
    /// - `kind`: the frame kind (`DATA` or `AUTOMATIC_INPUT`).
    /// - `bytes`: the bytes; an empty slice sends nothing, but still fails when the channel is over.
    ///
    /// # Errors
    /// `Closed` when the channel was detached or the connection ended, `LimitExceeded` when the writer queue cannot
    /// take all of it; nothing is queued then.
    // TEST:herdr_attach[a_full_queue_is_an_error_and_nothing_is_split]
    pub(crate) fn send_whole(&self, kind: u8, bytes: &[u8]) -> Result<(), Error> {
        self.ensure_open()?;
        if bytes.is_empty() {
            return Ok(());
        }
        self.conn.shared().send_frames(self.id, kind, bytes)
    }

    /// Sends bytes to the program (typed input).
    ///
    /// # Parameters
    /// - `bytes`: the bytes; an empty slice sends nothing, but still fails when the channel is over.
    ///
    /// # Errors
    /// `Closed` when the channel has ended, `LimitExceeded` when the frame is larger than the wire allows.
    pub fn send_data(&self, bytes: &[u8]) -> Result<(), Error> {
        if bytes.is_empty() {
            return self.ensure_open();
        }
        self.send(kind::DATA, bytes)
    }

    /// Sends terminal-generated reply bytes that are not human activity (frame kind 6).
    ///
    /// The caller must have checked that the core advertised `automatic_input` in its hello **and** confirmed it in
    /// the attach reply; otherwise the bytes must go as ordinary data.
    ///
    /// # Parameters
    /// - `bytes`: the reply bytes; an empty slice sends nothing, but still fails when the channel is over.
    pub fn send_automatic(&self, bytes: &[u8]) -> Result<(), Error> {
        if bytes.is_empty() {
            return self.ensure_open();
        }
        self.send(kind::AUTOMATIC_INPUT, bytes)
    }

    /// Tells the core this viewer's grid size.
    ///
    /// # Parameters
    /// - `cols`: columns.
    /// - `rows`: rows.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), Error> {
        let mut payload = cols.to_le_bytes().to_vec();
        payload.extend_from_slice(&rows.to_le_bytes());
        self.send(kind::RESIZE, &payload)
    }

    /// Tells the core whether this viewer has focus.
    ///
    /// # Parameters
    /// - `focused`: whether the viewer has focus.
    pub fn focus(&self, focused: bool) -> Result<(), Error> {
        self.send(kind::FOCUS, &[u8::from(focused)])
    }

    /// Sends this viewer's display facts (colors, cell size) as the JSON the core expects.
    ///
    /// # Parameters
    /// - `facts`: the `Display` object of the core's schema.
    pub fn facts(&self, facts: &Value) -> Result<(), Error> {
        self.send(kind::FACTS, facts.to_string().as_bytes())
    }

    /// Gives credit to the core without touching the byte accounting (the extra credit at attach time).
    ///
    /// # Parameters
    /// - `bytes`: how many bytes of credit.
    pub(crate) fn grant(&self, bytes: usize) -> Result<(), Error> {
        let mut left = bytes;
        while left > 0 {
            let part = left.min(u32::MAX as usize);
            self.conn.shared().send_credit(self.id, part as u32);
            left -= part;
        }
        Ok(())
    }

    /// Tells the library that `bytes` of stream data were processed: they leave the in-flight count and the same
    /// amount of credit goes back to the core (decision D12). With [`AckMode::OnTake`] the channel does this by
    /// itself and a call is not needed.
    ///
    /// # Parameters
    /// - `bytes`: how many bytes were processed.
    // TEST:herdr_wire[a_burst_is_held_back_until_acknowledged]
    pub fn acknowledge(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        // Never go below zero when a consumer acknowledges more than it received.
        let took = self
            .flow
            .in_flight
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                Some(n.saturating_sub(bytes))
            })
            .map_or(0, |before| before.min(bytes));
        if took > 0 && !self.flow.detached.load(Ordering::SeqCst) {
            let _ = self.grant(took);
        }
    }

    /// Bytes received and not yet acknowledged.
    pub fn in_flight(&self) -> usize {
        self.flow.in_flight.load(Ordering::SeqCst)
    }

    /// Ends the channel from this side: the core is told with an empty CLOSE frame and nothing more is delivered.
    /// Doing it twice does nothing.
    pub fn detach(&self) {
        if !self.flow.finish(&ChannelEnd::Detached) {
            return;
        }
        self.conn.shared().remove_channel(self.id);
        if let Ok(frame) = frame::encode(self.id, kind::CLOSE, &[], 0) {
            self.conn.shared().send_control(frame);
        }
    }

    /// Turns `SIZE_CONTROL` tracking off on this channel: the core did not confirm it.
    pub(crate) fn drop_size_control(&self) {
        self.flow.configure_size_control(None);
    }

    /// Whether the core last marked this attachment as the size leader.
    pub(crate) fn leads(&self) -> bool {
        self.flow.leads.load(Ordering::SeqCst)
    }

    /// Updates the local size-leadership state (for example right after sending `FOCUS(1)`).
    pub(crate) fn set_leads(&self, leads: bool) {
        self.flow.leads.store(leads, Ordering::SeqCst);
    }
}

/// The receiving side of a channel. Dropping it detaches the channel.
pub struct Channel {
    /// The control side (also used to acknowledge and to detach).
    handle: ChannelHandle,
    /// The item queue.
    rx: Receiver<ChannelItem>,
    /// When credit goes back.
    ack: AckMode,
    /// What the core said when the channel opened (the attach or subscribe reply).
    reply: Value,
}

impl Channel {
    /// Builds a channel from what the reader made.
    ///
    /// # Parameters
    /// - `core`: the reader's end.
    /// - `conn`: the connection.
    /// - `reply`: the reply that opened the channel.
    pub(crate) fn new(core: ChannelCore, conn: Connection, reply: Value) -> Channel {
        let handle = ChannelHandle {
            id: core.id,
            conn,
            flow: core.flow,
        };
        Channel {
            handle,
            rx: core.rx,
            ack: core.config.ack,
            reply,
        }
    }

    /// The control side; clone it to send input from another thread.
    pub fn handle(&self) -> ChannelHandle {
        self.handle.clone()
    }

    /// What the core answered when the channel opened (for `terminal.attach`: the terminal record and which
    /// features it confirmed).
    pub fn reply(&self) -> &Value {
        &self.reply
    }

    /// Counts a taken item and, in `OnTake` mode, returns its credit.
    fn taken(&self, item: ChannelItem) -> ChannelItem {
        match (&item, self.ack) {
            (ChannelItem::Data(bytes), AckMode::OnTake) => self.handle.acknowledge(bytes.len()),
            (ChannelItem::Resize { .. }, _) => {
                let _ =
                    self.handle
                        .flow
                        .resizes
                        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                            Some(n.saturating_sub(1))
                        });
            }
            _ => {}
        }
        item
    }

    /// Waits for the next item.
    ///
    /// # Parameters
    /// - `timeout`: the longest wait.
    ///
    /// # Returns
    /// The item, or `Err(Timeout)` when none came, or `Err(Disconnected)` after the `End` item was taken.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<ChannelItem, RecvTimeoutError> {
        self.rx.recv_timeout(timeout).map(|item| self.taken(item))
    }

    /// Takes the next item if there is one.
    ///
    /// # Returns
    /// The item, `Err(Empty)` when none is waiting, or `Err(Disconnected)` after the `End` item was taken.
    pub fn try_recv(&self) -> Result<ChannelItem, TryRecvError> {
        self.rx.try_recv().map(|item| self.taken(item))
    }

    /// Waits without a limit for the next item; `None` once the channel is over and its `End` item was taken.
    pub fn recv(&self) -> Option<ChannelItem> {
        self.rx.recv().ok().map(|item| self.taken(item))
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.handle.detach();
    }
}

/// The error for a payload the writer queue refused.
///
/// # Parameters
/// - `shared`: the connection's shared state, to find out whether it ended.
pub(crate) fn queue_error(shared: &Shared, full: bool) -> Error {
    if full {
        Error::new(ErrorKind::LimitExceeded, "the writer queue is full")
    } else {
        closed_error(&shared.close_reason())
    }
}

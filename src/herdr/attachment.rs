//! Attaching to one terminal of a herdr-core (design section 6): the channel that `terminal.attach` opens becomes
//! the neutral [`Attachment`].
//!
//! DOGR: derived from herdr-app `src/hc.rs` at 2d1464e (Apache-2.0, see NOTICE): the attach request, the display
//! facts, the three input frame kinds and the way a program's end is read from the CLOSE payload. The ordered
//! input queue, the attach modes, the paste rules, the classification of an end and the counters are new.
//!
//! What herdr does not say, this adapter does not invent: it never sends `Restore` (the core repaints the screen
//! as ordinary output), never sends `InputFailed` (the one writer queue accepts or refuses an input at once, and a
//! write that fails later ends the whole attachment as `Lost`), and only reports `Resize` to an observer that
//! asked for it and was confirmed.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::channel::{Channel, ChannelConfig, ChannelEnd, ChannelHandle, ChannelItem, SizeStart};
use super::connection::Connection;
use super::frame::kind;
use crate::attachment::{Attachment, AttachmentControl, ItemSource, next_generation};
use crate::cancel::CallOptions;
use crate::error::{ActionRequired, Error, ErrorKind};
use crate::model::{Capability, PaneId, Size};
use crate::stream::{
    AttachMode, AttachOptions, AutomaticOutcome, DisplayFacts, EndReason, Input, InputError,
    OwnershipOutcome, ResizeOutcome, SizeClaim, StreamItem, Ticket,
};

/// The text a terminal puts before pasted text when the program asked for bracketed paste.
const PASTE_START: &[u8] = b"\x1b[200~";
/// The text that ends a bracketed paste.
const PASTE_END: &str = "\x1b[201~";

impl Connection {
    /// Attaches to one terminal and returns its stream.
    ///
    /// The call waits for the core's reply. The first items of the stream are whatever the core sends next (it
    /// repaints the screen as ordinary output); this adapter never produces a `Restore`.
    ///
    /// # Parameters
    /// - `pane`: the terminal to attach to; its native id is the core's own terminal address (`t7`, `box/t7`).
    /// - `size`: this client's grid size. Sent even by an observer, because the core requires it; an observer's size
    ///   changes nothing.
    /// - `options`: the mode, the history lines, the credit and the display facts.
    /// - `call`: the deadline and the cancel token of the attach request.
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` when `size` has no columns or no rows (nothing is sent: the
    /// same rule as [`crate::AttachmentHandle::resize`]); `Unsupported` when the core cannot attach; `NotFound` and
    /// the other kinds of the core's own refusals as [`Connection::call`] maps them; `Timeout` and `Cancelled` as
    /// for any call.
    // TEST:herdr_attach[attach_sends_the_size_history_and_display_facts, an_observer_changes_nothing,
    // a_refused_attach_is_an_error]
    // TEST:herdr_boundaries[an_attach_cannot_accept_a_zero_sided_grid]
    pub fn attach(
        &self,
        pane: &PaneId,
        size: Size,
        options: &AttachOptions,
        call: CallOptions,
    ) -> Result<Attachment, Error> {
        // A grid with no cells cannot be drawn, and a later resize refuses it too; the observer's size is sent as
        // well, so the rule holds for both modes.
        if size.cols == 0 || size.rows == 0 {
            return Err(Error::new(
                ErrorKind::Protocol,
                "a size needs columns and rows above zero",
            )
            .with_action(ActionRequired::InvalidInput));
        }
        if !self.has_method("terminal.attach") {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "the core cannot attach to a terminal",
            ));
        }
        let observe = options.mode == AttachMode::Observe;
        // Only an observer gets resize notices; a controller learns its size from the terminal record (or
        // `SIZE_CONTROL` when the backend announces `size_control`).
        let want_resizes = observe && self.has_feature("resize_notifications");
        let want_size_control = !observe && self.has_feature("size_control");
        let mut params = json!({
            "terminal": pane.0.native,
            "observe": observe,
            "resize_notifications": want_resizes,
            "history": options.history_lines,
            "cols": size.cols,
            "rows": size.rows,
            "display": display_json(&options.display),
        });
        if want_size_control {
            params["size_control"] = json!(true);
        }
        // The core's word for "join without becoming the viewer whose size counts" (it uses it itself when it attaches
        // again after a lost connection). An observer never has the size, so it needs no such word.
        let passive = !observe && options.passive;
        if passive {
            params["resumed"] = json!(true);
        }
        let channel = self.open_channel_with(
            "terminal.attach",
            params,
            call,
            ChannelConfig {
                extra_credit: options.extra_credit,
                ack: options.ack,
            },
            want_size_control.then_some(SizeStart {
                cols: size.cols,
                rows: size.rows,
                leads: !passive,
            }),
        )?;
        // A feature is only in force when the core listed it in its hello AND confirmed it in this reply.
        let confirmed =
            |name: &str| channel.reply().get(name).and_then(Value::as_bool) == Some(true);
        let size_control = want_size_control && confirmed("size_control");
        if want_size_control && !size_control {
            channel.handle().drop_size_control();
        }
        let automatic =
            !observe && self.has_feature("automatic_input") && confirmed("automatic_input");
        let mut capabilities = Vec::new();
        if automatic {
            capabilities.push(Capability::AutomaticReplies);
        }
        if want_resizes && confirmed("resize_notifications") {
            capabilities.push(Capability::ResizeNotifications);
        }
        let handle = channel.handle();
        let control = HerdrControl {
            handle: handle.clone(),
            automatic,
            size_control,
            queue_limit: self.limits().writer_queue_bytes,
            next_ticket: AtomicU64::new(1),
        };
        let source = HerdrSource {
            channel,
            handle,
            pending: VecDeque::new(),
            finished: false,
            note: None,
        };
        Ok(Attachment::new(
            next_generation(),
            options.mode,
            capabilities,
            Box::new(source),
            Box::new(control),
        ))
    }
}

/// Writes display facts as the `Display` object of the core's schema: `#rrggbb` colors and the cell size. A fact the
/// client does not know is left out, so the core keeps what it has.
///
/// # Parameters
/// - `facts`: what the client's terminal looks like.
pub(super) fn display_json(facts: &DisplayFacts) -> Value {
    let hex = |rgb: [u8; 3]| format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
    let mut out = Map::new();
    if let Some(rgb) = facts.fg {
        out.insert("fg".into(), json!(hex(rgb)));
    }
    if let Some(rgb) = facts.bg {
        out.insert("bg".into(), json!(hex(rgb)));
    }
    if let Some(rgb) = facts.cursor {
        out.insert("cursor".into(), json!(hex(rgb)));
    }
    if let Some((w, h)) = facts.cell_px {
        out.insert("cell".into(), json!([w, h]));
    }
    Value::Object(out)
}

/// The bytes a paste becomes.
///
/// With bracketed paste the text is wrapped in the two markers, and any end marker inside it is removed first, over
/// and over until none is left (removing one can join the pieces around it into a new one), so pasted text can never
/// end the paste early and type the rest as commands. Without it, line breaks become carriage returns, which is
/// what the Return key sends.
///
/// # Parameters
/// - `text`: the pasted text.
/// - `bracketed`: whether the program turned on bracketed paste.
// TEST:herdr_attach[paste_follows_the_terminals_bracketed_mode]
pub(crate) fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let mut clean = text.to_owned();
        while clean.contains(PASTE_END) {
            clean = clean.replace(PASTE_END, "");
        }
        let mut out = Vec::with_capacity(clean.len() + PASTE_START.len() + PASTE_END.len());
        out.extend_from_slice(PASTE_START);
        out.extend_from_slice(clean.as_bytes());
        out.extend_from_slice(PASTE_END.as_bytes());
        out
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// How a CLOSE from the core ended the stream.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Close {
    /// The program's exit, when the core said the program is done.
    pub(crate) exited: Option<StreamItem>,
    /// What the attachment's end is called.
    pub(crate) end: EndReason,
    /// A short text for logs when the reason was not one this adapter knows; capped, without secrets.
    pub(crate) note: Option<String>,
}

/// Reads the payload of a CLOSE frame the core sent.
///
/// The reason words are the core's (`runtime.rs` `record_finish`): `exited`, `signaled` and `killed` mean the program
/// is done, so the terminal is `Closed`; `holder_lost`, `server_stop` and `stopped_by_restart` mean the terminal may
/// come back, so the stream is `Lost`. An empty payload (the line to a remote machine was lost, or the machine was
/// removed) and any word this adapter does not know are `Lost` as well, with a note: guessing `Closed` could stop a
/// client from reattaching to a terminal that still runs.
///
/// # Parameters
/// - `payload`: the parsed payload; `Null` when it was empty or not JSON.
// TEST:herdr_attach[a_close_is_classified_by_a_known_table]
pub(crate) fn classify_close(payload: &Value) -> Close {
    let number = |name: &str| {
        payload
            .get(name)
            .and_then(Value::as_i64)
            .and_then(|n| i32::try_from(n).ok())
    };
    match payload.get("reason").and_then(Value::as_str) {
        Some("exited" | "signaled" | "killed") => Close {
            exited: Some(StreamItem::Exited {
                exit_code: number("exit_code"),
                signal: number("signal"),
            }),
            end: EndReason::Closed,
            note: None,
        },
        Some("holder_lost" | "server_stop" | "stopped_by_restart") => Close {
            exited: None,
            end: EndReason::Lost,
            note: None,
        },
        Some(other) => Close {
            exited: None,
            end: EndReason::Lost,
            note: Some(capped(&format!("the core closed the stream: {other}"))),
        },
        None => Close {
            exited: None,
            end: EndReason::Lost,
            note: Some("the core closed the stream without a reason".into()),
        },
    }
}

/// Cuts a text to 200 characters so a note can never grow without bound.
///
/// # Parameters
/// - `text`: the text.
fn capped(text: &str) -> String {
    text.chars().take(200).collect()
}

/// What an ended channel is called to a client.
///
/// # Parameters
/// - `end`: why the channel ended.
fn end_reason(end: &ChannelEnd) -> EndReason {
    match end {
        ChannelEnd::Closed(payload) => classify_close(payload).end,
        ChannelEnd::Lost => EndReason::Lost,
        ChannelEnd::Detached => EndReason::Detached,
        ChannelEnd::LimitExceeded(limit) => EndReason::LimitExceeded(*limit),
        ChannelEnd::Protocol(text) => EndReason::Protocol(text.clone()),
    }
}

/// The calls of one herdr attachment. Every input goes through the connection's one writer queue, so the order of
/// the calls is the order on the wire, whoever made them.
struct HerdrControl {
    /// The channel's sending side.
    handle: ChannelHandle,
    /// Whether the core confirmed `automatic_input` for this attachment.
    automatic: bool,
    /// Whether the core confirmed `size_control` (`dogr-backend`) for this attachment.
    size_control: bool,
    /// The most bytes the writer queue holds; a bigger input can never be queued whole.
    queue_limit: usize,
    /// The number of the next ticket.
    next_ticket: AtomicU64,
}

impl HerdrControl {
    /// Turns a failed send into the error a client sees.
    ///
    /// The channel's own reason wins, because it tells why the stream is over (the program exited, the line was
    /// lost); a full queue is the only failure that leaves the stream open.
    ///
    /// # Parameters
    /// - `error`: what the connection said.
    fn input_error(&self, error: Error) -> InputError {
        if let Some(end) = self.handle.ended() {
            return InputError::Ended(end_reason(&end));
        }
        match error.kind {
            ErrorKind::LimitExceeded => InputError::Full,
            _ => InputError::Ended(EndReason::Lost),
        }
    }

    /// Queues bytes as one unit.
    ///
    /// # Parameters
    /// - `frame_kind`: `DATA` or `AUTOMATIC_INPUT`.
    /// - `bytes`: the bytes.
    // TEST:herdr_attach[a_full_queue_is_an_error_and_nothing_is_split]
    fn queue(&self, frame_kind: u8, bytes: &[u8]) -> Result<(), InputError> {
        if bytes.len() > self.queue_limit {
            return Err(InputError::Unsupported(
                "the input is larger than the connection's writer queue".into(),
            ));
        }
        self.handle
            .send_whole(frame_kind, bytes)
            .map_err(|error| self.input_error(error))
    }
}

impl AttachmentControl for HerdrControl {
    fn send(&self, input: Input) -> Result<Ticket, InputError> {
        let bytes = match input {
            Input::Bytes(bytes) => bytes,
            Input::Paste {
                text,
                bracketed_hint,
            } => paste_bytes(&text, bracketed_hint),
        };
        self.queue(kind::DATA, &bytes)?;
        Ok(Ticket(self.next_ticket.fetch_add(1, Ordering::Relaxed)))
    }

    fn send_automatic(&self, bytes: &[u8]) -> Result<AutomaticOutcome, InputError> {
        // Without the confirmation the replies go as ordinary data: the program still gets its answer, but the
        // core counts it as typing.
        let frame_kind = if self.automatic {
            kind::AUTOMATIC_INPUT
        } else {
            kind::DATA
        };
        self.queue(frame_kind, bytes)?;
        Ok(AutomaticOutcome::Queued)
    }

    // TEST:herdr_attach[size_control_tracks_leadership_and_avoids_passive_steal]
    fn resize(&self, cols: u16, rows: u16) -> Result<ResizeOutcome, InputError> {
        if self.size_control && !self.handle.leads() {
            // While another viewer leads under `size_control`, record our preferred grid without stealing size.
            self.handle
                .facts(&json!({ "size": { "cols": cols, "rows": rows } }))
                .map_err(|error| self.input_error(error))?;
            return Ok(ResizeOutcome::NotOwner);
        }
        // The core decides whether this viewer is the one that sets the size; it does not answer, so the outcome
        // is "asked". The size that took effect arrives with the terminal record.
        self.handle
            .resize(cols, rows)
            .map_err(|error| self.input_error(error))?;
        Ok(ResizeOutcome::Accepted)
    }

    // TEST:herdr_attach[focus_does_not_take_the_size_of_another_viewer]
    fn set_focus(&self, focused: bool) -> Result<(), InputError> {
        // The core counts a gained focus as a claim of the size, and passes both changes on to a program that asked for
        // focus reports. While another viewer leads, neither may happen: the size is that viewer's, and so is the focus.
        if self.size_control && !self.handle.leads() {
            return Ok(());
        }
        self.handle
            .focus(focused)
            .map_err(|error| self.input_error(error))
    }

    // TEST:herdr_attach[there_is_no_size_owner_to_claim, size_control_tracks_leadership_and_avoids_passive_steal]
    fn claim_size(&self, claim: SizeClaim) -> Result<OwnershipOutcome, InputError> {
        if !self.size_control {
            return Ok(OwnershipOutcome::Unsupported);
        }
        match claim {
            SizeClaim::Take => {
                self.handle
                    .focus(true)
                    .map_err(|error| self.input_error(error))?;
                // Optimistically mark ourselves leader so an immediately queued `resize` goes as `RESIZE`, not `FACTS`.
                self.handle.set_leads(true);
                Ok(OwnershipOutcome::Accepted)
            }
            SizeClaim::Request => {
                if self.handle.leads() {
                    Ok(OwnershipOutcome::Accepted)
                } else {
                    // The core keeps no line of waiting viewers.
                    Ok(OwnershipOutcome::NotOwner)
                }
            }
        }
    }

    fn set_display_facts(&self, facts: &DisplayFacts) -> Result<(), InputError> {
        self.handle
            .facts(&display_json(facts))
            .map_err(|error| self.input_error(error))
    }

    fn acknowledge(&self, bytes: usize) {
        self.handle.acknowledge(bytes);
    }

    fn in_flight(&self) -> usize {
        self.handle.in_flight()
    }

    fn detach(&self) {
        self.handle.detach();
    }
}

/// The items of one herdr attachment.
struct HerdrSource {
    /// The channel the core's frames arrive on. Dropping it detaches.
    channel: Channel,
    /// The channel's control side, to ask why it ended.
    handle: ChannelHandle,
    /// Items made from one channel item and not yet handed out (a program's exit comes before the end).
    pending: VecDeque<StreamItem>,
    /// Whether the `Ended` item was handed out; nothing follows it.
    finished: bool,
    /// What the end said that `EndReason` cannot hold.
    note: Option<String>,
}

impl HerdrSource {
    /// Hands out an item and remembers that the stream is over when it is the end.
    ///
    /// # Parameters
    /// - `item`: the item.
    fn give(&mut self, item: StreamItem) -> StreamItem {
        if matches!(item, StreamItem::Ended(_)) {
            self.finished = true;
            self.pending.clear();
        }
        item
    }

    /// The end this side asked for, once the attachment was detached from here. After it nothing but
    /// `Ended(Detached)` is handed out, so a consumer that detached never sees output that was still on its way.
    fn own_detach(&mut self) -> Option<StreamItem> {
        if self.handle.ended() == Some(ChannelEnd::Detached) {
            return Some(self.give(StreamItem::Ended(EndReason::Detached)));
        }
        None
    }

    /// Turns what the channel gave into stream items and returns the first.
    ///
    /// # Parameters
    /// - `item`: the channel's item.
    fn translate(&mut self, item: ChannelItem) -> StreamItem {
        match item {
            ChannelItem::Data(bytes) => StreamItem::Output(bytes),
            ChannelItem::Resize { cols, rows } => StreamItem::Resize {
                cols,
                rows,
                cell_px: None,
            },
            ChannelItem::End(ChannelEnd::Closed(payload)) => {
                let close = classify_close(&payload);
                self.note = close.note;
                if let Some(exited) = close.exited {
                    self.pending.push_back(StreamItem::Ended(close.end));
                    return exited;
                }
                StreamItem::Ended(close.end)
            }
            ChannelItem::End(end) => StreamItem::Ended(end_reason(&end)),
        }
    }
}

impl ItemSource for HerdrSource {
    fn recv_timeout(&mut self, timeout: Duration) -> Result<StreamItem, RecvTimeoutError> {
        if self.finished {
            return Err(RecvTimeoutError::Disconnected);
        }
        if let Some(ended) = self.own_detach() {
            return Ok(ended);
        }
        if let Some(item) = self.pending.pop_front() {
            return Ok(self.give(item));
        }
        match self.channel.recv_timeout(timeout) {
            Ok(item) => {
                if let Some(ended) = self.own_detach() {
                    return Ok(ended);
                }
                let first = self.translate(item);
                Ok(self.give(first))
            }
            Err(RecvTimeoutError::Timeout) => Err(RecvTimeoutError::Timeout),
            // The channel was removed without an end item: this side detached it while it waited.
            Err(RecvTimeoutError::Disconnected) => {
                Ok(self.give(StreamItem::Ended(EndReason::Detached)))
            }
        }
    }

    fn try_recv(&mut self) -> Result<StreamItem, TryRecvError> {
        if self.finished {
            return Err(TryRecvError::Disconnected);
        }
        if let Some(ended) = self.own_detach() {
            return Ok(ended);
        }
        if let Some(item) = self.pending.pop_front() {
            return Ok(self.give(item));
        }
        match self.channel.try_recv() {
            Ok(item) => {
                if let Some(ended) = self.own_detach() {
                    return Ok(ended);
                }
                let first = self.translate(item);
                Ok(self.give(first))
            }
            Err(TryRecvError::Empty) => Err(TryRecvError::Empty),
            Err(TryRecvError::Disconnected) => {
                Ok(self.give(StreamItem::Ended(EndReason::Detached)))
            }
        }
    }

    fn end_note(&self) -> Option<String> {
        self.note.clone()
    }
}

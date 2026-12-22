//! Terminal stream types shared by every backend (design section 6): what an attachment delivers, what a client
//! sends to it, and how it is opened.
//!
//! Nothing here depends on a backend. The adapters turn their own wire messages into these types, so the UI above
//! reads one kind of stream whatever backend runs the terminal.

use crate::limits::LimitKind;

/// When credit goes back to the backend (decision D12).
// TEST:herdr_wire[a_burst_is_held_back_until_acknowledged]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AckMode {
    /// Credit is returned when an item is taken from the stream. The benchmark's choice.
    #[default]
    OnTake,
    /// Credit is returned when the consumer calls `acknowledge`, after its terminal parser has processed the
    /// bytes. The desktop's choice. A consumer that forgets stalls its own stream.
    Explicit,
}

/// A color as red, green and blue.
pub type Rgb = [u8; 3];

/// What the client's own terminal looks like. The backend uses it to answer a program's color and cell-size
/// queries, so a field the client does not know stays `None`.
// TEST:herdr_attach[attach_sends_the_size_history_and_display_facts]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DisplayFacts {
    /// The default foreground color.
    pub fg: Option<Rgb>,
    /// The default background color.
    pub bg: Option<Rgb>,
    /// The cursor color.
    pub cursor: Option<Rgb>,
    /// The size of one cell in pixels, as width and height. The wire carries 16 bits, so a larger measured value
    /// cannot be expressed: the caller refuses it instead of cutting it.
    pub cell_px: Option<(u16, u16)>,
}

/// Whether an attachment may change the terminal.
// TEST:herdr_attach[an_observer_changes_nothing]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AttachMode {
    /// The client types, resizes and focuses like the terminal's own window.
    #[default]
    Control,
    /// The client only watches: every call that could change the terminal is refused by the library itself.
    Observe,
}

/// How an attachment is opened.
// TEST:herdr_attach[attach_sends_the_size_history_and_display_facts]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AttachOptions {
    /// Whether the client may change the terminal.
    pub mode: AttachMode,
    /// Lines of scrollback the first paint includes (main screen only). A benchmark states the value it used.
    pub history_lines: usize,
    /// Credit given to the backend at once, on top of its own initial credit. A burst of output then waits in the
    /// client's queue (bounded by the in-flight budget, section 6.5) and not in the backend.
    pub extra_credit: usize,
    /// When credit goes back to the backend.
    pub ack: AckMode,
    /// What the client's terminal looks like.
    pub display: DisplayFacts,
    /// Whether the attach leaves the terminal's size to the client that has it. `false` (the default) makes the new
    /// client the one whose size counts on a backend that follows the last active viewer (herdr-core, dogr-backend).
    /// `true` is for a client that attaches without a person asking for this terminal: another client keeps the size,
    /// and only when no client has it does this one get it, provided that it asks for the grid the terminal has now.
    /// A Rex attach never takes the size, so it changes nothing there.
    // TEST:herdr_attach[a_passive_attach_does_not_take_the_size]
    pub passive: bool,
}

/// One ordered item of an attachment's stream.
///
/// The enum is `non_exhaustive`: more kinds may join, so a consumer keeps a catch-all arm.
// TEST:herdr_attach[output_resize_and_the_end_arrive_in_order]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StreamItem {
    /// The terminal's state at attach time in a backend-specific format. At most once, and only first. herdr-core
    /// never sends one: its first paint is plain output.
    Restore(Restore),
    /// Program output bytes, in order.
    Output(Vec<u8>),
    /// The terminal's effective size changed.
    Resize {
        /// Columns.
        cols: u16,
        /// Rows.
        rows: u16,
        /// The cell size in pixels, when the backend says it.
        cell_px: Option<(u16, u16)>,
    },
    /// The terminal's default colors changed (Rex `theme` message). Each one replaces the one before it.
    Theme(Theme),
    /// An accepted input failed after it was queued (D15). The ticket is the one `send` returned.
    InputFailed {
        /// The ticket of the failed input.
        ticket: Ticket,
        /// What went wrong.
        error: InputError,
    },
    /// The program ended; the stream may stay open until `Ended`.
    Exited {
        /// The exit code, when the program exited.
        exit_code: Option<i32>,
        /// The signal number, when a signal ended it.
        signal: Option<i32>,
    },
    /// The attachment is over; nothing follows. The reason says whether attaching again can help.
    Ended(EndReason),
}

/// Whether a terminal theme is light or dark, as a program can ask for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorScheme {
    /// Dark text on a light background.
    Light,
    /// Light text on a dark background.
    Dark,
}

/// The default colors of a terminal (the Rex `theme` message). A color that is `None` is the terminal's built-in one.
// TEST:rex::terminal::tests[a_theme_message_becomes_a_theme_item]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Theme {
    /// The default text color.
    pub foreground: Option<Rgb>,
    /// The default background color.
    pub background: Option<Rgb>,
    /// The cursor color.
    pub cursor: Option<Rgb>,
    /// Changes to the 256-color palette as (index, color); colors not listed keep their built-in values.
    pub palette: Vec<(u8, Rgb)>,
    /// Light or dark, when the backend says it; `None` lets the consumer decide from the background.
    pub scheme: Option<ColorScheme>,
}

/// Why an attachment ended.
// TEST:herdr_attach[a_close_is_classified_by_a_known_table]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EndReason {
    /// The caller detached.
    Detached,
    /// The terminal is finished or gone for good (herdr: the program exited or the terminal was removed; Rex: block
    /// closed). Do not reattach.
    Closed,
    /// The backend ended the stream normally (Rex close code 1000).
    StreamEnded,
    /// The connection was lost, or the backend said something this library does not know, and the adapter could
    /// not continue the same stream. Attaching again may work and produces a new attachment with a new `Restore`.
    Lost,
    /// The consumer fell too far behind and the backend dropped the stream (Rex close code 1013). Attach again.
    Overrun,
    /// A configured limit was exceeded (section 7.3).
    LimitExceeded(LimitKind),
    /// The backend broke its protocol; the text has no secrets.
    Protocol(String),
}

/// The initial state of a terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restore {
    /// How to read `bytes`.
    pub format: RestoreFormat,
    /// The complete encoded state.
    pub bytes: Vec<u8>,
}

/// Formats of an initial state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RestoreFormat {
    /// A Ghostty terminal snapshot of this format version.
    GhosttySnapshot {
        /// The snapshot format version.
        version: u16,
    },
}

/// Input a client sends to an attached terminal.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
// TEST:herdr_attach[paste_follows_the_terminals_bracketed_mode]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Input {
    /// Bytes as the terminal would receive them from a keyboard or a mouse.
    Bytes(Vec<u8>),
    /// Pasted text.
    Paste {
        /// The text.
        text: String,
        /// The client's own view of whether the program turned on bracketed paste.
        bracketed_hint: bool,
    },
}

/// The receipt of an accepted input. Numbers rise by one per attachment, starting at 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ticket(pub u64);

/// Why an input call failed. Nothing was sent unless the variant says it may have been.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
// TEST:herdr_attach[a_full_queue_is_an_error_and_nothing_is_split, input_after_the_end_says_why]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum InputError {
    /// The queue is full; nothing was queued.
    Full,
    /// The backend cannot carry this input, or the attachment may not send it; nothing was sent.
    Unsupported(String),
    /// The attachment is over.
    Ended(EndReason),
    /// The request may or may not have been applied; do not blindly repeat it.
    OutcomeUnknown,
}

/// What happened to terminal-generated reply bytes (design section 6.3).
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AutomaticOutcome {
    /// The bytes were queued for the program.
    Queued,
    /// The library dropped them on purpose (an observer, or a backend that answers queries itself). Counted.
    Suppressed,
}

/// What a resize request led to. It never promises a change of the effective size: that arrives as
/// `StreamItem::Resize` and in the pane's size.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResizeOutcome {
    /// The request was sent.
    Accepted,
    /// Another viewer controls the size; the client waits for a `Resize` item and does not reflow locally.
    NotOwner,
    /// This attachment may not or cannot resize (an observer).
    Unsupported,
}

/// How a client asks to drive a terminal's size (design section 6.4). Only a backend with an explicit owner of the
/// size has it: Rex has one per block, `dogr-backend` negotiates `size_control`, and `herdr-core` follows the last
/// active viewer and has none to claim.
// TEST:rex_data[a_size_claim_is_an_ordered_call, an_observer_cannot_claim_the_size]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeClaim {
    /// Become the owner at once, taking the size from the present owner.
    Take,
    /// Become the owner only when nobody owns the size; otherwise wait in line and get it when the owner gives it
    /// up or leaves.
    Request,
}

/// What a call about the ownership of the size led to. It never says who owns the size afterwards: that arrives as
/// `Pane.size_owner` in the world and as a `Resize` item.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
// TEST:rex_data[a_size_claim_is_an_ordered_call, an_observer_cannot_claim_the_size]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OwnershipOutcome {
    /// The call was queued, in order with the input and resizes before it.
    Accepted,
    /// Another client has the size and the backend has no line to wait in (dogr-backend, for `SizeClaim::Request`):
    /// nothing was sent. `SizeClaim::Take` would take it.
    NotOwner,
    /// This attachment may not or cannot own the size (an observer, or a backend without an owner of the size).
    Unsupported,
}

/// How much input an attachment has seen. Read it with `AttachmentHandle::counters`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AttachmentCounters {
    /// Automatic replies that were queued.
    pub automatic_queued: u64,
    /// Automatic replies that were dropped on purpose.
    pub automatic_suppressed: u64,
    /// Inputs and automatic replies that were refused with `Full` or `Unsupported`.
    pub inputs_rejected: u64,
}

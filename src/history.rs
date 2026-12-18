//! A terminal's history as pages of rows, and a search through it (design D58).
//!
//! dogr-backend keeps every line a terminal printed, on disk, and answers four questions about it. They go beyond
//! what the live screen and its attach stream can say:
//!
//! | Call | Question |
//! |---|---|
//! | [`TerminalHistory::history_metrics`] | how many rows does the terminal take at my width (for a scrollbar), and can they be read yet |
//! | [`TerminalHistory::history_fetch`] | give me a page of rows: the newest, or those before, after or around a place |
//! | [`TerminalHistory::history_copy`] | the text between two cells, as a selection would copy it |
//! | [`TerminalHistory::history_search`] | where in the whole history does a text occur, newest first |
//!
//! A client that draws the history itself (a scroll-back view that goes further than the screen's memory) asks for
//! rows at **its own width**: the backend lays the stored lines out for that width, so a window that is resized does
//! not need the history again from the beginning. A row is addressed by its [`HistoryAnchor`] (the line and which
//! wrapped row of it), never by a number that moves when new output arrives.
//!
//! The calls need the capabilities [`crate::Capability::PagedHistory`] (metrics, fetch and copy) and
//! [`crate::Capability::HistorySearch`] (search, and [`crate::Capability::RegexSearch`] for a search by regular
//! expression); a backend that lacks them answers `Unsupported` and a caller reads
//! [`crate::BackendInfo::supports`] first. herdr-core and Rex have none of them.
//!
//! The types follow the backend's own JSON (`schema/dgrn.openrpc.json` of dogr-backend), so a page can be written to
//! a file and read back; a field the backend adds later is ignored on reading.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cancel::CallOptions;
use crate::error::{ActionRequired, Error, ErrorKind};
use crate::model::{PaneId, Size};

/// A row's place in a terminal's lines: the line, and which row of the line it is at the width that was asked for.
///
/// The `seq` of a line never changes and never repeats, so an anchor stays good while new output arrives. `sub_wrap`
/// depends on the width: the same line can be one row at 200 columns and three at 80.
// TEST:history_wire[a_page_is_read_with_its_styles_and_links]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HistoryAnchor {
    /// The line's number, rising with every line the terminal ends.
    pub seq: u64,
    /// Which row of the line, from 0 (the line's first row).
    #[serde(default)]
    pub sub_wrap: u32,
}

impl HistoryAnchor {
    /// The first row of a line.
    ///
    /// * `seq` - the line's number.
    pub fn line(seq: u64) -> Self {
        Self { seq, sub_wrap: 0 }
    }

    /// The anchor as the backend writes it.
    fn wire(self) -> Value {
        json!({"seq": self.seq, "sub_wrap": self.sub_wrap})
    }
}

/// A place in the lines for a search to go on from: matches that start before this byte of this line, or in an older
/// line.
// TEST:history_wire[a_search_goes_on_from_its_cursor]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HistoryCursor {
    /// The line.
    pub seq: u64,
    /// A byte of the line's text. Matches that start at or after it are not wanted; 0 wants none of the line.
    pub byte_offset: u32,
}

/// What the backend saw when it was asked for the counts of a width.
///
/// The enum is `non_exhaustive`: a state this library does not know reads as [`HistoryState::Unknown`], which a
/// caller treats as "not usable now".
// TEST:history_wire[the_counts_are_read_and_a_width_not_counted_yet_says_building]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum HistoryState {
    /// The rows are counted and the stored lines are whole.
    Ok,
    /// The rows are counted, but some lines in between are missing (a stretch that was lost); reading goes on across
    /// the gap.
    Gap,
    /// The terminal keeps no stored history (the backend runs with it off): only the live screen can be read.
    Disabled,
    /// The width is being counted: ask again in about [`BUILDING_RETRY`].
    Building,
    /// A state this library does not know.
    #[serde(other)]
    Unknown,
}

/// How long a history call may take when the caller names no deadline: the backend may read its files, and a search
/// window can be long. The commands layer asks for the same wait ([`crate::commands::Command::deadline`]).
pub const HISTORY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The most rows the backend gives in one page; a viewer that asks for more gets this many. A viewer that keeps pages
/// (the desktop's History mode) sizes them to what the window shows, a few screens at most, so that what it holds
/// stays small: the backend keeps the rest on disk.
pub const HISTORY_PAGE_MAX_ROWS: u32 = 512;

/// How long to wait before asking again when the state is [`HistoryState::Building`] (the backend's own advice).
pub const BUILDING_RETRY: std::time::Duration = std::time::Duration::from_millis(250);

/// How many rows a terminal takes at one width, and the bounds of what can be read.
// TEST:history_wire[the_counts_are_read_and_a_width_not_counted_yet_says_building]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryMetrics {
    /// A full-screen program has the alternate screen up: nothing of it is stored, and no rows are counted for it.
    pub alt_screen: bool,
    /// The first line that can be read: older ones were evicted or cleared.
    pub base_seq: u64,
    /// Lines from this number on are not stored yet (they are on the live screen), so their rows can still change.
    pub live_start_seq: u64,
    /// With [`HistoryState::Building`]: the share of the count that is done, 0 to 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f32>,
    /// What was observed.
    pub state: HistoryState,
    /// The rows of the stored lines and the live screen at the asked width; only with [`HistoryState::Ok`] or
    /// [`HistoryState::Gap`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_visual_rows: Option<u64>,
}

impl HistoryMetrics {
    /// Whether the rows of this width are counted, so a page carries its row numbers and a visual row can be asked
    /// for.
    pub fn counted(&self) -> bool {
        matches!(self.state, HistoryState::Ok | HistoryState::Gap)
            && self.total_visual_rows.is_some()
    }
}

/// A colour as the program set it. The viewer picks the real colour from its own theme.
// TEST:history_wire[a_page_is_read_with_its_styles_and_links]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryColor {
    /// The terminal's own default (foreground or background).
    Default,
    /// One of the 256 palette entries: 0 to 15 are the theme's ANSI colours.
    Ansi(u8),
    /// A true colour: red, green and blue.
    Rgb([u8; 3]),
}

/// The underline of a run, from the bits 8 to 10 of its style's flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Underline {
    /// None.
    None,
    /// A single line.
    Single,
    /// Two lines.
    Double,
    /// A wavy line.
    Curly,
    /// Dots.
    Dotted,
    /// Dashes.
    Dashed,
    /// A shape this library does not know (the raw number).
    Other(u8),
}

/// How a run of text looks. Runs point to these by index ([`HistoryRun::style`]).
// TEST:history_wire[a_style_tells_its_flags]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HistoryStyle {
    /// Text colour.
    pub fg: HistoryColor,
    /// Background colour; none when the text has the default one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<HistoryColor>,
    /// Underline colour; none when there is no own colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uc: Option<HistoryColor>,
    /// Bits: 1 bold, 2 italic, 4 faint, 8 blink, 16 inverse, 32 invisible, 64 strikethrough, 128 overline, and in bits
    /// 8 to 10 the underline (see [`HistoryStyle::underline`]).
    pub flags: u16,
}

impl HistoryStyle {
    /// Bold.
    pub const BOLD: u16 = 1;
    /// Italic.
    pub const ITALIC: u16 = 2;
    /// Faint.
    pub const FAINT: u16 = 4;
    /// Blinking.
    pub const BLINK: u16 = 8;
    /// Foreground and background swapped.
    pub const INVERSE: u16 = 16;
    /// Not shown (the text is there, for a selection to copy).
    pub const INVISIBLE: u16 = 32;
    /// Struck through.
    pub const STRIKETHROUGH: u16 = 64;
    /// A line over the text.
    pub const OVERLINE: u16 = 128;

    /// Whether every bit of `bits` is set.
    ///
    /// * `bits` - one or more of the flag constants.
    pub fn has(&self, bits: u16) -> bool {
        self.flags & bits == bits
    }

    /// The underline of the style.
    pub fn underline(&self) -> Underline {
        match (self.flags >> 8) & 0b111 {
            0 => Underline::None,
            1 => Underline::Single,
            2 => Underline::Double,
            3 => Underline::Curly,
            4 => Underline::Dotted,
            5 => Underline::Dashed,
            other => Underline::Other(other as u8),
        }
    }
}

/// Text that looks the same all through.
// TEST:history_wire[a_page_is_read_with_its_styles_and_links]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRun {
    /// The text. A wide character is one character here and takes two columns.
    pub text: String,
    /// Its style: an index into [`HistoryPage::styles`].
    #[serde(rename = "s")]
    pub style: u32,
    /// Its link: an index into [`HistoryPage::links`]; none when the text is not a link.
    #[serde(rename = "l", default, skip_serializing_if = "Option::is_none")]
    pub link: Option<u32>,
}

/// One row at the width that was asked for.
// TEST:history_wire[a_page_is_read_with_its_styles_and_links]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRow {
    /// The line the row belongs to.
    pub seq: u64,
    /// Which row of the line this is, from 0.
    pub sub_wrap: u32,
    /// The line goes on in the next row (the row was cut by the width, not by the program).
    pub wrapped_next: bool,
    /// The columns the runs' text takes, so a viewer can check its own width against the backend's. A row that ends
    /// its line stops at its last written cell.
    pub cells: u32,
    /// The text, in order.
    pub runs: Vec<HistoryRun>,
}

impl HistoryRow {
    /// The row's anchor.
    pub fn anchor(&self) -> HistoryAnchor {
        HistoryAnchor {
            seq: self.seq,
            sub_wrap: self.sub_wrap,
        }
    }

    /// The row's text without styles.
    pub fn text(&self) -> String {
        self.runs.iter().map(|run| run.text.as_str()).collect()
    }

    /// Whether the row's line is stored, so that neither its text nor its wrapping can change any more.
    ///
    /// * `live_start_seq` - the first line that is still on the live screen ([`HistoryPage::live_start_seq`]).
    ///
    /// Returns `true` for a line older than `live_start_seq`.
    // TEST:history_wire[a_page_tells_its_cost_and_whether_it_may_be_kept]
    pub fn is_stored(&self, live_start_seq: u64) -> bool {
        self.seq < live_start_seq
    }
}

/// A page of rows with the tables its runs point into.
// TEST:history_wire[a_page_is_read_with_its_styles_and_links]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryPage {
    /// The page, oldest row first.
    pub rows: Vec<HistoryRow>,
    /// Every style the rows use, each once.
    pub styles: Vec<HistoryStyle>,
    /// Every link the rows use, each once.
    pub links: Vec<String>,
    /// The anchor asked for was older than what is kept: the page is what is left, from the oldest row.
    pub clamped: bool,
    /// There are older rows than the page.
    pub has_more_before: bool,
    /// There are newer rows than the page.
    pub has_more_after: bool,
    /// The first row's anchor; none for an empty page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_anchor: Option<HistoryAnchor>,
    /// The last row's anchor; none for an empty page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_anchor: Option<HistoryAnchor>,
    /// The number of the page's first row, from 0 at the oldest row (the scrollbar's coordinate). None when the width
    /// is not counted yet and for an empty page; ask [`TerminalHistory::history_metrics`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_visual_row: Option<u64>,
    /// The rows of the whole terminal at the asked width; none when `first_visual_row` could not be given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_visual_rows: Option<u64>,
    /// Lines from this number on are not stored yet (they are on the live screen), so their rows can still change.
    pub live_start_seq: u64,
}

impl HistoryPage {
    /// Whether the page may be kept and shown again later without asking: every row is a stored line, so it can no
    /// longer change at this width. A page that reaches into the live screen has to be read again, and the viewer's
    /// own screen already shows that part.
    ///
    /// Returns `true` for an empty page too.
    // TEST:history_wire[a_page_tells_its_cost_and_whether_it_may_be_kept]
    pub fn is_stable(&self) -> bool {
        self.rows
            .iter()
            .all(|row| row.is_stored(self.live_start_seq))
    }

    /// A close estimate of the memory the page holds: its rows, runs and text, and the style and link tables. A viewer
    /// that keeps pages counts them against a budget of bytes, not of rows, because a page of long, many-coloured rows
    /// costs many times a page of short plain ones.
    ///
    /// Returns bytes. The estimate counts lengths and not the allocator's spare room, so the same page always gives the
    /// same number.
    // TEST:history_wire[a_page_tells_its_cost_and_whether_it_may_be_kept]
    pub fn approx_bytes(&self) -> usize {
        use std::mem::size_of;
        let runs: usize = self
            .rows
            .iter()
            .map(|row| {
                row.runs.len() * size_of::<HistoryRun>()
                    + row.runs.iter().map(|run| run.text.len()).sum::<usize>()
            })
            .sum();
        size_of::<Self>()
            + self.rows.len() * size_of::<HistoryRow>()
            + runs
            + self.styles.len() * size_of::<HistoryStyle>()
            + self
                .links
                .iter()
                .map(|link| size_of::<String>() + link.len())
                .sum::<usize>()
    }
}

/// A row to centre a page on.
// TEST:history_wire[a_fetch_names_its_target_as_the_backend_writes_it]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryAround {
    /// A row by its place in a line.
    Anchor(HistoryAnchor),
    /// A row by its number from 0 at the oldest row, as a scrollbar counts, at the fetch's own width. The width must
    /// be counted already (see [`HistoryMetrics::counted`]); while it is not, the backend answers `Unsupported`
    /// ("unavailable"). A number past the last row centres on the newest row.
    VisualRow(u64),
}

/// Which rows a fetch wants.
// TEST:history_wire[a_fetch_names_its_target_as_the_backend_writes_it]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryTarget {
    /// The newest rows, optionally ending some rows above the newest (a scroll position).
    Tail {
        /// End the page this many rows above the newest, counted at `scroll_cols`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scroll_up: Option<u64>,
        /// The width the `scroll_up` rows were counted at (default: the fetch's own width, which is the usual
        /// case; the backend moves the place found to the fetch's width by its offset in its line, so a viewer
        /// whose grid has the old width lands on the same text). Must be above 0.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scroll_cols: Option<u16>,
    },
    /// The rows right above this anchor, oldest first.
    Before(HistoryAnchor),
    /// The rows right below this anchor, oldest first.
    After(HistoryAnchor),
    /// The rows around a row.
    Around(HistoryAround),
}

impl HistoryTarget {
    /// The newest rows.
    pub const fn newest() -> Self {
        Self::Tail {
            scroll_up: None,
            scroll_cols: None,
        }
    }

    /// The parameters the backend takes for this target.
    ///
    /// Fails with an invalid-input error when `scroll_cols` is 0, which the backend would refuse as well.
    // TEST:history_wire[a_fetch_names_its_target_as_the_backend_writes_it]
    pub(crate) fn wire(&self) -> Result<Value, Error> {
        Ok(match self {
            Self::Tail {
                scroll_up,
                scroll_cols,
            } => {
                if *scroll_cols == Some(0) {
                    return Err(invalid("scroll_cols must be at least 1"));
                }
                let mut target = json!({"tail": true});
                if let Some(rows) = scroll_up {
                    target["scroll_up"] = (*rows).into();
                }
                if let Some(cols) = scroll_cols {
                    target["scroll_cols"] = (*cols).into();
                }
                target
            }
            Self::Before(anchor) => json!({"before": anchor.wire()}),
            Self::After(anchor) => json!({"after": anchor.wire()}),
            Self::Around(HistoryAround::Anchor(anchor)) => {
                json!({"around": {"anchor": anchor.wire()}})
            }
            Self::Around(HistoryAround::VisualRow(row)) => json!({"around": {"visual_row": row}}),
        })
    }
}

/// A request for one page.
// TEST:history_wire[a_fetch_names_its_target_as_the_backend_writes_it]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HistoryFetch {
    /// Which rows.
    pub target: HistoryTarget,
    /// The most rows to return; the backend allows at most 512 and answers with `rows` of the size when this is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

impl HistoryFetch {
    /// A request for the rows of a target, with the backend's default page length.
    ///
    /// * `target` - which rows.
    pub fn new(target: HistoryTarget) -> Self {
        Self {
            target,
            limit: None,
        }
    }
}

/// The two ends of a selection in the history, at one width.
// TEST:history_wire[a_selection_is_copied_as_text]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HistoryRange {
    /// The row the selection starts on.
    pub start: HistoryAnchor,
    /// The first column of the selection, in that row.
    pub start_col: u16,
    /// The row the selection ends on.
    pub end: HistoryAnchor,
    /// The last column of the selection, in that row: its cell is part of the selection.
    pub end_col: u16,
}

/// A search through the history.
// TEST:history_wire[a_search_goes_on_from_its_cursor]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySearch {
    /// The text to find, at most 1,024 bytes. A literal, matched byte for byte except that ASCII letters match in
    /// either case: the rule of a viewer's own search, so a match found here is one the viewer finds. With
    /// [`HistorySearch::regex`] it is a regular expression instead.
    pub query: String,
    /// Read `query` as a regular expression in the syntax of Rust's `regex` crate, matched against each line's text
    /// without regard to case (the expression says `(?-i)` to be exact). A match never spans two lines and an empty
    /// match is none. Needs [`crate::Capability::RegexSearch`]: a backend without it would search for the pattern as
    /// a literal, so the call ends with `Unsupported` before anything is sent. An expression the backend cannot
    /// compile ends with an invalid-input error.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub regex: bool,
    /// Only matches before this place: the `next_before` of the call before. None starts from the newest line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<HistoryCursor>,
    /// The width the viewer shows the terminal at. With it each match says which wrapped row of its line it starts in
    /// ([`HistoryHit::sub_wrap`]); it never starts a count of the rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cols: Option<u16>,
    /// The most matches to return: at most 1,000, and 200 when none. 0 returns none and only counts
    /// ([`HistorySearchPage::found`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The most lines the call may move through (at least 1): the size of a window of the search. A window that found
    /// nothing more is `done: false` with a `next_before`, which starts the next one. None: no range of its own, only
    /// the backend's limit on the text one call reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_lines: Option<u64>,
}

impl HistorySearch {
    /// A search from the newest line with the backend's defaults, for a literal text ([`HistorySearch::regex`] off).
    ///
    /// * `query` - the text to find.
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            regex: false,
            before: None,
            cols: None,
            limit: None,
            scan_lines: None,
        }
    }
}

/// One match.
// TEST:history_wire[a_search_goes_on_from_its_cursor]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryHit {
    /// The line the match is in.
    pub seq: u64,
    /// Where the match starts in the line's text, in bytes.
    pub byte_start: u32,
    /// Where the match ends in the line's text, in bytes.
    pub byte_end: u32,
    /// The text around the match, ready to show: a few characters before it and after it, with `…` where the line goes
    /// on.
    pub preview: String,
    /// Where the match starts in `preview`, in bytes.
    pub preview_start: u32,
    /// Where the match ends in `preview`, in bytes.
    pub preview_end: u32,
    /// The wrapped row of the line the match starts in, counted from 0 at the asked width: the `sub_wrap` of the
    /// match's anchor. Only with a width, and none when the row could not be told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_wrap: Option<u32>,
    /// The match's row in the numbering of the scrollbar at that width, when the backend knows the counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual_row: Option<u64>,
}

impl HistoryHit {
    /// The anchor of the row the match starts in, when the call knew the width.
    pub fn anchor(&self) -> Option<HistoryAnchor> {
        self.sub_wrap.map(|sub_wrap| HistoryAnchor {
            seq: self.seq,
            sub_wrap,
        })
    }
}

/// What one search call found.
// TEST:history_wire[a_search_goes_on_from_its_cursor]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySearchPage {
    /// The matches, newest first; within a line, the one nearer its end first.
    pub items: Vec<HistoryHit>,
    /// The search reached the oldest line and there is no match beyond the items. A call that is not `done` with
    /// fewer items than its limit stopped at the end of its range: ask again from `next_before`.
    pub done: bool,
    /// Where the search goes on: pass it as [`HistorySearch::before`]. None when `done`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before: Option<HistoryCursor>,
    /// With a limit of 0: the matches the call's range held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found: Option<u64>,
    /// How many lines the call moved through, counted the way `scan_lines` is.
    pub scanned_lines: u64,
}

/// A terminal's stored history, read as pages at the viewer's width, and searched.
///
/// Implemented by the connection of a backend that keeps the history (dogr-backend); every other backend answers
/// `Unsupported`. All four calls only read, so none of them is sent as a mutating call.
///
/// A `pane` is a terminal of the machine the backend runs on or of one it has added (its address carries the
/// machine), the same as for [`crate::FileTransfer::put_file`].
pub trait TerminalHistory {
    /// Asks how many rows a terminal takes at a width, and what part of its lines can be read.
    ///
    /// # Parameters
    /// - `pane`: the terminal.
    /// - `size`: the viewer's grid; the count does not depend on `rows`, but a viewer sends the same two numbers it
    ///   sends to [`TerminalHistory::history_fetch`].
    /// - `options`: deadline and cancellation.
    ///
    /// # Returns
    /// The counts. A width that is not counted yet answers [`HistoryState::Building`] with a `progress`: ask again
    /// after [`BUILDING_RETRY`].
    ///
    /// # Errors
    /// `Unsupported` without the capability (or when the backend has no stored history, `unavailable`), `NotFound`
    /// for a terminal that is not there, a protocol error with the action `InvalidInput` for a width of 0 columns
    /// (nothing is sent), `Cancelled`, `Timeout`, `Transport`.
    fn history_metrics(
        &self,
        pane: &PaneId,
        size: Size,
        options: CallOptions,
    ) -> Result<HistoryMetrics, Error>;

    /// Reads a page of rows laid out for a width, from the stored lines and the live screen.
    ///
    /// # Parameters
    /// - `pane`: the terminal.
    /// - `size`: the viewer's grid; the page has `size.rows` rows unless the request's `limit` says otherwise.
    /// - `request`: which rows.
    /// - `options`: deadline and cancellation.
    ///
    /// # Returns
    /// The page. An anchor older than what is kept gives the oldest rows with [`HistoryPage::clamped`] set.
    ///
    /// # Errors
    /// The same as [`TerminalHistory::history_metrics`]; also `Unsupported` for a visual row asked while the width is
    /// not counted, and a protocol error with the action `InvalidInput` for a `scroll_cols` of 0 (nothing is sent).
    fn history_fetch(
        &self,
        pane: &PaneId,
        size: Size,
        request: &HistoryFetch,
        options: CallOptions,
    ) -> Result<HistoryPage, Error>;

    /// Copies the text between two cells of the history at a width: the rows of a line are joined, and a line ends
    /// with a newline.
    ///
    /// # Parameters
    /// - `pane`: the terminal.
    /// - `cols`: the width the selection was made at; at least 1.
    /// - `range`: the two ends. An end before the start is swapped by the backend.
    /// - `options`: deadline and cancellation.
    ///
    /// # Returns
    /// The text.
    ///
    /// # Errors
    /// The same as [`TerminalHistory::history_metrics`].
    fn history_copy(
        &self,
        pane: &PaneId,
        cols: u16,
        range: &HistoryRange,
        options: CallOptions,
    ) -> Result<String, Error>;

    /// Searches the whole history for a text, newest line first.
    ///
    /// # Parameters
    /// - `pane`: the terminal.
    /// - `request`: what to find and how far to look.
    /// - `options`: deadline and cancellation.
    ///
    /// # Returns
    /// One window of matches. A caller that wants more passes [`HistorySearchPage::next_before`] back as
    /// [`HistorySearch::before`] until `done`.
    ///
    /// # Errors
    /// `Unsupported` without [`crate::Capability::HistorySearch`], `NotFound`, a protocol error with the action
    /// `InvalidInput` for a query the backend refuses (empty or longer than 1,024 bytes), `Cancelled`, `Timeout`,
    /// `Transport`.
    fn history_search(
        &self,
        pane: &PaneId,
        request: &HistorySearch,
        options: CallOptions,
    ) -> Result<HistorySearchPage, Error>;
}

/// The error of a request that cannot be sent; nothing was sent.
///
/// * `text` - what is wrong, without secrets.
pub(crate) fn invalid(text: &str) -> Error {
    Error::new(ErrorKind::Protocol, text).with_action(ActionRequired::InvalidInput)
}

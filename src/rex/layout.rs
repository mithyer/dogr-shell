//! The layout calls only Rex has: it owns the splits of a window, so a client edits them by asking the server.
//!
//! With herdr-core the client keeps its own layout document (`Documents`), so none of this exists there. With Rex
//! the answer to "who edits the layout" is the server: every call below changes the server's layout and the change
//! comes back through the watch as a new [`crate::model::Layout`] in the tab, the same way a change made by another
//! client does. A caller that wants an instant picture may draw the expected result first and let the next world
//! correct it.
//!
//! The calls were tried against a real Rex 1.0.1 on an isolated server (`docs/rex-live-research.md`, section 8).

use serde_json::{Value, json};

use crate::cancel::CallOptions;
use crate::error::{ActionRequired, Error, ErrorKind};
use crate::model::Axis;

use super::live::RexLive;

/// The terminal creator's shell flavor of Rex: the kind of block these calls create.
const SHELL_FLAVOR: &str = "com.superlogical.terminal.shell";

/// On which side of its anchor a new or moved block goes.
// TEST:rex_layout[a_split_sends_the_direction_the_side_and_the_ratio]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// To the left of the anchor, or above it.
    Before,
    /// To the right of the anchor, or below it.
    After,
}

impl Side {
    /// The word Rex uses for the side.
    fn word(self) -> &'static str {
        match self {
            Side::Before => "before",
            Side::After => "after",
        }
    }
}

/// Where a block goes next to an anchor: which way the space is divided, on which side the block sits and how much
/// of the space the left or upper part gets.
// TEST:rex_layout[a_split_sends_the_direction_the_side_and_the_ratio]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// `Horizontal` puts the two parts side by side, `Vertical` one above the other.
    pub axis: Axis,
    /// Which side of the anchor the block goes.
    pub side: Side,
    /// The share the left or upper part gets, above 0 and below 1; `None` for an even split.
    pub ratio: Option<f32>,
}

impl Placement {
    /// An even division.
    ///
    /// * `axis` - `Horizontal` for side by side, `Vertical` for one above the other.
    /// * `side` - which side of the anchor the block goes.
    pub fn even(axis: Axis, side: Side) -> Placement {
        Placement {
            axis,
            side,
            ratio: None,
        }
    }

    /// The same placement with a share for the left or upper part.
    ///
    /// * `ratio` - above 0 and below 1; a value outside that range is refused when the call is made.
    pub fn with_ratio(mut self, ratio: f32) -> Placement {
        self.ratio = Some(ratio);
        self
    }

    /// Adds the fields every placing call shares to a payload: direction, side and, when set, the checked ratio.
    ///
    /// * `payload` - the payload object to add the fields to.
    ///
    /// Returns the invalid-input error for a share outside the range.
    fn write(&self, payload: &mut Value) -> Result<(), Error> {
        payload["direction"] = json!(direction(self.axis));
        payload["side"] = json!(self.side.word());
        if let Some(ratio) = self.ratio {
            payload["ratio"] = json!(checked(ratio)?);
        }
        Ok(())
    }
}

/// The word Rex uses for the direction of a split: `horizontal` puts the two parts side by side, `vertical` one
/// above the other.
fn direction(axis: Axis) -> &'static str {
    match axis {
        Axis::Horizontal => "horizontal",
        Axis::Vertical => "vertical",
    }
}

/// What [`RexLive::new_window`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWindow {
    /// The new window's id (a tab of the unified model).
    pub window: String,
    /// The id of the shell block the window holds (a pane of the unified model).
    pub block: String,
}

/// An error for input the caller got wrong, in the same shape as the server's own `bad_request` answer
/// (`ErrorKind::Protocol` with `ActionRequired::InvalidInput`), so a caller handles a refusal made here and one made
/// by the server in the same way.
///
/// * `message` - what was wrong, without secrets.
fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Protocol, message).with_action(ActionRequired::InvalidInput)
}

/// Checks a share the way Rex does (above 0 and below 1) and rounds it for the wire.
///
/// An `f32` such as 0.6 would go out as `0.6000000238418579`; the share is rounded to four decimals instead (the
/// library reads layouts at a thousandth, so nothing is lost), and kept inside 0.0001 to 0.9999 so rounding can never
/// make a valid share one that Rex refuses.
///
/// * `ratio` - the share the first part gets.
///
/// Returns the share as sent, or the invalid-input error ([`invalid`]) for a value outside the range or one that is
/// not a number, before any call is sent.
// TEST:rex_layout[a_ratio_outside_the_range_is_refused_before_any_call, a_ratio_is_sent_rounded_to_four_decimals]
fn checked(ratio: f32) -> Result<f64, Error> {
    if ratio.is_finite() && ratio > 0.0 && ratio < 1.0 {
        let rounded = (f64::from(ratio) * 10_000.0).round() / 10_000.0;
        Ok(rounded.clamp(0.0001, 0.9999))
    } else {
        Err(invalid(format!(
            "a split ratio must be above 0 and below 1, not {ratio}"
        )))
    }
}

/// Reads an id out of a reply that must hold it.
///
/// * `method` - the call, for the message.
/// * `value` - the reply field.
fn id_of(method: &str, value: &Value) -> Result<String, Error> {
    value.as_str().map(str::to_owned).ok_or_else(|| {
        Error::new(
            ErrorKind::Protocol,
            format!("{method} answered without the id of the new block"),
        )
    })
}

/// The call options of a changing call: a lost reply is never repeated (the block may exist).
///
/// * `call` - what the caller asked for.
fn changing(call: CallOptions) -> CallOptions {
    call.mutating()
}

impl RexLive {
    /// Starts a new shell beside an existing block: the block's space is divided and the new terminal takes one part.
    ///
    /// # Parameters
    /// - `session`: the session that holds the block.
    /// - `anchor`: the block to split.
    /// - `placement`: the direction, the side the new terminal goes and the share of the left or upper part.
    /// - `call`: deadline and cancellation; the call is a changing one, whatever the options say.
    ///
    /// # Returns
    /// The id of the new terminal block.
    ///
    /// # Errors
    /// Invalid input (a ratio outside 0 to 1), `NotFound` for an unknown session or block, `Conflict` when the window or
    /// the server holds as many blocks as it allows, `Transport`, `Timeout`, `OutcomeUnknown` (the block may exist).
    ///
    /// "Invalid input" is `ErrorKind::Protocol` with `ActionRequired::InvalidInput`, the same shape as the server's
    /// own `bad_request` answer; it is refused here before any call is sent.
    // TEST:rex_layout[a_split_sends_the_direction_the_side_and_the_ratio, a_ratio_outside_the_range_is_refused_before_any_call]
    pub fn split_block(
        &self,
        session: &str,
        anchor: &str,
        placement: Placement,
        call: CallOptions,
    ) -> Result<String, Error> {
        let mut payload = json!({
            "session_id": session,
            "anchor_id": anchor,
            "layout": {"block": {"flavor": SHELL_FLAVOR}},
        });
        placement.write(&mut payload)?;
        let reply = self.connection().session_call(
            session,
            "session.new_split",
            payload,
            changing(call),
        )?;
        id_of("session.new_split", &reply["block_ids"][0])
    }

    /// Moves a block into a new split beside another block; a block that was in a split leaves it.
    ///
    /// # Parameters
    /// - `session`: the session that holds both blocks.
    /// - `block`: the block to move; it may be in another window.
    /// - `anchor`: the block to place it beside; it must be in a window.
    /// - `placement`: the direction, the side the moved block goes and the share of the left or upper part.
    /// - `call`: deadline and cancellation; the call is a changing one, whatever the options say.
    ///
    /// # Errors
    /// Invalid input (a ratio outside 0 to 1, or the same block twice; see [`RexLive::split_block`]), `NotFound` for an
    /// unknown block or an anchor that is in no window, `Conflict` when the anchor's window is full, `Transport`,
    /// `Timeout`, `OutcomeUnknown`.
    // TEST:rex_layout[a_block_is_moved_beside_another, the_same_block_twice_is_refused_before_any_call]
    pub fn move_block(
        &self,
        session: &str,
        block: &str,
        anchor: &str,
        placement: Placement,
        call: CallOptions,
    ) -> Result<(), Error> {
        if block == anchor {
            return Err(invalid("a block cannot be moved beside itself"));
        }
        let mut payload = json!({
            "session_id": session,
            "block_id": block,
            "anchor_block_id": anchor,
        });
        placement.write(&mut payload)?;
        self.connection()
            .session_call(session, "session.move_block", payload, changing(call))
            .map(|_| ())
    }

    /// Swaps the places of two blocks. Only the two move: the splits, their sizes and the window order stay.
    ///
    /// # Parameters
    /// - `session`: the session that holds both blocks.
    /// - `first`: one block; it may be in another window than `second`.
    /// - `second`: the other block.
    /// - `call`: deadline and cancellation; the call is a changing one, whatever the options say.
    ///
    /// # Errors
    /// Invalid input (the same block twice; see [`RexLive::split_block`]), `NotFound` for a block that is in no window,
    /// `Transport`, `Timeout`, `OutcomeUnknown` (the swap may have happened).
    // TEST:rex_layout[two_blocks_are_swapped, the_same_block_twice_is_refused_before_any_call]
    pub fn swap_blocks(
        &self,
        session: &str,
        first: &str,
        second: &str,
        call: CallOptions,
    ) -> Result<(), Error> {
        if first == second {
            return Err(invalid("a block cannot be swapped with itself"));
        }
        self.connection()
            .session_call(
                session,
                "session.swap_blocks",
                json!({"session_id": session, "block_id": first, "other_block_id": second}),
                changing(call),
            )
            .map(|_| ())
    }

    /// Moves the border between two blocks, which sets how the split between them shares its space.
    ///
    /// The server finds the innermost split of `axis` that has `before` on its left or top side and `after` on its
    /// right or bottom side, so any block on each side picks the border; the two need not touch.
    ///
    /// # Parameters
    /// - `session`: the session that holds both blocks.
    /// - `axis`: `Horizontal` for the border between a left and a right part, `Vertical` for top and bottom.
    /// - `before`: a block on the left of the border, or above it.
    /// - `after`: a block on the right of the border, or below it.
    /// - `ratio`: the share the left or upper part gets, above 0 and below 1.
    /// - `call`: deadline and cancellation; the call is a changing one, whatever the options say.
    ///
    /// # Errors
    /// Invalid input (a ratio outside 0 to 1, or the same block twice; see [`RexLive::split_block`]), also when the
    /// server finds no split of that direction between the two blocks; `NotFound` for a block that is in no window,
    /// `Transport`, `Timeout`, `OutcomeUnknown`.
    // TEST:rex_layout[a_border_is_moved_by_two_blocks_and_a_ratio, a_ratio_outside_the_range_is_refused_before_any_call]
    pub fn resize_split(
        &self,
        session: &str,
        axis: Axis,
        before: &str,
        after: &str,
        ratio: f32,
        call: CallOptions,
    ) -> Result<(), Error> {
        if before == after {
            return Err(invalid("a border needs two different blocks"));
        }
        let ratio = checked(ratio)?;
        self.connection()
            .session_call(
                session,
                "session.resize_pane",
                json!({
                    "session_id": session,
                    "direction": direction(axis),
                    "before_block_id": before,
                    "after_block_id": after,
                    "ratio": ratio,
                }),
                changing(call),
            )
            .map(|_| ())
    }

    /// Makes a new window with one shell in it (a new tab of the session). The window does not become the active one
    /// of other clients: a person using Rex's own client keeps the window they are in.
    ///
    /// # Parameters
    /// - `session`: the session to add the window to.
    /// - `call`: deadline and cancellation; the call is a changing one, whatever the options say.
    ///
    /// # Returns
    /// The window and its block.
    ///
    /// # Errors
    /// `NotFound` for an unknown session, `Conflict` when the session holds as many windows as it allows,
    /// `Transport`, `Timeout`, `OutcomeUnknown` (the window may exist).
    // TEST:rex_layout[a_new_window_holds_one_shell_and_is_not_focused]
    pub fn new_window(&self, session: &str, call: CallOptions) -> Result<NewWindow, Error> {
        let reply = self.connection().session_call(
            session,
            "session.new_window",
            json!({
                "session_id": session,
                "focus": false,
                "layout": {"block": {"flavor": SHELL_FLAVOR}},
            }),
            changing(call),
        )?;
        Ok(NewWindow {
            window: id_of("session.new_window", &reply["window_id"])?,
            block: id_of("session.new_window", &reply["block_ids"][0])?,
        })
    }
}

//! The request and the answer of `layout` (design D33): change how the terminals of a Rex window are arranged.
//!
//! Rex owns the splits of its windows, so a client edits them by asking the server (design D29). herdr-core keeps
//! its layout in a document that the client writes, which is not a terminal command, so there the whole command is
//! `Unsupported`. The types here are the same for every backend; [`crate::commands::Terminals::layout`] is the
//! method that carries them out.

use serde::{Deserialize, Serialize};

use crate::live::Terminal;
use crate::model::Axis;

/// On which side of its anchor a new or moved terminal goes.
// TEST:commands_model[a_layout_action_round_trips_through_json]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LayoutSide {
    /// To the left of the anchor, or above it.
    Before,
    /// To the right of the anchor, or below it.
    After,
}

/// Where a terminal goes next to an anchor: which way the space is divided, on which side the terminal sits and how
/// much of the space the left or upper part gets.
// TEST:commands_model[a_layout_action_round_trips_through_json]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LayoutPlacement {
    /// `Horizontal` puts the two parts side by side, `Vertical` one above the other.
    pub axis: Axis,
    /// Which side of the anchor the terminal goes.
    pub side: LayoutSide,
    /// The share the left or upper part gets, above 0 and below 1; absent for an even split.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f32>,
}

/// One change of the arrangement. The `kind` field of its JSON names the change.
// TEST:commands_model[a_layout_action_round_trips_through_json, a_layout_action_names_its_terminals]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum LayoutAction {
    /// Start a new shell beside a terminal: the anchor's space is divided and the new terminal takes one part.
    Split {
        /// The terminal to split.
        anchor: Terminal,
        /// Where the new terminal goes.
        placement: LayoutPlacement,
    },
    /// Move a terminal into a new split beside another one. A terminal that was in a split leaves it.
    Move {
        /// The terminal to move; it may be in another window of the same session.
        terminal: Terminal,
        /// The terminal to place it beside; it must be in a window.
        anchor: Terminal,
        /// Where the moved terminal goes.
        placement: LayoutPlacement,
    },
    /// Swap the places of two terminals. Only the two move: the splits, their sizes and the window order stay.
    Swap {
        /// One terminal.
        first: Terminal,
        /// The other terminal.
        second: Terminal,
    },
    /// Move the border between two terminals, which sets how the split between them shares its space.
    Resize {
        /// A terminal on the left of the border, or above it.
        before: Terminal,
        /// A terminal on the right of the border, or below it.
        after: Terminal,
        /// `Horizontal` for the border between a left and a right part, `Vertical` for top and bottom.
        axis: Axis,
        /// The share the left or upper part gets, above 0 and below 1.
        ratio: f32,
    },
    /// Add a window (a tab) with one shell to the session that holds a terminal. It does not become the window
    /// another client is looking at.
    NewWindow {
        /// Any terminal of the session to add the window to.
        terminal: Terminal,
    },
}

impl LayoutAction {
    /// The terminals the change names, in the order the request names them.
    ///
    /// The safety check of the command line asks for every one of them (design D30 (6)): a change that rearranges
    /// terminals this tool did not make is refused as one that kills them would be.
    // TEST:commands_model[a_layout_action_names_its_terminals]
    pub fn terminals(&self) -> Vec<&Terminal> {
        match self {
            LayoutAction::Split { anchor, .. } => vec![anchor],
            LayoutAction::Move {
                terminal, anchor, ..
            } => vec![terminal, anchor],
            LayoutAction::Swap { first, second } => vec![first, second],
            LayoutAction::Resize { before, after, .. } => vec![before, after],
            LayoutAction::NewWindow { terminal } => vec![terminal],
        }
    }
}

/// What a change of the arrangement answered. The `kind` field of its JSON is the same as the action's.
// TEST:commands_model[a_layout_result_round_trips_through_json]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum LayoutResult {
    /// The new terminal of a split.
    Split {
        /// The terminal that was started.
        terminal: Terminal,
    },
    /// The terminal was moved.
    Move,
    /// The two terminals changed places.
    Swap,
    /// The border was moved.
    Resize,
    /// The window and the terminal in it.
    NewWindow {
        /// The new window's id on the backend (it is not an address; no other command takes it).
        window: String,
        /// The terminal in the new window.
        terminal: Terminal,
    },
}

impl LayoutResult {
    /// The terminal a change started, when it started one (a split and a new window did).
    ///
    /// The command line records it as made by this tool, so the commands that follow may change it.
    // TEST:commands_model[a_layout_result_round_trips_through_json]
    pub fn started(&self) -> Option<&Terminal> {
        match self {
            LayoutResult::Split { terminal } | LayoutResult::NewWindow { terminal, .. } => {
                Some(terminal)
            }
            _ => None,
        }
    }
}

//! The request and the answer of `read` (design D32): the text of a terminal's screen, with or without its history.
//!
//! The two backends can give different amounts, and the owner chose not to hide that (design D32 (1)): herdr-core reads
//! the screen and, when asked, a number of history lines above it; Rex gives the whole scrollback in one piece and has
//! no way to ask for less. So the request names what the caller wants in the backend's own terms, a backend answers
//! `Unsupported` for the other's way, and the answer says what was really read.

use serde::{Deserialize, Serialize};

/// What part of a terminal's text to read.
// TEST:commands_model[a_read_scope_round_trips_through_json]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReadScope {
    /// What the backend reads without being told: the screen on herdr-core, the whole scrollback on Rex (the only
    /// thing Rex can give).
    #[default]
    Default,
    /// The screen and this many lines of history above it. herdr-core only; Rex answers `Unsupported`.
    Lines(u32),
    /// The whole scrollback and the screen. Rex only; herdr-core answers `Unsupported` (ask it for a number of
    /// lines).
    All,
}

/// How much text an answer holds, as the backend really read it.
// TEST:commands_model[a_read_output_round_trips_through_json]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReadKind {
    /// The screen only.
    Screen,
    /// The screen and some history above it.
    History,
    /// The screen and the whole scrollback.
    All,
}

/// What `read` answers.
// TEST:commands_model[a_read_output_round_trips_through_json]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadOutput {
    /// The text, lines joined by `\n`. It carries no escape sequences.
    pub text: String,
    /// What was read.
    pub kind: ReadKind,
    /// False when part of what was asked for may be missing (a full-screen program that is busy shows its screen
    /// only).
    pub complete: bool,
    /// The backend's own reason when `complete` is false, in its words (herdr-core: `working`, `blocked`, `error`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

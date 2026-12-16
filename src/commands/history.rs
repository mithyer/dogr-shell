//! The answer of `history_copy` (design D58): the text of a selection in a terminal's stored history.
//!
//! The other three history commands answer with the library's own types ([`crate::history::HistoryMetrics`],
//! [`crate::history::HistoryPage`], [`crate::history::HistorySearchPage`]); the copy is plain text, which gets a
//! struct of its own so the answer can grow a field without breaking a reader.

use serde::{Deserialize, Serialize};

/// What `history_copy` answers.
// TEST:commands_model[a_history_copy_answer_round_trips_through_json]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryCopied {
    /// The selected text, rows of one line joined as they were printed and lines joined by `\n`. It carries no
    /// escape sequences.
    pub text: String,
}

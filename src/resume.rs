//! Single arguments of the command that starts a terminal's program again (design D60).
//!
//! A program can tell its backend how it would be started again (the escape sequence OSC 7577): a coding agent reports
//! `agent --session <id>`, for example. The backend keeps that command for a terminal that is lost. A viewer that knows
//! the program can ask for the arguments it needs by name, and so learns which session of the agent a terminal shows,
//! without guessing from the folder.
//!
//! The call is [`crate::Terminals::resume_args`], and it needs [`crate::Capability::ResumeArgs`]: only a dogr-backend
//! from 0.1.23-d5 on has it. The backend never gives out the whole command, because it may carry private arguments.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// What a viewer may know of the command that starts a terminal's program again.
// TEST:resume_wire[the_named_arguments_of_a_terminal_are_read]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeArgs {
    /// The program the command starts, as the program itself reported it: a name or an absolute path.
    pub program: String,
    /// The folder the command runs in; `None` when neither the report nor the running program told it.
    #[serde(default)]
    pub cwd: Option<String>,
    /// The value of each asked name that the command has. A name it does not have is left out.
    #[serde(default)]
    pub values: BTreeMap<String, String>,
}

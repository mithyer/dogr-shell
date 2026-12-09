//! The request and the answer of `wait` (design D32): hold until a terminal's program ends, reaches an activity, or
//! prints a text, or until a time limit.
//!
//! The ending of the program is always one of the conditions: a terminal that is gone can never reach anything else,
//! so a wait for an activity must not hang on it. The rest is chosen by the caller. What the backends can say about
//! the ending differs and the answer does not hide it: herdr-core knows the exit code or the signal, Rex only that the
//! terminal went away.

use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorKind};
use crate::model::ActivityState;

/// How long a wait lasts when the request gives no limit, in milliseconds. It matches herdr-core's own check-in time.
pub const DEFAULT_WAIT_MS: u64 = 180_000;

/// The default of the `timeout_ms` field.
fn default_timeout_ms() -> u64 {
    DEFAULT_WAIT_MS
}

/// What to wait for. The program's ending always counts; the first condition that holds ends the wait.
// TEST:commands_model[a_wait_spec_round_trips_through_json]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitSpec {
    /// The activities that end the wait: any of `Idle`, `Done` and `Blocked`. One that already holds when the wait
    /// starts ends it at once. `Working` and `Unknown` are not waited for: the first is what a person is waiting out
    /// and the second is "nobody said", which nothing can hold on to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<ActivityState>,
    /// A text that ends the wait when the terminal prints it after the wait started (plain text, no escape
    /// sequences). The text on the screen at the start does not count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// The longest wait, in milliseconds. A wait that reaches it ends with [`WaitReason::Timeout`], which is a
    /// check-in and not a failure.
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
}

impl WaitSpec {
    /// A wait for the program's ending, with the default limit.
    pub fn exit() -> Self {
        Self {
            states: Vec::new(),
            output: None,
            timeout_ms: DEFAULT_WAIT_MS,
        }
    }
}

impl WaitSpec {
    /// Checks that every wanted activity is one a wait can hold on to.
    ///
    /// Returns `Protocol` for `Working` (it is what a wait lets pass) and for `Unknown` (nobody said anything, so it
    /// cannot be reached), and for a limit of zero.
    // TEST:commands_model[a_wait_spec_is_checked]
    pub fn check(&self) -> Result<(), Error> {
        if let Some(bad) = self.states.iter().find(|s| {
            !matches!(
                s,
                ActivityState::Idle | ActivityState::Done | ActivityState::Blocked
            )
        }) {
            return Err(Error::new(
                ErrorKind::Protocol,
                format!("a wait cannot hold for the activity {bad:?}; use idle, done or blocked"),
            ));
        }
        if self.timeout_ms == 0 {
            return Err(Error::new(
                ErrorKind::Protocol,
                "a wait needs a limit above zero",
            ));
        }
        Ok(())
    }
}

impl Default for WaitSpec {
    /// The same as [`WaitSpec::exit`].
    fn default() -> Self {
        Self::exit()
    }
}

/// Why a wait ended.
// TEST:commands_model[a_wait_outcome_round_trips_through_json]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WaitReason {
    /// The program ended, or the terminal went away.
    Exit,
    /// The activity named in [`WaitOutcome::state`] was reached.
    State,
    /// The text was printed.
    Output,
    /// The time ran out and none of the conditions held; the terminal is still there.
    Timeout,
}

/// What `wait` answers.
// TEST:commands_model[a_wait_outcome_round_trips_through_json]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitOutcome {
    /// Why the wait ended.
    pub reason: WaitReason,
    /// The activity the terminal had when the wait ended, when the backend knows one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ActivityState>,
    /// The exit code, when the reason is `Exit` and the backend reports it (herdr-core does, Rex does not).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The signal that ended the program, when the backend reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    /// How long the wait lasted, in milliseconds.
    pub waited_ms: u64,
}

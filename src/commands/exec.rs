//! The `exec` command: run one program on a machine without a terminal and get its output back (design D38).
//!
//! The request ([`ExecJob`]) and the answer ([`ExecOutcome`]) are plain data that survive a JSON round trip, so a
//! script can write the request and read the answer without knowing a backend. Bytes the program wrote that are not
//! text are never lost: the text field has the replacement character in their place and a second field carries the
//! exact bytes.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::base64;
use crate::error::Error;
use crate::services::{EXEC_DEFAULT_TIMEOUT, EXEC_SLACK, ExecProgram, ExecReply, ExecRequest};

use super::machine::invalid;

/// What to run for an `exec` command, in the words of a JSON request.
///
/// Exactly one of `argv` and `line` must be given. The standard input is base64 so that any bytes fit in a JSON
/// text.
// TEST:commands_model[an_exec_job_becomes_a_request_or_is_refused]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecJob {
    /// The program and its arguments, passed as they are (never joined into a shell line).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub argv: Vec<String>,
    /// One line for the machine's own shell (`sh -c`), for pipes, globs and variables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// The working directory on the machine; its home when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Variables added to the program's environment. They are visible to anyone who can list the machine's
    /// processes, so a secret goes in `input_base64` instead.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// The standard input as base64 (at most 8 MiB of bytes); the program's input is closed after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_base64: Option<String>,
    /// How long the program may run, in milliseconds; 60 seconds when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl ExecJob {
    /// Sets the standard input from bytes (the job keeps it as base64).
    ///
    /// * `bytes` - what the program reads; empty clears the input.
    pub fn set_input(&mut self, bytes: &[u8]) {
        self.input_base64 = (!bytes.is_empty()).then(|| base64::encode(bytes));
    }

    /// Turns the job into the library's request.
    ///
    /// # Returns
    /// The request, already checked by [`ExecRequest::check`].
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` when both or neither of `argv` and `line` are given, the
    /// input is not base64, or [`ExecRequest::check`] refuses the request. Nothing is sent then.
    // TEST:commands_model[an_exec_job_becomes_a_request_or_is_refused]
    pub fn to_request(&self) -> Result<ExecRequest, Error> {
        let program = match (self.argv.is_empty(), &self.line) {
            (false, None) => ExecProgram::Argv(self.argv.clone()),
            (true, Some(line)) => ExecProgram::Line(line.clone()),
            (true, None) => return Err(invalid("give a program (argv) or a line to run")),
            (false, Some(_)) => {
                return Err(invalid(
                    "give either a program (argv) or a line to run, not both",
                ));
            }
        };
        let mut request = ExecRequest::new(program);
        request.cwd = self.cwd.clone();
        request.env = self.env.clone();
        if let Some(text) = &self.input_base64 {
            request.input =
                base64::decode(text).ok_or_else(|| invalid("the input is not valid base64"))?;
        }
        if let Some(ms) = self.timeout_ms {
            request.timeout = Duration::from_millis(ms);
        }
        request.check()?;
        Ok(request)
    }

    /// How long a call for this job may wait for the backend's answer: the program's limit plus a little time for
    /// the backend to end it and to send the result.
    ///
    /// A job that cannot be turned into a request gets the default limit; the call then fails at once anyway.
    // TEST:commands_model[an_exec_job_becomes_a_request_or_is_refused]
    pub fn deadline(&self) -> Duration {
        let limit = self
            .timeout_ms
            .map_or(EXEC_DEFAULT_TIMEOUT, Duration::from_millis);
        limit + EXEC_SLACK
    }
}

/// What a program left behind, as `exec` prints it.
///
/// `stdout` and `stderr` are text (bytes that are not UTF-8 become the replacement character); the exact bytes are
/// in `stdout_base64` and `stderr_base64`, which are present only when the text lost something.
// TEST:commands_model[an_exec_outcome_keeps_bytes_that_are_not_text]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecOutcome {
    /// The exit code; absent when a signal or the time limit ended the program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    /// The signal that ended it, when one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    /// What it wrote to its standard output, as text.
    pub stdout: String,
    /// What it wrote to its standard error, as text.
    pub stderr: String,
    /// The exact standard output, only when it is not valid UTF-8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_base64: Option<String>,
    /// The exact standard error, only when it is not valid UTF-8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_base64: Option<String>,
    /// Whether the backend cut the output (it keeps the first 8 MiB of standard output, 1 MiB of standard error).
    pub truncated: bool,
    /// Whether the program was ended because it ran past its time limit.
    pub timed_out: bool,
    /// How long it ran, in milliseconds.
    pub elapsed_ms: u64,
}

impl ExecOutcome {
    /// Makes the outcome of what the backend reported.
    ///
    /// * `reply` - what the program left behind.
    pub fn from_reply(reply: &ExecReply) -> ExecOutcome {
        // The exact bytes are kept only where the text would differ from them.
        let exact = |bytes: &[u8]| {
            std::str::from_utf8(bytes)
                .is_err()
                .then(|| base64::encode(bytes))
        };
        ExecOutcome {
            code: reply.code,
            signal: reply.signal,
            stdout: reply.stdout_text(),
            stderr: reply.stderr_text(),
            stdout_base64: exact(&reply.stdout),
            stderr_base64: exact(&reply.stderr),
            truncated: reply.truncated,
            timed_out: reply.timed_out,
            elapsed_ms: u64::try_from(reply.elapsed.as_millis()).unwrap_or(u64::MAX),
        }
    }

    /// Whether the program ended by itself with exit code 0.
    pub fn success(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }

    /// The exact standard output.
    ///
    /// # Returns
    /// The bytes; `None` when the outcome carries damaged base64 (a hand-edited file).
    pub fn stdout_bytes(&self) -> Option<Vec<u8>> {
        Self::bytes(&self.stdout, self.stdout_base64.as_deref())
    }

    /// The exact standard error, as [`ExecOutcome::stdout_bytes`].
    pub fn stderr_bytes(&self) -> Option<Vec<u8>> {
        Self::bytes(&self.stderr, self.stderr_base64.as_deref())
    }

    /// The bytes behind one stream.
    ///
    /// * `text` - the text field.
    /// * `exact` - the base64 field, when there is one.
    fn bytes(text: &str, exact: Option<&str>) -> Option<Vec<u8>> {
        match exact {
            Some(encoded) => base64::decode(encoded),
            None => Some(text.as_bytes().to_vec()),
        }
    }
}

//! Single arguments of the resume command a program reported to a dogr-backend (`terminal.resume_args`, design D60).

use serde_json::{Value, json};

use super::connection::Connection;
use super::history::read;
use crate::cancel::CallOptions;
use crate::error::{Error, ErrorKind};
use crate::model::{Capability, PaneId};
use crate::resume::ResumeArgs;

impl Connection {
    /// Reads named arguments of the command that starts a terminal's program again.
    ///
    /// The call is a read: it changes nothing, so a lost reply can simply be asked for again.
    ///
    /// # Parameters
    /// - `pane`: the terminal.
    /// - `names`: the arguments to look up, as the program writes them (`--session`).
    /// - `options`: deadline and cancellation.
    ///
    /// # Returns
    /// `Some` with the program, its folder and the values found; `None` while no program in the terminal has such a
    /// command (it never reported one, took it back, or ended).
    ///
    /// # Errors
    /// `Unsupported` without [`Capability::ResumeArgs`] (nothing is sent), and from an older backend on the terminal's
    /// own machine; a protocol error when the answer is not what the backend documents (its text is never quoted);
    /// `NotFound` for a terminal that is gone; `Cancelled`, `Timeout`, `Transport` and `Closed` as for every call.
    // TEST:resume_wire[the_named_arguments_of_a_terminal_are_read, a_terminal_without_a_resume_command_says_nothing, a_core_without_the_method_is_not_asked, an_answer_that_does_not_fit_is_a_protocol_error_without_its_text]
    pub fn resume_args(
        &self,
        pane: &PaneId,
        names: &[&str],
        options: CallOptions,
    ) -> Result<Option<ResumeArgs>, Error> {
        if !self.info().supports(Capability::ResumeArgs) {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "the backend offers no terminal.resume_args here",
            ));
        }
        let mut reply = self.call(
            "terminal.resume_args",
            json!({"terminal": pane.0.native, "names": names}),
            options,
        )?;
        // The field is always there, and null means "no such command"; a reply without it is not this method's.
        match reply.get_mut("resume").map(Value::take) {
            None => Err(Error::new(
                ErrorKind::Protocol,
                "terminal.resume_args: the reply is not what the backend documents",
            )),
            Some(Value::Null) => Ok(None),
            Some(resume) => read("terminal.resume_args", resume).map(Some),
        }
    }
}

//! The folder questions a dogr-backend reports in its status (`server.status`, design D59).
//!
//! One request and one answer on the control channel: the status result is read as far as its `folder_access` field,
//! and the rest of it (holders, uptime, counts) is ignored here. A backend that does not announce the capability
//! answers `Unsupported` before anything is sent, the same as for the other services.

use serde_json::{Value, json};

use super::connection::Connection;
use super::history::read;
use crate::access::FolderAccess;
use crate::cancel::CallOptions;
use crate::error::{Error, ErrorKind};
use crate::model::Capability;

impl Connection {
    /// Reads what the backend says about the questions its operating system asks before it may open a protected
    /// folder.
    ///
    /// The call is a read: it changes nothing, so a lost reply can simply be asked for again.
    ///
    /// # Parameters
    /// - `options`: deadline and cancellation.
    ///
    /// # Returns
    /// `Some` with the report (the questions on the screen now, whether Full Disk Access is on, the app to add);
    /// `None` when the status carries no report at this moment (the backend left the field out: it does not run from
    /// the app any more, or it is not on a Mac).
    ///
    /// # Errors
    /// `Unsupported` without [`Capability::FolderAccess`] (nothing is sent); a protocol error when the answer is not
    /// what the backend documents (its text is never quoted, only a missing field is named); `Cancelled`, `Timeout`,
    /// `Transport` and `Closed` as for every call.
    // TEST:access_wire[a_core_that_reports_the_questions_is_asked_and_the_answer_is_read, a_status_without_the_report_says_nothing, a_core_that_does_not_announce_the_report_is_not_asked, an_answer_that_does_not_fit_is_a_protocol_error_without_its_text]
    pub fn folder_access(&self, options: CallOptions) -> Result<Option<FolderAccess>, Error> {
        if !self.info().supports(Capability::FolderAccess) {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "the backend reports no folder questions here",
            ));
        }
        let mut status = self.call("server.status", json!({}), options)?;
        if !status.is_object() {
            return Err(Error::new(
                ErrorKind::Protocol,
                "server.status: the reply is not what the backend documents",
            ));
        }
        // An absent field and a null one both mean "nothing to report": the backend documents the field as absent
        // off macOS, and a null is the same thing said another way.
        match status.get_mut("folder_access").map(Value::take) {
            None | Some(Value::Null) => Ok(None),
            Some(report) => read("server.status", report).map(Some),
        }
    }
}

//! The terminal history calls (`terminal.history.*`) of dogr-backend on a connection (design D58).
//!
//! Each call is one request and one answer on the control channel: the parameters are built here, the answer is read
//! by the serde types of [`crate::history`]. A backend that does not list the method answers `Unsupported` before
//! anything is sent, the same as for the other services.

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::connection::Connection;
use super::services::with_default;
use crate::cancel::CallOptions;
use crate::error::{Error, ErrorKind};
use crate::history::{
    HISTORY_TIMEOUT, HistoryFetch, HistoryMetrics, HistoryPage, HistoryRange, HistorySearch,
    HistorySearchPage, TerminalHistory, invalid,
};
use crate::model::{Capability, PaneId, Size};

/// Reads the result of a history call as one of the history types.
///
/// A reply that does not fit is a protocol error. The text of serde's complaint is kept only when it names a missing
/// field: the other complaints quote the value they met, which here can be the text of a terminal.
///
/// * `method` - the method that was called.
/// * `reply` - the reply's result.
// TEST:history_wire[a_reply_that_does_not_fit_is_a_protocol_error_without_its_text]
// TEST:access_wire[an_answer_that_does_not_fit_is_a_protocol_error_without_its_text]
pub(super) fn read<T: DeserializeOwned>(method: &str, reply: Value) -> Result<T, Error> {
    serde_json::from_value(reply).map_err(|e| {
        let text = e.to_string();
        let detail = if text.starts_with("missing field") {
            format!(": {text}")
        } else {
            String::new()
        };
        Error::new(
            ErrorKind::Protocol,
            format!("{method}: the reply is not what the backend documents{detail}"),
        )
    })
}

/// Checks that the backend offers a history ability, before anything is sent.
///
/// The connection's hello lists the methods, but a backend that runs with no stored history lists them and leaves the
/// feature out, so the capability (methods and feature together) is what decides.
///
/// * `connection` - the connection.
/// * `capability` - `PagedHistory` for the paging calls, `HistorySearch` for the search.
/// * `method` - the method the call needs, for the message.
// TEST:history_wire[the_capabilities_follow_the_hello]
fn require(connection: &Connection, capability: Capability, method: &str) -> Result<(), Error> {
    if connection.info().supports(capability) {
        Ok(())
    } else {
        Err(Error::new(
            ErrorKind::Unsupported,
            format!("the backend offers no {method} here"),
        ))
    }
}

/// Checks a width.
///
/// * `cols` - the number of columns; the backend refuses 0.
fn check_cols(cols: u16) -> Result<(), Error> {
    if cols == 0 {
        Err(invalid("the width must be at least 1 column"))
    } else {
        Ok(())
    }
}

impl TerminalHistory for Connection {
    // TEST:history_wire[the_counts_are_read_and_a_width_not_counted_yet_says_building]
    fn history_metrics(
        &self,
        pane: &PaneId,
        size: Size,
        options: CallOptions,
    ) -> Result<HistoryMetrics, Error> {
        require(self, Capability::PagedHistory, "terminal.history.metrics")?;
        check_cols(size.cols)?;
        let reply = self.call(
            "terminal.history.metrics",
            json!({"terminal": pane.0.native, "cols": size.cols, "rows": size.rows}),
            with_default(options, HISTORY_TIMEOUT),
        )?;
        read("terminal.history.metrics", reply)
    }

    // TEST:history_wire[a_fetch_names_its_target_as_the_backend_writes_it, a_page_is_read_with_its_styles_and_links]
    fn history_fetch(
        &self,
        pane: &PaneId,
        size: Size,
        request: &HistoryFetch,
        options: CallOptions,
    ) -> Result<HistoryPage, Error> {
        require(self, Capability::PagedHistory, "terminal.history.fetch")?;
        check_cols(size.cols)?;
        let mut params = json!({
            "terminal": pane.0.native,
            "cols": size.cols,
            "rows": size.rows,
            "target": request.target.wire()?,
        });
        if let Some(limit) = request.limit {
            params["limit"] = limit.into();
        }
        let reply = self.call(
            "terminal.history.fetch",
            params,
            with_default(options, HISTORY_TIMEOUT),
        )?;
        read("terminal.history.fetch", reply)
    }

    // TEST:history_wire[a_selection_is_copied_as_text]
    fn history_copy(
        &self,
        pane: &PaneId,
        cols: u16,
        range: &HistoryRange,
        options: CallOptions,
    ) -> Result<String, Error> {
        require(self, Capability::PagedHistory, "terminal.history.copy")?;
        check_cols(cols)?;
        let reply = self.call(
            "terminal.history.copy",
            json!({
                "terminal": pane.0.native,
                "cols": cols,
                "start_anchor": {"seq": range.start.seq, "sub_wrap": range.start.sub_wrap},
                "start_col": range.start_col,
                "end_anchor": {"seq": range.end.seq, "sub_wrap": range.end.sub_wrap},
                "end_col": range.end_col,
            }),
            with_default(options, HISTORY_TIMEOUT),
        )?;
        reply["text"].as_str().map(str::to_owned).ok_or_else(|| {
            Error::new(
                ErrorKind::Protocol,
                "terminal.history.copy: the reply has no text",
            )
        })
    }

    // TEST:history_wire[a_search_goes_on_from_its_cursor]
    fn history_search(
        &self,
        pane: &PaneId,
        request: &HistorySearch,
        options: CallOptions,
    ) -> Result<HistorySearchPage, Error> {
        require(self, Capability::HistorySearch, "terminal.history.search")?;
        // A backend that does not know `regex` would take the pattern for a literal and answer with the wrong list, so
        // it is refused here, before anything is sent.
        if request.regex {
            require(
                self,
                Capability::RegexSearch,
                "terminal.history.search with regex",
            )?;
        }
        if let Some(cols) = request.cols {
            check_cols(cols)?;
        }
        if request.scan_lines == Some(0) {
            return Err(invalid("scan_lines must be at least 1"));
        }
        let mut params = json!({"terminal": pane.0.native, "query": request.query});
        if request.regex {
            params["regex"] = true.into();
        }
        if let Some(before) = &request.before {
            params["before"] = json!({"seq": before.seq, "byte_offset": before.byte_offset});
        }
        if let Some(cols) = request.cols {
            params["cols"] = cols.into();
        }
        if let Some(limit) = request.limit {
            params["limit"] = limit.into();
        }
        if let Some(lines) = request.scan_lines {
            params["scan_lines"] = lines.into();
        }
        let reply = self.call(
            "terminal.history.search",
            params,
            with_default(options, HISTORY_TIMEOUT),
        )?;
        read("terminal.history.search", reply)
    }
}

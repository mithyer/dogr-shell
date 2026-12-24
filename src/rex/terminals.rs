//! Rex's answers to the terminal commands (design D30): input as `block.event` (a paste and key presses), a closed
//! block for `kill`, and the list of terminal blocks read from the world.
//!
//! Rex has no labels on terminals, no keep-alive setting and no smart interrupt call, so `label`, `keep` and
//! `interrupt` are `Unsupported` here (`keys` with `ctrl+c` does the last one).

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::cancel::CallOptions;
use crate::commands::{
    CommandName, Key, KeyCode, LayoutAction, LayoutPlacement, LayoutResult, LayoutSide, MachineAdd,
    MachineEntry, ReadKind, ReadOutput, ReadScope, TerminalEntry, Terminals, WaitOutcome,
    WaitReason, WaitSpec, find_machine, first_world, foreign,
};
use crate::error::{ActionRequired, Error, ErrorKind};
use crate::live::Terminal;
use crate::model::BackendInfo;

use super::hosts;
use super::layout::{Placement, Side};
use super::live::RexLive;
use super::mapping::activity;

/// The text prefix of a Rex address.
const PREFIX: &str = "rex:";

/// The most bytes of text one `format` or `blob_read` reply is asked to hold. Rex lowers anything above this to this
/// (960 KiB); the number is measured once the text is encoded as a JSON string.
const READ_CHUNK: u64 = 983_040;

/// The most text `read` collects. Rex keeps about 64 MiB of scrollback, so this is twice what a terminal can hold:
/// a server that never says it is done cannot make the tool allocate without end.
const READ_LIMIT: usize = 128 << 20;

/// The pause between two looks of a wait at the terminal. Rex has no event for a program's status or its end
/// (design section 5.4), so a wait asks; this is short enough for a person and cheap for a small answer.
const WAIT_POLL: Duration = Duration::from_millis(250);

/// The longest pause between two reads of the whole text when a wait is for a text. Each read of a long scrollback
/// is large, so the pause grows from [`WAIT_POLL`] up to this while nothing is found.
const WAIT_TEXT_POLL_MAX: Duration = Duration::from_secs(2);

/// An error for a request that is not usable; nothing was sent.
///
/// * `text` - what is wrong, without secrets.
fn invalid(text: &str) -> Error {
    Error::new(ErrorKind::Protocol, text).with_action(ActionRequired::InvalidInput)
}

/// An error for a command Rex has no call for.
///
/// * `command` - the command's name.
/// * `hint` - what to do instead, when there is something.
fn missing(command: &str, hint: &str) -> Error {
    Error::new(
        ErrorKind::Unsupported,
        format!("Rex has no `{command}` for terminals{hint}"),
    )
}

/// Turns the placement of a command into the one of the layout calls.
///
/// * `placement` - what the command carries.
fn placement(placement: &LayoutPlacement) -> Placement {
    let side = match placement.side {
        LayoutSide::Before => Side::Before,
        LayoutSide::After => Side::After,
    };
    Placement {
        axis: placement.axis,
        side,
        ratio: placement.ratio,
    }
}

impl RexLive {
    /// Takes the session and the block out of a terminal.
    ///
    /// * `terminal` - the terminal.
    ///
    /// # Errors
    /// `Unsupported` for a terminal of the other backend.
    fn parts<'a>(&self, terminal: &'a Terminal) -> Result<(&'a str, &'a str), Error> {
        match terminal {
            Terminal::Rex { session, block } => Ok((session, block)),
            _ => Err(foreign("Rex")),
        }
    }

    /// Sends one `block.event`.
    ///
    /// * `terminal` - the terminal.
    /// * `kind` - the event's type (`key` or `paste`).
    /// * `payload` - the event's own fields.
    /// * `call` - deadline and cancellation; the call is a changing one.
    fn event(
        &self,
        terminal: &Terminal,
        kind: &str,
        payload: Value,
        call: &CallOptions,
    ) -> Result<(), Error> {
        let (session, block) = self.parts(terminal)?;
        self.connection()
            .session_call(
                session,
                "block.event",
                json!({
                    "session_id": session,
                    "block_id": block,
                    "event": { "type": kind, "payload": payload },
                }),
                call.clone().mutating(),
            )
            .map(|_| ())
    }
}

impl Terminals for RexLive {
    fn info(&self) -> BackendInfo {
        self.connection().info()
    }

    fn supports(&self, command: CommandName) -> bool {
        !matches!(
            command,
            CommandName::Label
                | CommandName::Keep
                | CommandName::Interrupt
                // The client dials a host itself; the server only keeps its address (D36).
                | CommandName::MachineConnect
                // Rex runs programs only inside its terminals; it has no call that runs one beside them (D38).
                | CommandName::Exec
                // Rex has no call that reads the lines of a file, and no documents (D34). Its host list is its
                // machine list (D35), so `machine_ls` is supported.
                | CommandName::FileRead
                | CommandName::DocGet
                | CommandName::DocSet
                // Rex has no call that puts a file beside a terminal (D40), and none that edits a file (D41).
                | CommandName::Put
                | CommandName::FileEdit
                // Rex has no call that writes a file either (D42).
                | CommandName::FileWrite
                // Rex gives its whole scrollback through `read --all`; the paged, searchable history is
                // dogr-backend's own (D58).
                | CommandName::HistoryInfo
                | CommandName::History
                | CommandName::HistoryCopy
                | CommandName::HistorySearch
                // Rex keeps no command that starts a program again (D60).
                | CommandName::ResumeArgs
        )
    }

    // TEST:commands_rex[the_host_list_is_the_machine_list]
    fn machines(&self, call: CallOptions) -> Result<Vec<MachineEntry>, Error> {
        let reply = self.connection().call("hosts.list", json!({}), call)?;
        let facts = self.connection().facts();
        // This server first, as herdr-core lists its own host first; then the addresses it keeps (D35).
        let mut list = vec![hosts::own(facts, self.machine_name())];
        list.extend(hosts::address_book(&reply, &facts.host_id)?);
        Ok(list)
    }

    // TEST:commands_rex[a_host_is_added_and_removed, a_host_request_with_a_field_of_herdr_core_is_refused]
    fn machine_add(&self, add: &MachineAdd, call: CallOptions) -> Result<MachineEntry, Error> {
        let params = hosts::put_params(add)?;
        let reply = self
            .connection()
            .call("hosts.put", params, call.mutating())
            // A label that is taken comes back as a plain conflict; say which kind, as herdr-core does.
            .map_err(|error| {
                if error.kind == ErrorKind::Conflict && error.action.is_none() {
                    error.with_action(ActionRequired::NameTaken)
                } else {
                    error
                }
            })?;
        hosts::added(&reply)
    }

    // TEST:commands_rex[a_host_is_added_and_removed]
    fn machine_rm(&self, machine: &str, call: CallOptions) -> Result<(), Error> {
        let mut read = call.clone();
        read.mutating = false;
        let list = self.machines(read)?;
        let entry = find_machine(&list, machine)?;
        let reply =
            self.connection()
                .call("hosts.remove", json!({ "id": entry.id }), call.mutating())?;
        // Rex answers `removed: false` for an id that is not in the list (it went between the two calls).
        if hosts::was_removed(&reply) {
            Ok(())
        } else {
            Err(Error::new(
                ErrorKind::NotFound,
                format!("the server no longer lists the host {machine:?}"),
            ))
        }
    }

    // TEST:commands_rex[a_host_is_renamed]
    fn machine_rename(
        &self,
        machine: &str,
        name: &str,
        call: CallOptions,
    ) -> Result<MachineEntry, Error> {
        let mut read = call.clone();
        read.mutating = false;
        let reply = self.connection().call("hosts.list", json!({}), read)?;
        let facts = self.connection().facts();
        let mut list = vec![hosts::own(facts, self.machine_name())];
        list.extend(hosts::address_book(&reply, &facts.host_id)?);
        let entry = find_machine(&list, machine)?;
        let params = hosts::rename_params(&reply, &entry.id, name)?;
        let stored = self
            .connection()
            .call("hosts.put", params, call.clone().mutating())
            // A label that another host has comes back as a plain conflict; say which kind, as `machine_add` does.
            .map_err(|error| {
                if error.kind == ErrorKind::Conflict && error.action.is_none() {
                    error.with_action(ActionRequired::NameTaken)
                } else {
                    error
                }
            })?;
        let renamed = hosts::added(&stored)?;
        // A put whose id is no longer in the list ADDS a host under a new id (verified on Rex Server 1.0.1). That
        // happens only when the host was removed between the two calls: take the new one back out and say so.
        if renamed.id != entry.id {
            let _ = self.connection().call(
                "hosts.remove",
                json!({ "id": renamed.id }),
                call.mutating(),
            );
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("the server no longer lists the host {machine:?}"),
            ));
        }
        Ok(renamed)
    }

    // TEST:commands_rex[a_terminal_address_is_read_from_text]
    fn terminal(&self, text: &str) -> Result<Terminal, Error> {
        let rest = text.strip_prefix(PREFIX).unwrap_or(text);
        // A herdr-core address (`herdr:t7`, `t7`) has no slash after its prefix, a Rex one is `<session>/<block>`.
        match rest.split_once('/') {
            Some((session, block))
                if !session.is_empty()
                    && !block.is_empty()
                    && !block.contains('/')
                    && !text.starts_with("herdr:")
                    && crate::commands::address_text_is_usable(rest) =>
            {
                Ok(Terminal::Rex {
                    session: session.to_owned(),
                    block: block.to_owned(),
                })
            }
            _ => Err(invalid(&format!(
                "not a Rex terminal address (rex:<session>/<block>): {text:?}"
            ))),
        }
    }

    // TEST:commands_rex[every_command_is_answered_by_a_scratch_rex]
    fn list(&self, call: CallOptions) -> Result<Vec<TerminalEntry>, Error> {
        // One look at the world; the concrete watch knows which session each block is in, also for a block that no
        // window shows.
        let watch = self.start_watch(1)?;
        let world = first_world(&watch, &call)?;
        Ok(world
            .panes()
            .filter_map(|pane| {
                let block = pane.id.0.native.clone();
                let session = watch.session_of(&block)?;
                Some(TerminalEntry::new(
                    Terminal::Rex { session, block },
                    pane.clone(),
                ))
            })
            .collect())
    }

    // TEST:commands_rex[every_command_is_answered_by_a_scratch_rex]
    fn kill(&self, terminal: &Terminal, call: CallOptions) -> Result<(), Error> {
        let (session, block) = self.parts(terminal)?;
        // Only the block: a session a person made keeps its other blocks. The session stays, empty (see `rm`).
        self.close_block(session, block, call)
    }

    // TEST:commands_rex[every_command_is_answered_by_a_scratch_rex, rm_refuses_a_session_that_still_holds_terminals]
    fn rm(&self, terminal: &Terminal, call: CallOptions) -> Result<(), Error> {
        let (session, block) = self.parts(terminal)?;
        // What is left of a Rex terminal after `kill` is its empty session. Destroying a session that still holds
        // a terminal would end programs nobody asked to end, so look first.
        let reply = self.connection().session_call(
            session,
            "session.list_blocks",
            json!({ "session_id": session }),
            call.clone(),
        )?;
        let blocks = reply["blocks"].as_array().ok_or_else(|| {
            Error::new(
                ErrorKind::Protocol,
                "session.list_blocks answered without a block list",
            )
        })?;
        if blocks.iter().any(|b| b["block_id"].as_str() == Some(block)) {
            return Err(Error::new(
                ErrorKind::Conflict,
                "the terminal still runs; `kill` it first",
            ));
        }
        if !blocks.is_empty() {
            return Err(Error::new(
                ErrorKind::Conflict,
                "the session still holds other terminals, so it is not removed",
            ));
        }
        self.connection()
            .call(
                "session.destroy",
                json!({ "session_id": session }),
                call.mutating(),
            )
            .map(|_| ())
    }

    fn label(
        &self,
        _terminal: &Terminal,
        _labels: &[(String, String)],
        _call: CallOptions,
    ) -> Result<(), Error> {
        Err(missing("label", ""))
    }

    fn keep(&self, _terminal: &Terminal, _keep: bool, _call: CallOptions) -> Result<(), Error> {
        Err(missing("keep", ""))
    }

    // TEST:commands_rex[every_command_is_answered_by_a_scratch_rex]
    fn send(
        &self,
        terminal: &Terminal,
        text: &str,
        submit: bool,
        call: CallOptions,
    ) -> Result<(), Error> {
        // A paste, as a person's paste is: a program that has asked for bracketed paste gets the markers.
        self.event(terminal, "paste", json!({ "text": text }), &call)?;
        if submit {
            self.event(
                terminal,
                "key",
                Key::plain(KeyCode::Enter).rex_event(),
                &call,
            )?;
        }
        Ok(())
    }

    // TEST:commands_rex[every_command_is_answered_by_a_scratch_rex, a_keys_command_without_keys_is_refused]
    fn keys(&self, terminal: &Terminal, keys: &[Key], call: CallOptions) -> Result<(), Error> {
        if keys.is_empty() {
            return Err(invalid("at least one key is needed"));
        }
        // One event per key, in order; a failure in the middle is reported as it is (the earlier keys went in).
        for key in keys {
            self.event(terminal, "key", key.rex_event(), &call)?;
        }
        Ok(())
    }

    fn interrupt(&self, _terminal: &Terminal, _call: CallOptions) -> Result<(), Error> {
        Err(missing("interrupt", "; send the key `ctrl+c` with `keys`"))
    }

    // TEST:commands_rex[read_gives_the_text_of_one_answer, read_collects_a_long_text_in_parts, read_refuses_history_lines]
    fn read(
        &self,
        terminal: &Terminal,
        scope: ReadScope,
        call: CallOptions,
    ) -> Result<ReadOutput, Error> {
        let (session, block) = self.parts(terminal)?;
        if let ReadScope::Lines(_) = scope {
            // Rex's `format` always starts at the oldest line; cutting the last N lines here would mean deciding
            // which lines belong to the screen, and the library never reads terminal text (design D32 (1)).
            return Err(missing(
                "read --lines",
                "; it gives the whole scrollback, so use `--all` or no option",
            ));
        }
        let first = self.connection().block_call(
            session,
            block,
            "com.superlogical.terminal.format",
            json!({ "format": "text", "trim": true, "max_bytes": READ_CHUNK }),
            call.clone(),
        )?;
        let mut text = first["content"]
            .as_str()
            .ok_or_else(|| Error::new(ErrorKind::Protocol, "format answered without content"))?
            .to_owned();
        // A reply with an `id` holds only the first part; the rest is read from that stored result, which keeps
        // every part from one moment of the screen.
        if let Some(id) = first["id"].as_u64() {
            loop {
                let part = self.connection().block_call(
                    session,
                    block,
                    "com.superlogical.terminal.blob_read",
                    json!({ "id": id, "offset": text.len(), "max_bytes": READ_CHUNK }),
                    call.clone(),
                )?;
                let data = part["data"].as_str().ok_or_else(|| {
                    Error::new(ErrorKind::Protocol, "blob_read answered without data")
                })?;
                text.push_str(data);
                if text.len() > READ_LIMIT {
                    return Err(Error::new(
                        ErrorKind::LimitExceeded,
                        "the terminal's text is larger than this library reads",
                    ));
                }
                if part["eof"].as_bool() == Some(true) {
                    break;
                }
                // A part that holds nothing and is not the end would repeat for ever.
                if data.is_empty() {
                    return Err(Error::new(
                        ErrorKind::Protocol,
                        "blob_read made no progress before the end of the text",
                    ));
                }
            }
        }
        Ok(ReadOutput {
            text,
            kind: ReadKind::All,
            complete: true,
            note: None,
        })
    }

    // TEST:commands_rex[layout_changes_are_made_and_checked, layout_refuses_what_cannot_be_arranged_before_any_call]
    fn layout(&self, action: &LayoutAction, call: CallOptions) -> Result<LayoutResult, Error> {
        // Every layout call names one session, so terminals of two sessions cannot be arranged together. This is
        // checked before anything is sent.
        let mut session: Option<&str> = None;
        for terminal in action.terminals() {
            let (this, _) = self.parts(terminal)?;
            match session {
                Some(first) if first != this => {
                    return Err(invalid("the terminals are in different sessions"));
                }
                _ => session = Some(this),
            }
        }
        let session = session.ok_or_else(|| invalid("a layout change names no terminal"))?;
        let started = |block: String| Terminal::Rex {
            session: session.to_owned(),
            block,
        };
        match action {
            LayoutAction::Split {
                anchor,
                placement: place,
            } => {
                let (_, anchor) = self.parts(anchor)?;
                let block = self.split_block(session, anchor, placement(place), call)?;
                Ok(LayoutResult::Split {
                    terminal: started(block),
                })
            }
            LayoutAction::Move {
                terminal,
                anchor,
                placement: place,
            } => {
                let (_, block) = self.parts(terminal)?;
                let (_, anchor) = self.parts(anchor)?;
                self.move_block(session, block, anchor, placement(place), call)?;
                Ok(LayoutResult::Move)
            }
            LayoutAction::Swap { first, second } => {
                let (_, first) = self.parts(first)?;
                let (_, second) = self.parts(second)?;
                self.swap_blocks(session, first, second, call)?;
                Ok(LayoutResult::Swap)
            }
            LayoutAction::Resize {
                before,
                after,
                axis,
                ratio,
            } => {
                let (_, before) = self.parts(before)?;
                let (_, after) = self.parts(after)?;
                self.resize_split(session, *axis, before, after, *ratio, call)?;
                Ok(LayoutResult::Resize)
            }
            LayoutAction::NewWindow { .. } => {
                let window = self.new_window(session, call)?;
                Ok(LayoutResult::NewWindow {
                    window: window.window,
                    terminal: started(window.block),
                })
            }
        }
    }

    // TEST:commands_rex[wait_ends_when_the_terminal_is_gone, wait_looks_at_an_activity_that_already_holds, wait_sees_a_text_printed_after_it_started, wait_gives_up_at_its_limit]
    fn wait(
        &self,
        terminal: &Terminal,
        spec: &WaitSpec,
        call: CallOptions,
    ) -> Result<WaitOutcome, Error> {
        let (session, block) = self.parts(terminal)?;
        spec.check()?;
        let started = Instant::now();
        let limit = Duration::from_millis(spec.timeout_ms);
        let outcome = |reason, state, code| WaitOutcome {
            reason,
            state,
            exit_code: code,
            signal: None,
            waited_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        // How many times the text was on the terminal when the wait started: only a new one counts. A count and
        // not a position, because the text the server keeps is cut at its start when it is full.
        let mut before = None;
        let mut text_pause = WAIT_POLL;
        let mut next_text_read = started;
        let mut first = true;
        let mut last_state = None;
        loop {
            // The look at the program's status doubles as the look at whether the terminal is still there: Rex has
            // no event for an ending (design section 5.4) and answers `not_found` for a block that is gone.
            let status = self.connection().block_call(
                session,
                block,
                "com.superlogical.terminal.program_status",
                json!({}),
                call.clone(),
            );
            match status {
                Ok(status) => {
                    let state = activity(Some(&status)).0.state;
                    last_state = Some(state);
                    if spec.states.contains(&state) {
                        return Ok(outcome(WaitReason::State, Some(state), None));
                    }
                }
                // Gone at the start is a wrong address; gone later is the ending the wait is for. Rex does not say
                // how the program ended, so there is no exit code.
                Err(error) if error.kind == ErrorKind::NotFound && !first => {
                    return Ok(outcome(WaitReason::Exit, last_state, None));
                }
                Err(error) => return Err(error),
            }
            // The text is read at most as often as the pause allows: a read costs more as the scrollback grows.
            if let Some(needle) = spec
                .output
                .as_ref()
                .filter(|_| Instant::now() >= next_text_read)
            {
                let text = self.read(terminal, ReadScope::Default, call.clone());
                match text {
                    Ok(read) => {
                        let seen = read.text.matches(needle.as_str()).count();
                        match before {
                            None => before = Some(seen),
                            Some(count) if seen > count => {
                                return Ok(outcome(WaitReason::Output, last_state, None));
                            }
                            Some(_) => {}
                        }
                    }
                    Err(error) if error.kind == ErrorKind::NotFound && !first => {
                        return Ok(outcome(WaitReason::Exit, last_state, None));
                    }
                    Err(error) => return Err(error),
                }
                next_text_read = Instant::now() + text_pause;
                text_pause = (text_pause * 2).min(WAIT_TEXT_POLL_MAX);
            }
            first = false;
            let remaining = limit.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Ok(outcome(WaitReason::Timeout, last_state, None));
            }
            if call.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                return Err(Error::new(ErrorKind::Cancelled, "the wait was cancelled"));
            }
            std::thread::sleep(WAIT_POLL.min(remaining));
        }
    }
}

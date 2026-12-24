//! herdr-core's answers to the terminal commands (design D30): `terminal.kill`, `.rm`, `.label`, `.keep`, `.send`,
//! `.keys`, `.interrupt` and `.read` on one [`HerdrLive`], and the list of terminals read from the world.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::access::FolderAccess;
use crate::cancel::CallOptions;
use crate::commands::{
    CommandName, ExecJob, ExecOutcome, FileSaved, Key, MachineAdd, MachineEntry, ReadKind,
    ReadOutput, ReadScope, TerminalEntry, Terminals, WaitOutcome, WaitReason, WaitSpec,
    find_machine, first_world, foreign,
};
use crate::error::Error;
use crate::error::ErrorKind;
use crate::history::{
    HistoryFetch, HistoryMetrics, HistoryPage, HistoryRange, HistorySearch, HistorySearchPage,
    TerminalHistory,
};
use crate::live::Terminal;
use crate::model::{
    ActivityState, BackendInfo, Capability, MachineId, PaneId, ScopedMachineId, Size,
};
use crate::resume::ResumeArgs;
use crate::services::{
    AddMachine, Document, Documents, EditFile, FILE_WRITE_TIMEOUT, FileAccess, FileText,
    FileTransfer, MachineAdmin, MachineExec, ReadFile, WriteFile,
};

use super::mapping::activity_state;

use super::live::HerdrLive;
use super::services::{invalid, label_object, require, with_default};
use super::watch::{Watch, WatchConfig};

/// How long `send`, `keys` and `interrupt` may take when the caller names no deadline: the core holds the text or
/// the keys back until the terminal has been quiet for about 3 seconds (longer while a person is typing a draft),
/// and `interrupt` watches the program for up to 10 seconds, so the connection's usual 10 seconds is too short.
const TALK_TIMEOUT: Duration = Duration::from_secs(30);

/// How much longer than the wait itself a `terminal.wait` request may take before its reply counts as lost.
const WAIT_SLACK: Duration = Duration::from_secs(15);

/// The most a document may hold, as JSON text: the core's own limit (`doc.set`, 1 MiB), checked here so a script is told
/// at once and without a call.
const DOCUMENT_MAX_BYTES: usize = 1 << 20;

/// The text prefix of a herdr-core address.
const PREFIX: &str = "herdr:";

impl HerdrLive {
    /// The core's own address of a terminal (`t7`, or `name/t7` on another machine), which every call takes.
    ///
    /// * `terminal` - the terminal.
    ///
    /// # Errors
    /// `Unsupported` for a terminal of the other backend.
    fn pane<'a>(&self, terminal: &'a Terminal) -> Result<&'a PaneId, Error> {
        match terminal {
            Terminal::Herdr(pane) => Ok(pane),
            _ => Err(foreign("herdr-core")),
        }
    }

    /// The machine a command names: the core's own when nothing is named, else the text as an id.
    ///
    /// The core takes a machine's name or its id in its `on` parameter and answers `machine_unknown` with the list of
    /// the ones it has, so the text is passed on as it is and not looked up here (one call fewer, and the core's own
    /// words when it is wrong).
    ///
    /// * `on` - the name or id as typed; `None` for the core's own machine.
    ///
    /// # Errors
    /// `Protocol` with `InvalidInput` for an empty text.
    fn machine_named(&self, on: Option<&str>) -> Result<ScopedMachineId, Error> {
        match on {
            None => Ok(self.host().clone()),
            Some("") => Err(invalid("the machine's name or id is empty")),
            Some(text) => Ok(ScopedMachineId::new(
                self.connection_id().clone(),
                MachineId::new(text),
            )),
        }
    }

    /// Finds an added machine by the text a person typed, in the core's own list.
    ///
    /// * `text` - the id or name as `machine ls` shows it.
    /// * `call` - deadline and cancellation of the list call (it only reads, whatever the caller's call is).
    ///
    /// # Errors
    /// What [`find_machine`] says, and the errors of the list.
    fn added_machine(&self, text: &str, call: &CallOptions) -> Result<ScopedMachineId, Error> {
        let mut read = call.clone();
        read.mutating = false;
        let list = self.machines(read)?;
        let entry = find_machine(&list, text)?;
        Ok(ScopedMachineId::new(
            self.connection_id().clone(),
            MachineId::new(entry.id.as_str()),
        ))
    }

    /// Calls a method that takes only the terminal, and ignores the answer.
    ///
    /// * `method` - the method; the call fails with `Unsupported` when the core does not list it.
    /// * `terminal` - the terminal.
    /// * `extra` - more parameters (an object), or `Null`.
    /// * `call` - deadline and cancellation; the call is a changing one.
    fn call_on(
        &self,
        method: &str,
        terminal: &Terminal,
        extra: Value,
        call: CallOptions,
    ) -> Result<(), Error> {
        let pane = self.pane(terminal)?;
        require(self.connection(), method)?;
        let mut params = json!({ "terminal": pane.0.native });
        if let Value::Object(more) = extra {
            for (key, value) in more {
                params[key] = value;
            }
        }
        self.connection()
            .call(method, params, call.mutating())
            .map(|_| ())
    }
}

impl Terminals for HerdrLive {
    fn info(&self) -> BackendInfo {
        self.connection().info()
    }

    fn supports(&self, command: CommandName) -> bool {
        let method = match command {
            // Both read the world, which every core can give.
            CommandName::Ls | CommandName::Get => return true,
            CommandName::Run => "terminal.run",
            CommandName::Kill => "terminal.kill",
            CommandName::Rm => "terminal.rm",
            CommandName::Label => "terminal.label",
            CommandName::Keep => "terminal.keep",
            CommandName::Send => "terminal.send",
            CommandName::Keys => "terminal.keys",
            CommandName::Interrupt => "terminal.interrupt",
            CommandName::Read => "terminal.read",
            CommandName::Wait => "terminal.wait",
            // The layout of herdr-core is a document the client writes, not something the core edits for it (D29).
            CommandName::Layout => return false,
            CommandName::MachineLs => "machine.list",
            CommandName::MachineAdd => "machine.add",
            CommandName::MachineRm => "machine.rm",
            CommandName::MachineConnect => "machine.connect",
            CommandName::MachineRename => "machine.rename",
            CommandName::Exec => "machine.exec",
            CommandName::FileRead => "file.read",
            CommandName::FileEdit => "file.edit",
            CommandName::FileWrite => "file.write",
            CommandName::DocGet => "doc.get",
            CommandName::DocSet => "doc.set",
            CommandName::Put => "terminal.put",
            // The history calls are a capability, not a bare method: a backend that runs with no stored history
            // lists the methods and leaves the feature out (D58).
            CommandName::HistoryInfo | CommandName::History | CommandName::HistoryCopy => {
                return self.info().supports(Capability::PagedHistory);
            }
            CommandName::HistorySearch => return self.info().supports(Capability::HistorySearch),
            // A capability, not a bare method: only dogr-backend keeps the command of a program (D60).
            CommandName::ResumeArgs => return self.info().supports(Capability::ResumeArgs),
        };
        self.connection().has_method(method)
    }

    // TEST:commands_herdr[the_history_commands_reach_the_backend_and_are_refused_by_a_core_without_them]
    fn history_info(
        &self,
        terminal: &Terminal,
        size: Size,
        call: CallOptions,
    ) -> Result<HistoryMetrics, Error> {
        let pane = self.pane(terminal)?;
        self.connection().history_metrics(pane, size, call)
    }

    // TEST:commands_herdr[the_history_commands_reach_the_backend_and_are_refused_by_a_core_without_them]
    fn history(
        &self,
        terminal: &Terminal,
        size: Size,
        fetch: &HistoryFetch,
        call: CallOptions,
    ) -> Result<HistoryPage, Error> {
        let pane = self.pane(terminal)?;
        self.connection().history_fetch(pane, size, fetch, call)
    }

    // TEST:commands_herdr[the_history_commands_reach_the_backend_and_are_refused_by_a_core_without_them]
    fn history_copy(
        &self,
        terminal: &Terminal,
        cols: u16,
        range: &HistoryRange,
        call: CallOptions,
    ) -> Result<String, Error> {
        let pane = self.pane(terminal)?;
        self.connection().history_copy(pane, cols, range, call)
    }

    // TEST:commands_herdr[the_history_commands_reach_the_backend_and_are_refused_by_a_core_without_them]
    fn history_search(
        &self,
        terminal: &Terminal,
        search: &HistorySearch,
        call: CallOptions,
    ) -> Result<HistorySearchPage, Error> {
        let pane = self.pane(terminal)?;
        self.connection().history_search(pane, search, call)
    }

    // TEST:access_wire[a_core_that_reports_the_questions_is_asked_and_the_answer_is_read, a_core_that_does_not_announce_the_report_is_not_asked]
    fn folder_access(&self, call: CallOptions) -> Result<Option<FolderAccess>, Error> {
        self.connection().folder_access(call)
    }

    // TEST:resume_wire[the_named_arguments_of_a_terminal_are_read, a_core_without_the_method_is_not_asked]
    fn resume_args(
        &self,
        terminal: &Terminal,
        names: &[&str],
        call: CallOptions,
    ) -> Result<Option<ResumeArgs>, Error> {
        let pane = self.pane(terminal)?;
        self.connection().resume_args(pane, names, call)
    }

    // TEST:commands_herdr[machines_files_and_documents_are_read]
    fn machines(&self, call: CallOptions) -> Result<Vec<MachineEntry>, Error> {
        let machines = self.connection().list(self.connection_id(), call)?;
        Ok(machines.iter().map(MachineEntry::from_machine).collect())
    }

    // TEST:commands_herdr[a_machine_is_added_connected_and_removed, a_machine_request_with_a_field_of_the_other_backend_is_refused]
    fn machine_add(&self, add: &MachineAdd, call: CallOptions) -> Result<MachineEntry, Error> {
        add.check_texts()?;
        // The core takes an ssh destination or a command, never both and never neither; its own refusal would say it
        // too, but only after the connection is asked, and it knows nothing of Rex's addresses.
        if !add.endpoints.is_empty() {
            return Err(invalid(
                "endpoints belong to a Rex host; herdr-core takes --ssh or --via",
            ));
        }
        if add.target.is_some() == add.via.is_some() {
            return Err(invalid(
                "give either an ssh destination or a command to reach the machine, not both and not neither",
            ));
        }
        if add.via.is_some() && add.name.is_none() {
            return Err(invalid("a machine added by a command needs a name"));
        }
        let request = AddMachine {
            target: add.target.clone(),
            via: add.via.clone(),
            name: add.name.clone(),
            session: add.session.clone(),
            temporary: add.temporary,
        };
        let machine = self
            .connection()
            .add(self.connection_id(), &request, call)?;
        Ok(MachineEntry::from_machine(&machine))
    }

    // TEST:commands_herdr[a_machine_is_added_connected_and_removed]
    fn machine_rm(&self, machine: &str, call: CallOptions) -> Result<(), Error> {
        let id = self.added_machine(machine, &call)?;
        self.connection().remove(&id, call)
    }

    // TEST:commands_herdr[a_machine_is_added_connected_and_removed]
    fn machine_connect(&self, machine: &str, call: CallOptions) -> Result<MachineEntry, Error> {
        let id = self.added_machine(machine, &call)?;
        let machine = self.connection().connect(&id, call)?;
        Ok(MachineEntry::from_machine(&machine))
    }

    // TEST:commands_herdr[a_machine_is_renamed]
    fn machine_rename(
        &self,
        machine: &str,
        name: &str,
        call: CallOptions,
    ) -> Result<MachineEntry, Error> {
        let id = self.added_machine(machine, &call)?;
        let renamed = self.connection().rename(&id, name, call)?;
        Ok(MachineEntry::from_machine(&renamed))
    }

    // TEST:commands_herdr[a_program_is_run_on_a_machine]
    fn exec(
        &self,
        on: Option<&str>,
        job: &ExecJob,
        call: CallOptions,
    ) -> Result<ExecOutcome, Error> {
        // The request is checked before the machine is looked at, so a bad job never reaches the core.
        let request = job.to_request()?;
        let machine = self.machine_named(on)?;
        let reply = self.connection().exec_with(&machine, &request, call)?;
        Ok(ExecOutcome::from_reply(&reply))
    }

    // TEST:commands_herdr[machines_files_and_documents_are_read]
    fn read_file(
        &self,
        on: Option<&str>,
        file: &ReadFile,
        call: CallOptions,
    ) -> Result<FileText, Error> {
        let machine = self.machine_named(on)?;
        self.connection().read_text(&machine, file, call)
    }

    // TEST:commands_herdr[machines_files_and_documents_are_read]
    fn document(&self, on: Option<&str>, name: &str, call: CallOptions) -> Result<Document, Error> {
        let machine = self.machine_named(on)?;
        self.connection().get(&machine, name, call)
    }

    // TEST:commands_herdr[a_document_is_written_only_with_its_version]
    fn document_set(
        &self,
        on: Option<&str>,
        name: &str,
        version: u64,
        value: &Value,
        call: CallOptions,
    ) -> Result<Document, Error> {
        // Both refusals come before the machine is looked at, so nothing reaches the core.
        crate::commands::check_document_value(value)?;
        let size = serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len());
        if size > DOCUMENT_MAX_BYTES {
            return Err(invalid(&format!(
                "the document is {size} bytes as JSON; the core keeps at most {DOCUMENT_MAX_BYTES}"
            )));
        }
        let machine = self.machine_named(on)?;
        self.connection()
            .compare_set(&machine, name, version, value, call)
    }

    // TEST:commands_herdr[a_file_is_edited_by_exact_text]
    fn edit_file(
        &self,
        on: Option<&str>,
        edit: &EditFile,
        call: CallOptions,
    ) -> Result<FileSaved, Error> {
        // The start of a relative path is the caller's to name, and this is said before the machine is looked at, so
        // a path that would land in the core's own folder never reaches the core (D41).
        crate::commands::needs_a_start(&edit.path, edit.cwd.as_deref())?;
        let machine = self.machine_named(on)?;
        self.connection().edit_text(&machine, edit, call)
    }

    // TEST:commands_herdr[a_file_is_written_when_it_is_not_there]
    fn write_file(
        &self,
        on: Option<&str>,
        file: &WriteFile,
        bytes: &[u8],
        call: CallOptions,
    ) -> Result<FileSaved, Error> {
        // As for an edit (D41 (4)): a write is told where a relative path starts, before the machine is looked at.
        crate::commands::needs_a_start(&file.path, file.cwd.as_deref())?;
        let machine = self.machine_named(on)?;
        self.connection().write_file(&machine, file, bytes, call)
    }

    // TEST:commands_herdr[a_file_is_put_beside_a_terminal]
    fn put(
        &self,
        terminal: &Terminal,
        name: &str,
        bytes: &[u8],
        call: CallOptions,
    ) -> Result<FileSaved, Error> {
        let pane = self.pane(terminal)?;
        // The library checks the name and the size before it sends; the reply has the path, and the count is the
        // bytes that were given, which is what the core wrote.
        let path = self.connection().put_file(
            pane,
            name,
            bytes,
            with_default(call, FILE_WRITE_TIMEOUT),
        )?;
        Ok(FileSaved {
            path,
            bytes: bytes.len() as u64,
        })
    }

    // TEST:commands_herdr[a_terminal_address_is_read_from_text]
    fn terminal(&self, text: &str) -> Result<Terminal, Error> {
        let address = text.strip_prefix(PREFIX).unwrap_or(text);
        // Another backend's prefix, or an address that is not one: the core would answer with a vague "no such
        // terminal", so refuse here with a clear text.
        if !crate::commands::address_text_is_usable(address) || address.starts_with("rex:") {
            return Err(invalid(&format!(
                "not a herdr-core terminal address: {text:?}"
            )));
        }
        // `name/t7` names a terminal on another machine; a bare `t7` is on the core's own machine.
        let machine = match address.split_once('/') {
            None => self.host().clone(),
            Some((name, _)) => {
                ScopedMachineId::new(self.connection_id().clone(), MachineId::new(name))
            }
        };
        Ok(Terminal::Herdr(PaneId::new(machine, address)))
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core]
    fn list(&self, call: CallOptions) -> Result<Vec<TerminalEntry>, Error> {
        // One look at the world: start a watch, take its first world, drop it again.
        let watch = Watch::start(
            self.connection(),
            WatchConfig::new(self.connection_id().clone(), 1),
        )?;
        let world = first_world(&watch, &call)?;
        Ok(world
            .panes()
            .map(|pane| TerminalEntry::new(Terminal::Herdr(pane.id.clone()), pane.clone()))
            .collect())
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core]
    fn get(&self, terminal: &Terminal, call: CallOptions) -> Result<TerminalEntry, Error> {
        let wanted = self.pane(terminal)?;
        // Only the core's own address matters: the machine of a terminal read from text is a best guess.
        self.list(call)?
            .into_iter()
            .find(|entry| matches!(&entry.address, Terminal::Herdr(p) if p.0.native == wanted.0.native))
            .ok_or_else(|| {
                Error::new(
                    crate::error::ErrorKind::NotFound,
                    format!("no terminal {terminal}"),
                )
            })
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core]
    fn kill(&self, terminal: &Terminal, call: CallOptions) -> Result<(), Error> {
        self.call_on("terminal.kill", terminal, Value::Null, call)
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core]
    fn rm(&self, terminal: &Terminal, call: CallOptions) -> Result<(), Error> {
        self.call_on("terminal.rm", terminal, Value::Null, call)
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core, a_label_command_without_labels_is_refused]
    fn label(
        &self,
        terminal: &Terminal,
        labels: &[(String, String)],
        call: CallOptions,
    ) -> Result<(), Error> {
        if labels.is_empty() {
            return Err(invalid("at least one label is needed"));
        }
        self.call_on(
            "terminal.label",
            terminal,
            json!({ "labels": label_object(labels) }),
            call,
        )
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core]
    fn keep(&self, terminal: &Terminal, keep: bool, call: CallOptions) -> Result<(), Error> {
        self.call_on("terminal.keep", terminal, json!({ "keep": keep }), call)
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core, send_without_submit_is_unsupported]
    fn send(
        &self,
        terminal: &Terminal,
        text: &str,
        submit: bool,
        call: CallOptions,
    ) -> Result<(), Error> {
        // The core's `send` is "paste, then press Enter"; it has no call that pastes alone.
        if !submit {
            self.pane(terminal)?;
            return Err(Error::new(
                crate::error::ErrorKind::Unsupported,
                "herdr-core always presses Enter after send; use `keys` to type without it",
            ));
        }
        self.call_on(
            "terminal.send",
            terminal,
            json!({ "text": text }),
            with_default(call, TALK_TIMEOUT),
        )
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core, a_keys_command_without_keys_is_refused]
    fn keys(&self, terminal: &Terminal, keys: &[Key], call: CallOptions) -> Result<(), Error> {
        if keys.is_empty() {
            return Err(invalid("at least one key is needed"));
        }
        // The canonical text of a key is what `hc keys` reads (`ctrl+c`, `esc`, `f5`).
        let names: Vec<String> = keys.iter().map(Key::to_string).collect();
        self.call_on(
            "terminal.keys",
            terminal,
            json!({ "keys": names }),
            with_default(call, TALK_TIMEOUT),
        )
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core]
    fn interrupt(&self, terminal: &Terminal, call: CallOptions) -> Result<(), Error> {
        self.call_on(
            "terminal.interrupt",
            terminal,
            Value::Null,
            with_default(call, TALK_TIMEOUT),
        )
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core, read_asks_for_lines_and_refuses_the_whole_scrollback]
    fn read(
        &self,
        terminal: &Terminal,
        scope: ReadScope,
        call: CallOptions,
    ) -> Result<ReadOutput, Error> {
        let pane = self.pane(terminal)?;
        let lines = match scope {
            ReadScope::Default => 0,
            ReadScope::Lines(lines) => lines,
            // The core counts history in lines and has no call for "all of it": the owner chose not to fake one
            // (design D32 (1)).
            _ => {
                return Err(Error::new(
                    crate::error::ErrorKind::Unsupported,
                    "herdr-core reads the screen and a number of history lines (`--lines N`); \
                     the whole scrollback is a Rex call",
                ));
            }
        };
        require(self.connection(), "terminal.read")?;
        let reply = self.connection().call(
            "terminal.read",
            json!({ "terminal": pane.0.native, "lines": lines }),
            call,
        )?;
        let text = reply["text"].as_str().ok_or_else(|| {
            Error::new(
                crate::error::ErrorKind::Protocol,
                "terminal.read answered without text",
            )
        })?;
        // `how` says how the core got the text: the screen alone (also when history was asked for but a busy
        // full-screen program cannot be scrolled), history above the screen, or a full-screen program read by
        // scrolling it.
        let kind = match reply["how"].as_str() {
            Some("screen") => ReadKind::Screen,
            Some("history" | "stitched") => ReadKind::History,
            _ if lines == 0 => ReadKind::Screen,
            _ => ReadKind::History,
        };
        Ok(ReadOutput {
            text: text.to_owned(),
            kind,
            complete: reply["complete"].as_bool().unwrap_or(true),
            note: reply["why"].as_str().map(str::to_owned),
        })
    }

    // TEST:commands_herdr[wait_ends_on_the_first_condition_that_holds, wait_looks_at_an_activity_that_already_holds, wait_gives_up_at_its_limit]
    fn wait(
        &self,
        terminal: &Terminal,
        spec: &WaitSpec,
        call: CallOptions,
    ) -> Result<WaitOutcome, Error> {
        let pane = self.pane(terminal)?;
        spec.check()?;
        require(self.connection(), "terminal.wait")?;
        let started = Instant::now();
        let limit = Duration::from_millis(spec.timeout_ms);
        let outcome = |reason, state: Option<ActivityState>, code, signal| WaitOutcome {
            reason,
            state,
            exit_code: code,
            signal,
            waited_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        // An activity that already holds ends the wait at once. The core's own wait only reacts to a change, so
        // without this look a wait for `idle` on a terminal that is idle would last until the limit. A terminal that
        // is not in the world is left to the core's wait: it still knows a kept terminal whose program ended.
        if !spec.states.is_empty() {
            match self.get(terminal, call.clone()) {
                Ok(entry) if spec.states.contains(&entry.pane.activity.state) => {
                    return Ok(outcome(
                        WaitReason::State,
                        Some(entry.pane.activity.state),
                        None,
                        None,
                    ));
                }
                Ok(_) => {}
                Err(error) if error.kind == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        let mut last_state = None;
        loop {
            let remaining = limit.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Ok(outcome(WaitReason::Timeout, last_state, None, None));
            }
            // The core's wait ends on any program status that is not `working`, on an exit and on the text, and
            // checks in at its own timeout. What it ends on and the caller did not ask for is waited out again.
            let mut params = json!({
                "terminal": pane.0.native,
                "timeout": remaining.as_secs_f64(),
            });
            if let Some(text) = &spec.output {
                params["output"] = json!(text);
            }
            // The reply comes when the wait ends, so the request may take as long as the wait does.
            let mut options = call.clone();
            options.timeout = Some(remaining + WAIT_SLACK);
            let reply = self.connection().call("terminal.wait", params, options)?;
            let state = reply["status"].as_str().map(activity_state);
            last_state = state.or(last_state);
            let code = reply["exit_code"]
                .as_i64()
                .and_then(|c| i32::try_from(c).ok());
            let signal = reply["signal"].as_i64().and_then(|c| i32::try_from(c).ok());
            match reply["reason"].as_str() {
                Some("exit") => return Ok(outcome(WaitReason::Exit, state, code, signal)),
                Some("output") if spec.output.is_some() => {
                    return Ok(outcome(WaitReason::Output, state, None, None));
                }
                Some("status") => {
                    if let Some(state) = state.filter(|s| spec.states.contains(s)) {
                        return Ok(outcome(WaitReason::State, Some(state), None, None));
                    }
                    // Not wanted: wait again, but not in a tight loop if the core keeps answering at once.
                    std::thread::sleep(Duration::from_millis(200).min(remaining));
                }
                Some("timeout") => {
                    return Ok(outcome(WaitReason::Timeout, state, None, None));
                }
                _ => std::thread::sleep(Duration::from_millis(200).min(remaining)),
            }
        }
    }
}

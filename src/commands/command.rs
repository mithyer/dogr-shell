//! The requests, answers and envelope of the terminal commands (design D30).
//!
//! These types are the single description of a command: the `dgrs` tool parses its arguments into a [`Command`],
//! runs it through [`super::Terminals::execute`] and prints the [`Envelope`] it gets back with `serde_json`, so the
//! JSON a script reads is exactly the Rust value a program would see. Nothing here is specific to one backend.

use std::fmt;
use std::time::Duration;

use serde::de::Error as _;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};

use crate::base64;
use crate::error::Error;
use crate::history::{
    HISTORY_TIMEOUT, HistoryFetch, HistoryMetrics, HistoryPage, HistoryRange, HistorySearch,
    HistorySearchPage,
};
use crate::live::{StartOptions, Terminal};
use crate::model::{BackendKind, Pane, Redactor, Size};
use crate::resume::ResumeArgs;
use crate::services::{
    Document, EditFile, FILE_WRITE_TIMEOUT, FileText, MACHINE_DIAL_TIMEOUT, ReadFile, WriteFile,
};

use super::exec::{ExecJob, ExecOutcome};
use super::file::FileSaved;
use super::history::HistoryCopied;
use super::key::Key;
use super::layout::{LayoutAction, LayoutResult};
use super::machine::{MachineAdd, MachineEntry};
use super::read::{ReadOutput, ReadScope};
use super::wait::{WaitOutcome, WaitSpec};

/// The `schema` text of an [`Envelope`]; a change that breaks a reader raises the number.
pub const ENVELOPE_SCHEMA: &str = "dogr-shell.cmd/1";

/// The name of a command, which is also its name in JSON and on the command line.
// TEST:commands_model[every_command_has_a_name_and_one_variant_each]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CommandName {
    /// List the terminals.
    Ls,
    /// Show one terminal.
    Get,
    /// Start a terminal.
    Run,
    /// End a terminal's program.
    Kill,
    /// Remove what is left of an ended terminal.
    Rm,
    /// Set or remove labels.
    Label,
    /// Choose whether a lost program is replaced by a shell.
    Keep,
    /// Paste text.
    Send,
    /// Press keys.
    Keys,
    /// Press the stop key.
    Interrupt,
    /// Read the text of a terminal.
    Read,
    /// Hold until a terminal's program ends, reaches an activity or prints a text.
    Wait,
    /// Change how the terminals of a window are arranged (Rex only).
    Layout,
    /// List the machines a backend reaches.
    MachineLs,
    /// Add a machine to the backend.
    MachineAdd,
    /// Remove an added machine; its terminals there keep running.
    MachineRm,
    /// Dial an added machine again now (herdr-core only).
    MachineConnect,
    /// Give an added machine a new name.
    MachineRename,
    /// Run a program on a machine without a terminal and collect its output.
    Exec,
    /// Read lines of a text file on a machine (herdr-core only).
    FileRead,
    /// Read a named document of a machine (herdr-core only).
    DocGet,
    /// Write a named document of a machine if nobody wrote it since it was read (herdr-core only).
    DocSet,
    /// Put a file beside a terminal, on the terminal's own machine (herdr-core only).
    Put,
    /// Replace exact texts in a text file of a machine (herdr-core only).
    FileEdit,
    /// Write a whole file on a machine, by default only if it is not there yet (herdr-core only).
    FileWrite,
    /// How many rows a terminal's stored history takes at a width (dogr-backend only).
    HistoryInfo,
    /// Read a page of rows of a terminal's stored history (dogr-backend only).
    History,
    /// Copy the text between two places of a terminal's stored history (dogr-backend only).
    HistoryCopy,
    /// Search a terminal's stored history (dogr-backend only).
    HistorySearch,
    /// Read named arguments of the command that starts a terminal's program again (dogr-backend only).
    ResumeArgs,
}

impl CommandName {
    /// Every command, in the order the documentation lists them.
    pub const ALL: [CommandName; 30] = [
        CommandName::Ls,
        CommandName::Get,
        CommandName::Run,
        CommandName::Kill,
        CommandName::Rm,
        CommandName::Label,
        CommandName::Keep,
        CommandName::Send,
        CommandName::Keys,
        CommandName::Interrupt,
        CommandName::Read,
        CommandName::Wait,
        CommandName::Layout,
        CommandName::MachineLs,
        CommandName::MachineAdd,
        CommandName::MachineRm,
        CommandName::MachineConnect,
        CommandName::MachineRename,
        CommandName::Exec,
        CommandName::FileRead,
        CommandName::DocGet,
        CommandName::DocSet,
        CommandName::Put,
        CommandName::FileEdit,
        CommandName::FileWrite,
        CommandName::HistoryInfo,
        CommandName::History,
        CommandName::HistoryCopy,
        CommandName::HistorySearch,
        CommandName::ResumeArgs,
    ];

    /// The name as written in JSON and on the command line.
    pub fn as_str(self) -> &'static str {
        match self {
            CommandName::Ls => "ls",
            CommandName::Get => "get",
            CommandName::Run => "run",
            CommandName::Kill => "kill",
            CommandName::Rm => "rm",
            CommandName::Label => "label",
            CommandName::Keep => "keep",
            CommandName::Send => "send",
            CommandName::Keys => "keys",
            CommandName::Interrupt => "interrupt",
            CommandName::Read => "read",
            CommandName::Wait => "wait",
            CommandName::Layout => "layout",
            CommandName::MachineLs => "machine_ls",
            CommandName::MachineAdd => "machine_add",
            CommandName::MachineRm => "machine_rm",
            CommandName::MachineConnect => "machine_connect",
            CommandName::MachineRename => "machine_rename",
            CommandName::Exec => "exec",
            CommandName::FileRead => "file_read",
            CommandName::DocGet => "doc_get",
            CommandName::DocSet => "doc_set",
            CommandName::Put => "put",
            CommandName::FileEdit => "file_edit",
            CommandName::FileWrite => "file_write",
            CommandName::HistoryInfo => "history_info",
            CommandName::History => "history",
            CommandName::HistoryCopy => "history_copy",
            CommandName::HistorySearch => "history_search",
            CommandName::ResumeArgs => "resume_args",
        }
    }

    /// Tells whether the command changes a terminal or the backend. The others only read, so they may be pointed at
    /// a running session (design D21).
    pub fn changes(self) -> bool {
        !matches!(
            self,
            CommandName::Ls
                | CommandName::Get
                | CommandName::Read
                | CommandName::Wait
                | CommandName::MachineLs
                | CommandName::FileRead
                | CommandName::DocGet
                | CommandName::HistoryInfo
                | CommandName::History
                | CommandName::HistoryCopy
                | CommandName::HistorySearch
                | CommandName::ResumeArgs
        )
    }
}

impl fmt::Display for CommandName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One request. The variant's snake-case name is the `command` field of its JSON.
// TEST:commands_model[every_command_has_a_name_and_one_variant_each, every_command_round_trips_through_json]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Command {
    /// List the terminals.
    Ls,
    /// Show one terminal.
    Get {
        /// The terminal.
        terminal: Terminal,
    },
    /// Start a terminal that nobody is attached to yet.
    Run {
        /// What to start.
        #[serde(default)]
        options: StartOptions,
    },
    /// End a terminal's program.
    Kill {
        /// The terminal.
        terminal: Terminal,
    },
    /// Remove what is left of an ended terminal.
    Rm {
        /// The terminal.
        terminal: Terminal,
    },
    /// Set labels; a pair with an empty value removes that label.
    Label {
        /// The terminal.
        terminal: Terminal,
        /// The labels, as an object in JSON.
        #[serde(with = "crate::live::label_pairs")]
        labels: Vec<(String, String)>,
    },
    /// Choose whether a lost program is replaced by a shell in place.
    Keep {
        /// The terminal.
        terminal: Terminal,
        /// True to keep the terminal alive with a shell.
        keep: bool,
    },
    /// Paste text into a terminal.
    Send {
        /// The terminal.
        terminal: Terminal,
        /// The text.
        text: String,
        /// Press Enter after the text. herdr-core always does (its `send` is "paste, then submit"), so `false` is
        /// `unsupported` there.
        #[serde(default = "yes")]
        submit: bool,
    },
    /// Press keys, in order.
    Keys {
        /// The terminal.
        terminal: Terminal,
        /// The keys, each written as text such as `ctrl+c`.
        keys: Vec<Key>,
    },
    /// Press the program's stop key.
    Interrupt {
        /// The terminal.
        terminal: Terminal,
    },
    /// Read the text of a terminal.
    Read {
        /// The terminal.
        terminal: Terminal,
        /// What part of the text to read; the default is whatever the backend reads without being told.
        #[serde(default)]
        scope: ReadScope,
    },
    /// Hold until the program ends, an activity is reached, a text is printed, or the time runs out.
    Wait {
        /// The terminal.
        terminal: Terminal,
        /// What to wait for; without one the wait is for the program's ending.
        #[serde(default)]
        spec: WaitSpec,
    },
    /// Change how the terminals of a window are arranged.
    Layout {
        /// The change.
        action: LayoutAction,
    },
    /// List the machines the backend reaches.
    MachineLs,
    /// Add a machine.
    MachineAdd {
        /// How to reach it; which fields count depends on the backend (see [`MachineAdd`]).
        add: MachineAdd,
    },
    /// Remove an added machine.
    MachineRm {
        /// The machine: its id or name as `machine_ls` shows it.
        machine: String,
    },
    /// Dial an added machine again now.
    MachineConnect {
        /// The machine, as for `MachineRm`.
        machine: String,
    },
    /// Give an added machine a new name.
    MachineRename {
        /// The machine: its id or name as `machine_ls` shows it.
        machine: String,
        /// Its new name. Addresses that use the old one stop working.
        name: String,
    },
    /// Run a program on a machine without a terminal and collect its output.
    Exec {
        /// The machine to run it on: its name or id as `machine_ls` shows it; the backend's own machine when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<String>,
        /// What to run, with its directory, variables, input and limit.
        job: ExecJob,
    },
    /// Read lines of a text file.
    FileRead {
        /// The machine that holds the file: its name or id as `machine_ls` shows it; the backend's own machine when
        /// absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<String>,
        /// The file and the lines.
        file: ReadFile,
    },
    /// Read a named document.
    DocGet {
        /// The machine that holds the document, as for `FileRead`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<String>,
        /// The document's name.
        name: String,
    },
    /// Write a named document, only if its version is still the one the caller read (compare and set).
    DocSet {
        /// The machine that holds the document, as for `FileRead`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<String>,
        /// The document's name.
        name: String,
        /// The version the caller read: 0 for a document that was never written. There is no default, so a write is
        /// never blind.
        version: u64,
        /// The new value: any JSON except `null` (a `null` would delete the document, which is not a command).
        value: Value,
    },
    /// Replace exact texts in a text file: each `old` must be in the file exactly once, and all the replacements are
    /// made or none. The path must be absolute, or `cwd` must say where it starts.
    FileEdit {
        /// The machine that holds the file, as for `FileRead`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<String>,
        /// The file and the replacements.
        edit: EditFile,
    },
    /// Write a whole file. Unless `file.replace` is set, a file that is already there is a conflict and nothing is
    /// written. The path must be absolute, or `file.cwd` must say where it starts. Missing folders on the way are
    /// made by the backend.
    FileWrite {
        /// The machine that will hold the file, as for `FileRead`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<String>,
        /// The path, where it starts, and whether a file may be replaced.
        file: WriteFile,
        /// The content as base64, at most 8 MiB of bytes.
        data_base64: String,
    },
    /// Put a file beside a terminal: it lands in a folder of its own on the terminal's machine, which goes away with
    /// the terminal, and nothing is typed into the terminal.
    Put {
        /// The terminal; the file goes to its machine.
        terminal: Terminal,
        /// The file's name, without a folder; a taken name gets a suffix.
        name: String,
        /// The content as base64, at most 8 MiB of bytes.
        data_base64: String,
    },
    /// How many rows the terminal's stored history takes at a width, and whether they can be read yet.
    HistoryInfo {
        /// The terminal.
        terminal: Terminal,
        /// The width the rows are counted at (the height only sets a page's default length).
        size: Size,
    },
    /// A page of rows of the terminal's stored history, at a width.
    History {
        /// The terminal.
        terminal: Terminal,
        /// The width the rows are cut at, and the height that sets the default page length.
        size: Size,
        /// Which rows, and at most how many.
        fetch: HistoryFetch,
    },
    /// The text between two places of the terminal's stored history, at a width.
    HistoryCopy {
        /// The terminal.
        terminal: Terminal,
        /// The width the places were counted at.
        cols: u16,
        /// From where to where.
        range: HistoryRange,
    },
    /// Search the terminal's stored history, newest match first.
    HistorySearch {
        /// The terminal.
        terminal: Terminal,
        /// What to look for and where to go on from.
        search: HistorySearch,
    },
    /// Read named arguments of the command that starts the terminal's program again (design D60).
    ResumeArgs {
        /// The terminal.
        terminal: Terminal,
        /// The arguments to look up, as the program writes them (`--session`).
        names: Vec<String>,
    },
}

/// The default of [`Command::Send::submit`].
fn yes() -> bool {
    true
}

impl Command {
    /// A `put` request for some bytes: the content is written as base64, as the JSON form wants it.
    ///
    /// # Parameters
    /// - `terminal`: the terminal whose machine gets the file.
    /// - `name`: the file's name, without a folder.
    /// - `bytes`: the content.
    ///
    /// # Returns
    /// The request. Nothing is checked here: the name and the size are checked when it is run.
    // TEST:commands_model[a_put_request_carries_its_bytes_as_base64]
    pub fn put(terminal: Terminal, name: impl Into<String>, bytes: &[u8]) -> Command {
        Command::Put {
            terminal,
            name: name.into(),
            data_base64: base64::encode(bytes),
        }
    }

    /// A `file_write` request for some bytes: the content is written as base64, as the JSON form wants it.
    ///
    /// # Parameters
    /// - `on`: the machine that will hold the file; `None` for the machine of the connection.
    /// - `file`: the path, where it starts, and whether a file may be replaced.
    /// - `bytes`: the content.
    ///
    /// # Returns
    /// The request. Nothing is checked here: the path and the size are checked when it is run.
    // TEST:commands_model[a_file_write_request_carries_its_bytes_as_base64]
    pub fn file_write(on: Option<String>, file: WriteFile, bytes: &[u8]) -> Command {
        Command::FileWrite {
            on,
            file,
            data_base64: base64::encode(bytes),
        }
    }

    /// How long a call of this command may wait for the backend, when that is longer than the usual step.
    ///
    /// A program may run for minutes and a machine may need a login, so the caller's usual short deadline would cut
    /// the call before the backend has answered; the call is not repeated, so cutting it loses the answer for good.
    ///
    /// # Returns
    /// The deadline the command needs, or `None` when the caller's own is enough.
    // TEST:commands_model[a_command_that_waits_longer_says_so]
    pub fn deadline(&self) -> Option<Duration> {
        match self {
            Command::Exec { job, .. } => Some(job.deadline()),
            Command::MachineAdd { .. } | Command::MachineConnect { .. } => {
                Some(MACHINE_DIAL_TIMEOUT)
            }
            // The backend may read its files, and a search window can be long.
            Command::HistoryInfo { .. }
            | Command::History { .. }
            | Command::HistoryCopy { .. }
            | Command::HistorySearch { .. } => Some(HISTORY_TIMEOUT),
            // A write of the file's content asks first when it must not replace, and then writes: each call gets
            // this wait, so the command may take twice as long in the worst case.
            Command::Put { .. } | Command::FileEdit { .. } | Command::FileWrite { .. } => {
                Some(FILE_WRITE_TIMEOUT)
            }
            _ => None,
        }
    }

    /// The name of the command.
    pub fn name(&self) -> CommandName {
        match self {
            Command::Ls => CommandName::Ls,
            Command::Get { .. } => CommandName::Get,
            Command::Run { .. } => CommandName::Run,
            Command::Kill { .. } => CommandName::Kill,
            Command::Rm { .. } => CommandName::Rm,
            Command::Label { .. } => CommandName::Label,
            Command::Keep { .. } => CommandName::Keep,
            Command::Send { .. } => CommandName::Send,
            Command::Keys { .. } => CommandName::Keys,
            Command::Interrupt { .. } => CommandName::Interrupt,
            Command::Read { .. } => CommandName::Read,
            Command::Wait { .. } => CommandName::Wait,
            Command::Layout { .. } => CommandName::Layout,
            Command::MachineLs => CommandName::MachineLs,
            Command::MachineAdd { .. } => CommandName::MachineAdd,
            Command::MachineRm { .. } => CommandName::MachineRm,
            Command::MachineConnect { .. } => CommandName::MachineConnect,
            Command::MachineRename { .. } => CommandName::MachineRename,
            Command::Exec { .. } => CommandName::Exec,
            Command::FileRead { .. } => CommandName::FileRead,
            Command::DocGet { .. } => CommandName::DocGet,
            Command::DocSet { .. } => CommandName::DocSet,
            Command::Put { .. } => CommandName::Put,
            Command::FileEdit { .. } => CommandName::FileEdit,
            Command::FileWrite { .. } => CommandName::FileWrite,
            Command::HistoryInfo { .. } => CommandName::HistoryInfo,
            Command::History { .. } => CommandName::History,
            Command::HistoryCopy { .. } => CommandName::HistoryCopy,
            Command::HistorySearch { .. } => CommandName::HistorySearch,
            Command::ResumeArgs { .. } => CommandName::ResumeArgs,
        }
    }
}

/// A terminal as `ls` and `get` show it: the address every other command accepts, and what is known of it.
// TEST:commands_model[a_terminal_entry_round_trips_through_json]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalEntry {
    /// The address, in JSON the [`Terminal`] value itself.
    pub address: Terminal,
    /// The address as text (`herdr:t7`, `rex:<session>/<block>`), for a command line and for people.
    pub text: String,
    /// What the backend reports about it.
    pub pane: Pane,
}

impl TerminalEntry {
    /// Copies a list of entries with every personal text replaced by a placeholder, so the output can be shared.
    ///
    /// The pane is redacted as [`crate::model::World::redacted`] does it. The address becomes a placeholder too, because
    /// a herdr-core address can carry the name of a machine; the same terminal gets the same placeholder in the
    /// address and in the pane, and the text form is made again from the redacted address. A redacted address names no
    /// real terminal, so it is for reading only.
    ///
    /// * `entries` - the entries to copy; one call numbers the placeholders across the whole list.
    ///
    /// Returns the redacted copies in the same order.
    // TEST:commands_model[redacting_terminal_entries_hides_the_addresses]
    pub fn redact_all(entries: &[TerminalEntry]) -> Vec<TerminalEntry> {
        let mut redactor = Redactor::default();
        entries
            .iter()
            .map(|entry| {
                let pane = redactor.pane(&entry.pane);
                let address = match &entry.address {
                    // The pane id was replaced as a whole value, so the address is that same id.
                    Terminal::Herdr(_) => Terminal::Herdr(pane.id.clone()),
                    Terminal::Rex { session, block } => Terminal::Rex {
                        session: redactor.id("session", session.clone()),
                        block: redactor.id("block", format!("{session}/{block}")),
                    },
                };
                TerminalEntry::new(address, pane)
            })
            .collect()
    }

    /// Makes an entry; the text form is derived from the address.
    ///
    /// * `address` - the terminal's address.
    /// * `pane` - what the world says about it.
    pub fn new(address: Terminal, pane: Pane) -> TerminalEntry {
        TerminalEntry {
            text: address.to_string(),
            address,
            pane,
        }
    }
}

/// One answer. The variant's snake-case name is the `command` field and its content the `result` field.
// TEST:commands_model[every_command_round_trips_through_json]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", content = "result", rename_all = "snake_case")]
#[non_exhaustive]
// One answer is made per command and then read once, so the size of the largest variant costs nothing worth a box
// in the public API.
#[allow(clippy::large_enum_variant)]
pub enum Reply {
    /// The terminals.
    Ls(Vec<TerminalEntry>),
    /// One terminal.
    Get(TerminalEntry),
    /// The terminal that was started.
    Run(Terminal),
    /// The program was ended.
    Kill,
    /// What was left of the terminal is gone.
    Rm,
    /// The labels are set.
    Label,
    /// The setting is changed.
    Keep,
    /// The text was delivered.
    Send,
    /// The keys were pressed.
    Keys,
    /// The stop key was pressed.
    Interrupt,
    /// The text of a terminal.
    Read(ReadOutput),
    /// How a wait ended.
    Wait(WaitOutcome),
    /// What a change of the arrangement did.
    Layout(LayoutResult),
    /// The machines.
    MachineLs(Vec<MachineEntry>),
    /// The machine as the backend saved it.
    MachineAdd(MachineEntry),
    /// The machine was removed.
    MachineRm,
    /// The machine as it is after the attempt to connect it.
    MachineConnect(MachineEntry),
    /// The machine under its new name.
    MachineRename(MachineEntry),
    /// What the program left behind (also when it failed: the program's own failure is a result, not an error).
    Exec(ExecOutcome),
    /// The lines of a file.
    FileRead(FileText),
    /// The document and its version.
    DocGet(Document),
    /// The document as it is after the write: the new version and the value that was written.
    DocSet(Document),
    /// Where the file landed on the terminal's machine, and how many bytes it holds.
    Put(FileSaved),
    /// A text file was edited: where it is and how large it is now.
    FileEdit(FileSaved),
    /// A file was written: where it is and how large it is.
    FileWrite(FileSaved),
    /// The counts of the stored history at a width.
    HistoryInfo(HistoryMetrics),
    /// A page of rows of the stored history.
    History(HistoryPage),
    /// The text of a selection of the stored history.
    HistoryCopy(HistoryCopied),
    /// The matches of a search of the stored history, and where to go on from.
    HistorySearch(HistorySearchPage),
    /// The named arguments of a terminal's resume command.
    ResumeArgs {
        /// The program, its folder and the values found; `None` while the terminal has no such command.
        resume: Option<ResumeArgs>,
    },
}

impl Reply {
    /// The name of the command this answers.
    pub fn name(&self) -> CommandName {
        match self {
            Reply::Ls(_) => CommandName::Ls,
            Reply::Get(_) => CommandName::Get,
            Reply::Run(_) => CommandName::Run,
            Reply::Kill => CommandName::Kill,
            Reply::Rm => CommandName::Rm,
            Reply::Label => CommandName::Label,
            Reply::Keep => CommandName::Keep,
            Reply::Send => CommandName::Send,
            Reply::Keys => CommandName::Keys,
            Reply::Interrupt => CommandName::Interrupt,
            Reply::Read(_) => CommandName::Read,
            Reply::Wait(_) => CommandName::Wait,
            Reply::Layout(_) => CommandName::Layout,
            Reply::MachineLs(_) => CommandName::MachineLs,
            Reply::MachineAdd(_) => CommandName::MachineAdd,
            Reply::MachineRm => CommandName::MachineRm,
            Reply::MachineConnect(_) => CommandName::MachineConnect,
            Reply::MachineRename(_) => CommandName::MachineRename,
            Reply::Exec(_) => CommandName::Exec,
            Reply::FileRead(_) => CommandName::FileRead,
            Reply::DocGet(_) => CommandName::DocGet,
            Reply::DocSet(_) => CommandName::DocSet,
            Reply::Put(_) => CommandName::Put,
            Reply::FileEdit(_) => CommandName::FileEdit,
            Reply::FileWrite(_) => CommandName::FileWrite,
            Reply::HistoryInfo(_) => CommandName::HistoryInfo,
            Reply::History(_) => CommandName::History,
            Reply::HistoryCopy(_) => CommandName::HistoryCopy,
            Reply::HistorySearch(_) => CommandName::HistorySearch,
            Reply::ResumeArgs { .. } => CommandName::ResumeArgs,
        }
    }
}

/// Which backend answered, so a script can tell results apart and a benchmark can compare them.
// TEST:commands_model[an_envelope_round_trips_and_names_its_backend]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendRef {
    /// The backend kind.
    pub kind: BackendKind,
    /// The backend's own version text, when it was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// How the connection was reached (`unix-socket`, `ssh-forward`, or `none` for a built-in stub).
    pub transport: String,
    /// The name of the saved connection, when the choice came from one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
}

/// What a command prints: one line of JSON with the backend, the command and either the result or the error.
///
/// In JSON: `{"schema":"dogr-shell.cmd/1","backend":{...},"command":"ls","ok":true,"result":[...]}`, or with
/// `"ok":false` and an `"error"` object (the library's own [`Error`]) in place of `result`. A command with nothing
/// to return has no `result`.
// TEST:commands_model[an_envelope_round_trips_and_names_its_backend, a_failed_envelope_carries_the_error]
#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    /// Which backend answered.
    pub backend: BackendRef,
    /// The command that was run, also when it failed.
    pub command: CommandName,
    /// The answer or the failure.
    pub outcome: Result<Reply, Error>,
}

impl Envelope {
    /// Makes an envelope.
    ///
    /// * `backend` - which backend answered.
    /// * `command` - the command that was run.
    /// * `outcome` - what came back.
    pub fn new(
        backend: BackendRef,
        command: CommandName,
        outcome: Result<Reply, Error>,
    ) -> Envelope {
        Envelope {
            backend,
            command,
            outcome,
        }
    }

    /// Tells whether the command succeeded.
    pub fn ok(&self) -> bool {
        self.outcome.is_ok()
    }
}

impl Serialize for Envelope {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("schema", ENVELOPE_SCHEMA)?;
        map.serialize_entry("backend", &self.backend)?;
        map.serialize_entry("command", &self.command)?;
        map.serialize_entry("ok", &self.ok())?;
        match &self.outcome {
            Ok(reply) => {
                // The reply is adjacently tagged, so its own `result` (when it has one) is the envelope's.
                let value = serde_json::to_value(reply).map_err(serde::ser::Error::custom)?;
                if let Some(result) = value.get("result") {
                    map.serialize_entry("result", result)?;
                }
            }
            Err(error) => map.serialize_entry("error", error)?,
        }
        map.end()
    }
}

/// The fields of an envelope as they sit in the JSON, before the answer is rebuilt.
#[derive(Deserialize)]
struct EnvelopeWire {
    schema: String,
    backend: BackendRef,
    command: CommandName,
    ok: bool,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<Error>,
}

impl<'de> Deserialize<'de> for Envelope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Envelope, D::Error> {
        let wire = EnvelopeWire::deserialize(deserializer)?;
        if wire.schema != ENVELOPE_SCHEMA {
            return Err(D::Error::custom(format!(
                "unknown envelope schema {:?}",
                wire.schema
            )));
        }
        let outcome = match (wire.ok, wire.error) {
            (false, Some(error)) => Err(error),
            (false, None) => return Err(D::Error::custom("a failed envelope has no error")),
            (true, _) => {
                // Put the tag and the content back together and let `Reply` read them.
                let mut value = json!({ "command": wire.command });
                if let Some(result) = wire.result {
                    value["result"] = result;
                }
                Ok(serde_json::from_value::<Reply>(value).map_err(D::Error::custom)?)
            }
        };
        Ok(Envelope {
            backend: wire.backend,
            command: wire.command,
            outcome,
        })
    }
}

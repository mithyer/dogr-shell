//! The terminal commands, the same for herdr-core and Rex (design D30, section 11.1).
//!
//! One typed method per command lives on the [`Terminals`] trait; a [`Command`] value is only the same request
//! written as data, so the `dgrs` tool can parse a command line into one and print the [`Envelope`] that comes back.
//! [`Terminals::execute`] is the one place that turns a request into a method call, and its `match` has no wildcard:
//! a new command is a compile error until every step of it is handled.
//!
//! What a command means is fixed here, and a backend that cannot give that meaning answers `Unsupported`
//! (and [`Terminals::supports`] says so beforehand) instead of doing something a little different.

mod check;
mod command;
mod exec;
mod file;
mod history;
mod key;
mod layout;
mod machine;
mod read;
mod wait;

use crate::access::FolderAccess;
use crate::cancel::CallOptions;
use crate::error::{Error, ErrorKind};
use crate::history::{
    HistoryFetch, HistoryMetrics, HistoryPage, HistoryRange, HistorySearch, HistorySearchPage,
};
use crate::live::{DEFAULT_CALL, Live, StartOptions, Terminal};
use crate::model::{BackendInfo, Size, World};
use crate::resume::ResumeArgs;
use crate::services::{Document, EditFile, FileText, ReadFile, WriteFile};
use crate::watch::{WatchState, WorldWatch};
use serde_json::Value;

pub use command::{
    BackendRef, Command, CommandName, ENVELOPE_SCHEMA, Envelope, Reply, TerminalEntry,
};
pub use exec::{ExecJob, ExecOutcome};
pub use file::FileSaved;
pub use history::HistoryCopied;
// The rules that need no backend: the adapters and the `dgrs` tool apply these same functions (see the module).
pub use check::{
    address_text_is_usable, check_document_value, check_old_texts, check_put_name, check_read_path,
    needs_a_start,
};
pub use key::{Key, KeyCode};
pub use layout::{LayoutAction, LayoutPlacement, LayoutResult, LayoutSide};
pub use machine::{MachineAdd, MachineEntry, find as find_machine};
pub use read::{ReadKind, ReadOutput, ReadScope};
pub use wait::{DEFAULT_WAIT_MS, WaitOutcome, WaitReason, WaitSpec};

/// Reads the first world of a watch, for a command that only needs one look.
///
/// # Parameters
/// - `watch`: a watch that was just started.
/// - `call`: the deadline (the library default when it has none) and the cancellation.
///
/// # Errors
/// `Cancelled` when the call was cancelled, the watch's own error when it has ended, otherwise `Timeout`.
pub(crate) fn first_world(watch: &dyn WorldWatch, call: &CallOptions) -> Result<World, Error> {
    if call.cancelled() {
        return Err(Error::new(ErrorKind::Cancelled, "the call was cancelled"));
    }
    let wait = call.timeout.unwrap_or(DEFAULT_CALL);
    if let Some(world) = watch.wait_newer(None, wait) {
        return Ok(world);
    }
    match watch.state() {
        WatchState::Ended(error) => Err(error),
        WatchState::Live => Err(Error::new(
            ErrorKind::Timeout,
            "the backend sent no world in time",
        )),
    }
}

/// An error for a terminal that belongs to the other backend.
///
/// * `what` - the name of the backend whose terminals the caller handles, such as "herdr-core".
pub(crate) fn foreign(what: &str) -> Error {
    Error::new(ErrorKind::Unsupported, format!("not a {what} terminal"))
}

/// What a command line or a program can do with the terminals of a backend.
///
/// The methods that change something take [`CallOptions`] and mark them as changing themselves, so a lost reply is
/// `OutcomeUnknown` and never a retry. A method that is not supported answers `Unsupported` without sending
/// anything; [`Terminals::supports`] tells it beforehand.
// TEST:commands_herdr[every_command_is_answered_by_the_fake_core]
// TEST:commands_rex[every_command_is_answered_by_a_fake_rex]
pub trait Terminals: Live {
    /// What the backend is, as read during the handshake: the kind, its version and its protocol line. The command
    /// line puts it in every envelope, so a script can tell which backend answered.
    fn info(&self) -> BackendInfo;

    /// Tells whether the backend can do a command at all (without looking at its arguments).
    ///
    /// * `command` - the command.
    fn supports(&self, command: CommandName) -> bool;

    /// Reads the text form of a terminal's address that [`Terminal`]'s `Display` writes, or the backend's own bare
    /// form (`t7` for herdr-core, `<session id>/<block id>` for Rex).
    ///
    /// * `text` - the address as typed.
    ///
    /// # Errors
    /// `Protocol` with `InvalidInput` when the text is not an address of this backend (also an address that carries
    /// the other backend's prefix).
    fn terminal(&self, text: &str) -> Result<Terminal, Error>;

    /// Lists the terminals the backend has, in world order.
    ///
    /// # Parameters
    /// - `call`: deadline and cancellation.
    ///
    /// # Errors
    /// `Transport`, `Timeout`, `Closed` from reading the world once.
    fn list(&self, call: CallOptions) -> Result<Vec<TerminalEntry>, Error>;

    /// Shows one terminal.
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `call`: deadline and cancellation.
    ///
    /// # Errors
    /// `NotFound` when the world has no such terminal, plus the errors of [`Terminals::list`].
    fn get(&self, terminal: &Terminal, call: CallOptions) -> Result<TerminalEntry, Error> {
        self.list(call)?
            .into_iter()
            .find(|entry| &entry.address == terminal)
            .ok_or_else(|| Error::new(ErrorKind::NotFound, format!("no terminal {terminal}")))
    }

    /// Starts a terminal that nobody is attached to yet.
    ///
    /// # Parameters
    /// - `options`: what to start; see [`StartOptions`].
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The new terminal.
    ///
    /// # Errors
    /// The errors of [`Live::start`].
    fn run(&self, options: &StartOptions, call: CallOptions) -> Result<Terminal, Error> {
        self.start(options, call.mutating())
    }

    /// Ends a terminal's program. The terminal stays in the list until [`Terminals::rm`] on herdr-core, and a Rex
    /// block is closed and gone.
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `call`: deadline and cancellation.
    ///
    /// # Errors
    /// `NotFound`, `Unsupported` for a terminal of the other backend, `Transport`, `Timeout`, `OutcomeUnknown`.
    fn kill(&self, terminal: &Terminal, call: CallOptions) -> Result<(), Error>;

    /// Removes what is left of a terminal whose program has ended.
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `call`: deadline and cancellation.
    ///
    /// # Errors
    /// `Conflict` when the terminal still runs (herdr-core) or its Rex session still holds terminals, `NotFound`,
    /// `Unsupported`, `Transport`, `Timeout`, `OutcomeUnknown`.
    fn rm(&self, terminal: &Terminal, call: CallOptions) -> Result<(), Error>;

    /// Sets labels; a pair with an empty value removes that label.
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `labels`: at least one pair.
    /// - `call`: deadline and cancellation.
    ///
    /// # Errors
    /// `Protocol` with `InvalidInput` for an empty list, `Unsupported` where the backend has no labels (Rex),
    /// `NotFound`, `Transport`, `Timeout`, `OutcomeUnknown`.
    fn label(
        &self,
        terminal: &Terminal,
        labels: &[(String, String)],
        call: CallOptions,
    ) -> Result<(), Error>;

    /// Chooses whether a lost program is replaced by a shell in place instead of ending the terminal.
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `keep`: true to keep it alive.
    /// - `call`: deadline and cancellation.
    ///
    /// # Errors
    /// `Unsupported` where the backend has no such setting (Rex), `NotFound`, `Transport`, `Timeout`,
    /// `OutcomeUnknown`.
    fn keep(&self, terminal: &Terminal, keep: bool, call: CallOptions) -> Result<(), Error>;

    /// Pastes text into a terminal and, with `submit`, presses Enter after it.
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `text`: the text, pasted as one piece (not typed key by key).
    /// - `submit`: press Enter after the text. herdr-core only knows "paste, then Enter", so `false` is
    ///   `Unsupported` there; use [`Terminals::keys`] for single keys.
    /// - `call`: deadline and cancellation.
    ///
    /// # Errors
    /// `Unsupported`, `Conflict` (herdr-core refuses a program that waits on a dialog), `NotFound`, `Transport`,
    /// `Timeout`, `OutcomeUnknown`.
    fn send(
        &self,
        terminal: &Terminal,
        text: &str,
        submit: bool,
        call: CallOptions,
    ) -> Result<(), Error>;

    /// Presses keys, in order, as a keyboard would.
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `keys`: at least one key.
    /// - `call`: deadline and cancellation.
    ///
    /// # Errors
    /// `Protocol` with `InvalidInput` for an empty list, `NotFound`, `Unsupported`, `Transport`, `Timeout`,
    /// `OutcomeUnknown` (some of the keys may have arrived).
    fn keys(&self, terminal: &Terminal, keys: &[Key], call: CallOptions) -> Result<(), Error>;

    /// Presses the program's stop key. herdr-core picks the key (Esc for a program that reports its status, else
    /// Ctrl+C) and looks at the effect; Rex has no such call, so there `keys` with `ctrl+c` does it.
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `call`: deadline and cancellation.
    ///
    /// # Errors
    /// `Unsupported` where the backend has no such call (Rex), `NotFound`, `Transport`, `Timeout`,
    /// `OutcomeUnknown`.
    fn interrupt(&self, terminal: &Terminal, call: CallOptions) -> Result<(), Error>;

    /// Reads the text of a terminal, the screen and, as the backend allows, its history.
    ///
    /// The backends give different amounts and this call does not hide it (design D32 (1)): herdr-core reads the
    /// screen and a number of history lines above it, Rex gives the whole scrollback. A scope the backend cannot
    /// honor is `Unsupported` and nothing is read.
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `scope`: what to read; [`ReadScope::Default`] is the backend's own default.
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The text and what was really read.
    ///
    /// # Errors
    /// `Unsupported` for a scope the backend cannot give or a terminal of the other backend, `NotFound`,
    /// `Transport`, `Timeout`, `LimitExceeded` (Rex: the text is larger than the library accepts).
    fn read(
        &self,
        terminal: &Terminal,
        scope: ReadScope,
        call: CallOptions,
    ) -> Result<ReadOutput, Error>;

    /// Holds until a terminal's program ends, reaches an activity, prints a text, or the time runs out.
    ///
    /// The ending of the program always counts. The backends know different things about it and the answer says so
    /// (design D32 (2)): herdr-core reports the exit code or the signal, Rex only that the terminal went away.
    /// The call blocks for up to `spec.timeout_ms`; the deadline of `call` only bounds each request inside it.
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `spec`: what to wait for and for how long.
    /// - `call`: cancellation and the deadline of one request.
    ///
    /// # Returns
    /// Why the wait ended. A time limit is an answer, [`WaitReason::Timeout`], and not an error.
    ///
    /// # Errors
    /// `Unsupported` for a terminal of the other backend or a backend without the call, `NotFound` when the terminal
    /// does not exist when the wait starts, `Protocol` for a state that cannot be waited for, `Transport`,
    /// `Timeout` (a request inside the wait got no answer).
    fn wait(
        &self,
        terminal: &Terminal,
        spec: &WaitSpec,
        call: CallOptions,
    ) -> Result<WaitOutcome, Error>;

    /// Changes how the terminals of a window are arranged (design D33).
    ///
    /// A backend whose layout is not the server's to edit does not have this call; the provided method answers
    /// `Unsupported` for it, and [`Terminals::supports`] says so beforehand.
    ///
    /// # Parameters
    /// - `action`: the change. Every terminal it names must be in the same session.
    /// - `call`: deadline and cancellation; the call changes the server's layout, so it is never replayed.
    ///
    /// # Returns
    /// What the change did; a split and a new window return the terminal they started.
    ///
    /// # Errors
    /// `Unsupported` for a backend without the call or a terminal of the other backend, `Protocol` with
    /// `ActionRequired::InvalidInput` for input the caller must change (a share outside 0 to 1, the same terminal
    /// twice, terminals of two sessions), `NotFound`, `Conflict` when the window holds as many terminals as the
    /// server allows, `Transport`, `Timeout`, `OutcomeUnknown` (the change may have happened).
    // TEST:commands_rex[layout_changes_are_made_and_checked]
    fn layout(&self, action: &LayoutAction, call: CallOptions) -> Result<LayoutResult, Error> {
        let _ = (action, call);
        Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "the {} backend does not edit layouts through commands",
                self.kind().as_str()
            ),
        ))
    }

    /// Lists the machines the backend reaches: its own host first, then the ones added to it. Only what the call
    /// knows; the terminals of a machine are in [`Terminals::list`].
    ///
    /// # Parameters
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The machines, each with the `id` and `name` that `--on` takes.
    ///
    /// # Errors
    /// `Unsupported` for a backend with no machine list, `Transport`, `Timeout`, `Closed`.
    // TEST:commands_herdr[machines_files_and_documents_are_read]
    fn machines(&self, call: CallOptions) -> Result<Vec<MachineEntry>, Error> {
        let _ = call;
        Err(self.unsupported("a machine list"))
    }

    /// Adds a machine to the backend (design D36). It can take a while on herdr-core, which connects to the machine
    /// before it answers.
    ///
    /// # Parameters
    /// - `add`: how to reach the machine; each backend takes its own fields and refuses the others before it sends
    ///   anything (see [`MachineAdd`]).
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The machine as the backend saved it.
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` for a request that names no way, two ways, an empty text or a
    /// field the backend does not have; `Conflict` with `NameTaken` or `AlreadyAdded`; `Transport` or `Unsupported`
    /// with an action a person may fix (herdr-core: a login, a host key, a missing program on the machine);
    /// `OutcomeUnknown` when the answer was lost.
    // TEST:commands_herdr[a_machine_is_added_connected_and_removed]
    // TEST:commands_rex[a_host_is_added_and_removed]
    fn machine_add(&self, add: &MachineAdd, call: CallOptions) -> Result<MachineEntry, Error> {
        let _ = (add, call);
        Err(self.unsupported("way to add a machine"))
    }

    /// Removes an added machine. Its terminals there keep running; only this backend forgets the machine.
    ///
    /// # Parameters
    /// - `machine`: the machine's id or name as [`Terminals::machines`] shows it (an id wins over a name).
    /// - `call`: deadline and cancellation.
    ///
    /// # Errors
    /// `Protocol` with `InvalidInput` for an empty text; `NotFound` when no machine has that id or name;
    /// `Unsupported` for the backend's own machine, which is not an added one.
    // TEST:commands_herdr[a_machine_is_added_connected_and_removed]
    // TEST:commands_rex[a_host_is_added_and_removed]
    fn machine_rm(&self, machine: &str, call: CallOptions) -> Result<(), Error> {
        let _ = (machine, call);
        Err(self.unsupported("way to remove a machine"))
    }

    /// Dials an added machine again now (after a login, or a network that came back) and waits for the answer.
    ///
    /// # Parameters
    /// - `machine`: the machine, as for [`Terminals::machine_rm`].
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The machine with its link state after the attempt.
    ///
    /// # Errors
    /// As [`Terminals::machine_rm`]; `Unsupported` on a backend where the client dials by itself (Rex).
    // TEST:commands_herdr[a_machine_is_added_connected_and_removed]
    fn machine_connect(&self, machine: &str, call: CallOptions) -> Result<MachineEntry, Error> {
        let _ = (machine, call);
        Err(self.unsupported("way to connect a machine"))
    }

    /// Gives an added machine a new name (design D37). Only this backend's name for the machine changes, and an
    /// address that uses the old name (`machine/t7` on herdr-core) stops working.
    ///
    /// # Parameters
    /// - `machine`: the machine's id or name as [`Terminals::machines`] shows it (an id wins over a name).
    /// - `name`: the new name; not empty (Rex: at most 64 characters).
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The machine under its new name. Its id is the one it had when the backend keeps ids apart from names.
    ///
    /// # Errors
    /// As [`Terminals::machine_rm`]; `Protocol` with `InvalidInput` for an empty or too long name; `Conflict` with
    /// `NameTaken` for a name another machine has (Rex compares without case, and the machine's own name in other
    /// letters is allowed); `Unsupported` for a Rex host that the configuration file declares.
    // TEST:commands_herdr[a_machine_is_renamed]
    // TEST:commands_rex[a_host_is_renamed]
    fn machine_rename(
        &self,
        machine: &str,
        name: &str,
        call: CallOptions,
    ) -> Result<MachineEntry, Error> {
        let _ = (machine, name, call);
        Err(self.unsupported("way to rename a machine"))
    }

    /// Runs a program on a machine without a terminal and collects its output.
    ///
    /// The call changes things (a program may do anything), so a lost answer is `OutcomeUnknown` and the program is
    /// never run twice. A program that ends with a failing exit code, a signal or the time limit is an answer, not an
    /// error: read [`ExecOutcome::success`].
    ///
    /// # Parameters
    /// - `on`: the machine's name or id as [`Terminals::machines`] shows it; the backend's own host when `None`.
    /// - `job`: what to run.
    /// - `call`: deadline and cancellation; [`Command::deadline`] says how long this job needs.
    ///
    /// # Returns
    /// What the program left behind.
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` for a job that is not usable (nothing is sent); `NotFound` for a
    /// machine that is not there; `Unsupported`; `Transport`, `Timeout`, `OutcomeUnknown`.
    // TEST:commands_herdr[a_program_is_run_on_a_machine]
    fn exec(
        &self,
        on: Option<&str>,
        job: &ExecJob,
        call: CallOptions,
    ) -> Result<ExecOutcome, Error> {
        let _ = (on, job, call);
        Err(self.unsupported("way to run a program on a machine"))
    }

    /// Reads lines of a text file on a machine.
    ///
    /// # Parameters
    /// - `on`: the machine's name or id as [`Terminals::machines`] shows it; the backend's own host when `None`.
    /// - `file`: the file and the lines.
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The lines and where they sit in the file.
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` for an empty `on`, an empty path, an offset of 0 or a file that is
    /// not text; `NotFound` for a file or a machine that is not there; `Unsupported`; `Transport`, `Timeout`.
    // TEST:commands_herdr[machines_files_and_documents_are_read]
    fn read_file(
        &self,
        on: Option<&str>,
        file: &ReadFile,
        call: CallOptions,
    ) -> Result<FileText, Error> {
        let _ = (on, file, call);
        Err(self.unsupported("file reads"))
    }

    /// Reads a named document of a machine: a small JSON value that clients keep there, with its version.
    ///
    /// # Parameters
    /// - `on`: the machine, as for [`Terminals::read_file`].
    /// - `name`: the document's name.
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The document; version 0 and a `null` value when it was never written.
    ///
    /// # Errors
    /// As [`Terminals::read_file`], without the file errors.
    // TEST:commands_herdr[machines_files_and_documents_are_read]
    fn document(&self, on: Option<&str>, name: &str, call: CallOptions) -> Result<Document, Error> {
        let _ = (on, name, call);
        Err(self.unsupported("documents"))
    }

    /// Writes a named document of a machine, only if nobody wrote it since the caller read it.
    ///
    /// # Parameters
    /// - `on`: the machine, as for [`Terminals::read_file`].
    /// - `name`: the document's name.
    /// - `version`: the version the caller read; 0 for a document that was never written.
    /// - `value`: the new value; `null` is refused here, because it would delete the document.
    /// - `call`: deadline and cancellation; the call changes something.
    ///
    /// # Returns
    /// The document as it is now.
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` for an empty `on` or a `null` value (nothing is sent);
    /// `Conflict` when the version is not the current one (read again and retry); `NotFound` for a machine that is
    /// not there; `Unsupported`; `Transport`, `Timeout`, `OutcomeUnknown`.
    // TEST:commands_herdr[a_document_is_written_only_with_its_version]
    fn document_set(
        &self,
        on: Option<&str>,
        name: &str,
        version: u64,
        value: &Value,
        call: CallOptions,
    ) -> Result<Document, Error> {
        let _ = (on, name, version, value, call);
        Err(self.unsupported("documents"))
    }

    /// Replaces exact texts in a text file of a machine, all of them or none.
    ///
    /// # Parameters
    /// - `on`: the machine, as for [`Terminals::read_file`].
    /// - `edit`: the file and the replacements; the path must be absolute, or `edit.cwd` must say where it starts.
    /// - `call`: deadline and cancellation; the call changes something.
    ///
    /// # Returns
    /// The file's absolute path and its new size.
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` for an empty `on`, a relative path without `cwd`, no
    /// replacement, an empty `old`, a file that is not a regular file or not text (nothing is sent for the first
    /// four); `LimitExceeded` for replacements too large for one call; `Conflict` when an `old` is not found, is found
    /// more than once or overlaps another (the file is as it was); `NotFound`; `Unsupported`; `Transport`, `Timeout`,
    /// `OutcomeUnknown`.
    // TEST:commands_herdr[a_file_is_edited_by_exact_text]
    fn edit_file(
        &self,
        on: Option<&str>,
        edit: &EditFile,
        call: CallOptions,
    ) -> Result<FileSaved, Error> {
        let _ = (on, edit, call);
        Err(self.unsupported("file edits"))
    }

    /// Writes a whole file on a machine. By default it only makes a file that is not there: one that is there is a
    /// conflict and nothing is written, unless `file.replace` is set.
    ///
    /// Create-only is a check made before the write, not a lock: a program that makes the same file in between has
    /// its file replaced.
    ///
    /// # Parameters
    /// - `on`: the machine, as for [`Terminals::read_file`].
    /// - `file`: the path (absolute, or from `file.cwd`) and whether a file may be replaced.
    /// - `bytes`: the content, at most 8 MiB.
    /// - `call`: deadline and cancellation; the call changes something.
    ///
    /// # Returns
    /// The file's absolute path and its size in bytes.
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` for an empty `on` or path, or a relative path without `cwd`
    /// (nothing is sent); `LimitExceeded` for content over the limit (nothing is sent); `Conflict` with
    /// `ActionRequired::FileExists` when something is at the path and `replace` is off (nothing is written);
    /// `NotFound` for a machine that is not there; `Unsupported`; `Transport`, `Timeout`, `OutcomeUnknown`.
    // TEST:commands_herdr[a_file_is_written_when_it_is_not_there]
    fn write_file(
        &self,
        on: Option<&str>,
        file: &WriteFile,
        bytes: &[u8],
        call: CallOptions,
    ) -> Result<FileSaved, Error> {
        let _ = (on, file, bytes, call);
        Err(self.unsupported("file writes"))
    }

    /// Puts a file beside a terminal, on the terminal's own machine, for its program to read; nothing is typed.
    ///
    /// The file lands in a folder of its own that the backend removes with the terminal, and a taken name gets a
    /// suffix, so the returned path is the one to use.
    ///
    /// # Parameters
    /// - `terminal`: the terminal; the file goes to its machine.
    /// - `name`: the file's name, without a folder.
    /// - `bytes`: the content, at most 8 MiB.
    /// - `call`: deadline and cancellation; the call changes something.
    ///
    /// # Returns
    /// The path as the terminal's machine sees it, and the number of bytes.
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` for an empty name or a name with a folder (nothing is sent);
    /// `LimitExceeded` for content over the limit (nothing is sent); `NotFound` for a terminal that is not there;
    /// `Unsupported` for a backend or a terminal of the other kind; `Transport`, `Timeout`, `OutcomeUnknown`.
    // TEST:commands_herdr[a_file_is_put_beside_a_terminal]
    fn put(
        &self,
        terminal: &Terminal,
        name: &str,
        bytes: &[u8],
        call: CallOptions,
    ) -> Result<FileSaved, Error> {
        let _ = (terminal, name, bytes, call);
        Err(self.unsupported("file puts"))
    }

    /// Counts what a terminal's stored history holds at a width (dogr-backend only, design D58).
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `size`: the width the rows are counted at; the height only sets a page's default length.
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The counts and what was observed ([`crate::history::HistoryState`]); a width that is still being counted says
    /// `Building` and is asked again after [`crate::history::BUILDING_RETRY`].
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` for a width of 0 (nothing is sent); `NotFound`; `Unsupported`
    /// for a backend or a terminal without stored history; `Transport`, `Timeout`.
    // TEST:commands_herdr[the_history_commands_reach_the_backend_and_are_refused_by_a_core_without_them]
    fn history_info(
        &self,
        terminal: &Terminal,
        size: Size,
        call: CallOptions,
    ) -> Result<HistoryMetrics, Error> {
        let _ = (terminal, size, call);
        Err(self.unsupported("paged terminal history"))
    }

    /// Reads a page of rows of a terminal's stored history, cut at a width (dogr-backend only, design D58).
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `size`: the width the rows are cut at, and the height that sets the default page length.
    /// - `fetch`: which rows, and at most how many.
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The rows with the styles and links their runs point into, and the places to ask for the rows around them.
    ///
    /// # Errors
    /// As [`Terminals::history_info`]; `Unsupported` also for a row number while the width is still being counted.
    // TEST:commands_herdr[the_history_commands_reach_the_backend_and_are_refused_by_a_core_without_them]
    fn history(
        &self,
        terminal: &Terminal,
        size: Size,
        fetch: &HistoryFetch,
        call: CallOptions,
    ) -> Result<HistoryPage, Error> {
        let _ = (terminal, size, fetch, call);
        Err(self.unsupported("paged terminal history"))
    }

    /// Copies the text between two places of a terminal's stored history (dogr-backend only, design D58).
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `cols`: the width the places were counted at.
    /// - `range`: from where to where.
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The text, without escape sequences.
    ///
    /// # Errors
    /// As [`Terminals::history_info`].
    // TEST:commands_herdr[the_history_commands_reach_the_backend_and_are_refused_by_a_core_without_them]
    fn history_copy(
        &self,
        terminal: &Terminal,
        cols: u16,
        range: &HistoryRange,
        call: CallOptions,
    ) -> Result<String, Error> {
        let _ = (terminal, cols, range, call);
        Err(self.unsupported("paged terminal history"))
    }

    /// Searches a terminal's stored history, newest match first, in a window of lines (dogr-backend only, design D58).
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `search`: the text, the place to go on from and the limits.
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The matches of one window; `done` is false while older lines are left, and `next_before` is the cursor to ask
    /// for them with.
    ///
    /// # Errors
    /// As [`Terminals::history_info`]; `Unsupported` also for a backend that keeps no searchable history.
    // TEST:commands_herdr[the_history_commands_reach_the_backend_and_are_refused_by_a_core_without_them]
    fn history_search(
        &self,
        terminal: &Terminal,
        search: &HistorySearch,
        call: CallOptions,
    ) -> Result<HistorySearchPage, Error> {
        let _ = (terminal, search, call);
        Err(self.unsupported("searchable terminal history"))
    }

    /// Reads what the backend says about the questions its operating system asks before it may open a protected
    /// folder (a dogr-backend that runs from its app on a Mac, design D59).
    ///
    /// This is not a terminal command and has no [`Command`] form: a program that watches a backend (the desktop)
    /// asks it from time to time, and a script has no use for it. [`Terminals::info`] tells beforehand whether the
    /// backend can answer ([`crate::Capability::FolderAccess`]), so a caller that polls skips the backends that never
    /// will.
    ///
    /// # Parameters
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// `Some` with the questions on the screen now and whether Full Disk Access is on; `None` when the backend leaves
    /// the report out at this moment.
    ///
    /// # Errors
    /// `Unsupported` without the capability (nothing is sent); a protocol error for an answer that does not fit;
    /// `Cancelled`, `Timeout`, `Transport` and `Closed` as for every call.
    // TEST:access_wire[a_core_that_reports_the_questions_is_asked_and_the_answer_is_read, a_core_that_does_not_announce_the_report_is_not_asked]
    fn folder_access(&self, call: CallOptions) -> Result<Option<FolderAccess>, Error> {
        let _ = call;
        Err(self.unsupported("report of the folder questions"))
    }

    /// Reads named arguments of the command that starts a terminal's program again (dogr-backend from 0.1.23-d5 on,
    /// design D60): with `--session`, which session of a coding agent the terminal shows.
    ///
    /// Its [`Command`] form is [`Command::ResumeArgs`] (design D61). The values mean something only to a viewer that
    /// knows the program. [`Terminals::info`] tells beforehand whether the backend can answer
    /// ([`crate::Capability::ResumeArgs`]).
    ///
    /// # Parameters
    /// - `terminal`: the terminal.
    /// - `names`: the arguments to look up, as the program writes them (`--session`).
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// `Some` with the program, its folder and the values found; `None` while no program in the terminal has such a
    /// command.
    ///
    /// # Errors
    /// `Unsupported` without the capability (nothing is sent); a protocol error for an answer that does not fit;
    /// `NotFound` for a terminal that is gone; `Cancelled`, `Timeout`, `Transport` and `Closed` as for every call.
    // TEST:resume_wire[the_named_arguments_of_a_terminal_are_read, a_core_without_the_method_is_not_asked]
    fn resume_args(
        &self,
        terminal: &Terminal,
        names: &[&str],
        call: CallOptions,
    ) -> Result<Option<ResumeArgs>, Error> {
        let _ = (terminal, names, call);
        Err(self.unsupported("resume command to read"))
    }

    /// The error of a command this backend does not have, in one place so every default says it the same way.
    ///
    /// * `what` - what the backend lacks, as a noun phrase.
    fn unsupported(&self, what: &str) -> Error {
        Error::new(
            ErrorKind::Unsupported,
            format!("the {} backend has no {what}", self.kind().as_str()),
        )
    }

    /// Runs a command given as data: the one place where a [`Command`] becomes a method call.
    ///
    /// # Parameters
    /// - `command`: the request.
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The answer, which names the same command.
    ///
    /// # Errors
    /// `Unsupported` when [`Terminals::supports`] says no (nothing is sent), otherwise the errors of the method.
    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core, an_unsupported_command_sends_nothing]
    fn execute(&self, command: &Command, call: CallOptions) -> Result<Reply, Error> {
        if !self.supports(command.name()) {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!(
                    "the {} backend has no `{}` command",
                    self.kind().as_str(),
                    command.name()
                ),
            ));
        }
        Ok(match command {
            Command::Ls => Reply::Ls(self.list(call)?),
            Command::Get { terminal } => Reply::Get(self.get(terminal, call)?),
            Command::Run { options } => Reply::Run(self.run(options, call)?),
            Command::Kill { terminal } => {
                self.kill(terminal, call)?;
                Reply::Kill
            }
            Command::Rm { terminal } => {
                self.rm(terminal, call)?;
                Reply::Rm
            }
            Command::Label { terminal, labels } => {
                self.label(terminal, labels, call)?;
                Reply::Label
            }
            Command::Keep { terminal, keep } => {
                self.keep(terminal, *keep, call)?;
                Reply::Keep
            }
            Command::Send {
                terminal,
                text,
                submit,
            } => {
                self.send(terminal, text, *submit, call)?;
                Reply::Send
            }
            Command::Keys { terminal, keys } => {
                self.keys(terminal, keys, call)?;
                Reply::Keys
            }
            Command::Interrupt { terminal } => {
                self.interrupt(terminal, call)?;
                Reply::Interrupt
            }
            Command::Read { terminal, scope } => Reply::Read(self.read(terminal, *scope, call)?),
            Command::Wait { terminal, spec } => Reply::Wait(self.wait(terminal, spec, call)?),
            Command::Layout { action } => Reply::Layout(self.layout(action, call)?),
            Command::MachineLs => Reply::MachineLs(self.machines(call)?),
            Command::MachineAdd { add } => Reply::MachineAdd(self.machine_add(add, call)?),
            Command::MachineRm { machine } => {
                self.machine_rm(machine, call)?;
                Reply::MachineRm
            }
            Command::MachineConnect { machine } => {
                Reply::MachineConnect(self.machine_connect(machine, call)?)
            }
            Command::MachineRename { machine, name } => {
                Reply::MachineRename(self.machine_rename(machine, name, call)?)
            }
            Command::Exec { on, job } => Reply::Exec(self.exec(on.as_deref(), job, call)?),
            Command::FileRead { on, file } => {
                Reply::FileRead(self.read_file(on.as_deref(), file, call)?)
            }
            Command::DocGet { on, name } => {
                Reply::DocGet(self.document(on.as_deref(), name, call)?)
            }
            Command::DocSet {
                on,
                name,
                version,
                value,
            } => Reply::DocSet(self.document_set(on.as_deref(), name, *version, value, call)?),
            Command::FileEdit { on, edit } => {
                Reply::FileEdit(self.edit_file(on.as_deref(), edit, call)?)
            }
            Command::FileWrite {
                on,
                file,
                data_base64,
            } => {
                // As for `put`: damaged base64 is refused here, before the backend is asked.
                let bytes = file::decode_bytes(data_base64)?;
                Reply::FileWrite(self.write_file(on.as_deref(), file, &bytes, call)?)
            }
            Command::Put {
                terminal,
                name,
                data_base64,
            } => {
                // The content is decoded here, before the backend is asked, so damaged base64 reaches no one.
                let bytes = file::decode_bytes(data_base64)?;
                Reply::Put(self.put(terminal, name, &bytes, call)?)
            }
            Command::HistoryInfo { terminal, size } => {
                Reply::HistoryInfo(self.history_info(terminal, *size, call)?)
            }
            Command::History {
                terminal,
                size,
                fetch,
            } => Reply::History(self.history(terminal, *size, fetch, call)?),
            Command::HistoryCopy {
                terminal,
                cols,
                range,
            } => Reply::HistoryCopy(HistoryCopied {
                text: self.history_copy(terminal, *cols, range, call)?,
            }),
            Command::HistorySearch { terminal, search } => {
                Reply::HistorySearch(self.history_search(terminal, search, call)?)
            }
            Command::ResumeArgs { terminal, names } => {
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                Reply::ResumeArgs {
                    resume: self.resume_args(terminal, &names, call)?,
                }
            }
        })
    }
}

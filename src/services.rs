//! Services beside the world: what a client does with a backend apart from watching and attaching (design
//! section 9.1).
//!
//! Each service is a small trait with plain data in and out, so an application does not learn a backend's own
//! methods. A trait is implemented for the connection of a backend; the herdr-core connection implements all of
//! them (`herdr::services`). A backend that lacks one answers `Unsupported`, and a caller reads
//! [`crate::BackendInfo::supports`] to know before it asks.
//!
//! Every call takes [`CallOptions`]: a deadline and a way to cancel. A call that changes something is sent as a
//! mutating call by the library itself, so a lost reply is reported as `OutcomeUnknown` and the call is never
//! repeated.
//!
//! The ids a call takes are the scoped ids of the model. The connection part is not checked by a connection (it
//! does not know the name its owner gave it): the machine part alone routes the call, and an application that
//! holds several connections hands each call to the connection the id was read from.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cancel::CallOptions;
use crate::error::{ActionRequired, Error, ErrorKind};
use crate::model::{ConnectionId, Machine, PaneId, ScopedMachineId, Size};
use crate::stream::DisplayFacts;

/// A named document a backend keeps for its caller, with the version a safe update needs.
///
/// A document that was never written has version 0 and a `null` value. Deleting a document keeps its version, so
/// a caller that deleted and then writes again still sends the version it saw.
// TEST:herdr_services[a_document_is_read_and_written_with_its_version]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Document {
    /// The version the backend holds; the next write must name it.
    pub version: u64,
    /// The document's value; `null` when there is none.
    pub value: Value,
}

impl Document {
    /// Whether the document holds a value (it was written and not deleted).
    pub fn exists(&self) -> bool {
        !self.value.is_null()
    }
}

/// Named documents on a machine: a caller keeps its own small state (a layout, notes) where the machine's other
/// clients can see it, and learns of a change from the world watch.
pub trait Documents {
    /// Reads a document.
    ///
    /// # Parameters
    /// - `owner`: the machine that holds the document.
    /// - `name`: the document's name.
    /// - `options`: deadline and cancellation.
    ///
    /// # Returns
    /// The document; version 0 and a `null` value when it was never written.
    ///
    /// # Errors
    /// `Unsupported` when the backend has no documents, `NotFound` for a machine it does not know, `Transport` or
    /// `Timeout` when the machine cannot be reached in time.
    fn get(
        &self,
        owner: &ScopedMachineId,
        name: &str,
        options: CallOptions,
    ) -> Result<Document, Error>;

    /// Writes a document only if nobody wrote it since the caller read it (compare and set).
    ///
    /// The call is sent as a mutating call. A `null` value deletes the document.
    ///
    /// # Parameters
    /// - `owner`: the machine that holds the document.
    /// - `name`: the document's name.
    /// - `expected_version`: the version the caller read (0 for a document that was never written).
    /// - `value`: the new value.
    /// - `options`: deadline and cancellation.
    ///
    /// # Returns
    /// The document as it is now: the new version and the value that was written.
    ///
    /// # Errors
    /// `Conflict` when the version is not the current one (read again, merge, retry), `OutcomeUnknown` when the
    /// reply was lost, and the errors of [`Documents::get`].
    fn compare_set(
        &self,
        owner: &ScopedMachineId,
        name: &str,
        expected_version: u64,
        value: &Value,
        options: CallOptions,
    ) -> Result<Document, Error>;
}

/// How to add a machine. Exactly one of `target` and `via` is given.
// TEST:herdr_services[adding_a_machine_returns_it, a_request_needs_exactly_one_way_to_reach]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddMachine {
    /// An ssh destination (`user@host`, a name from the ssh configuration, or `ssh://` form).
    pub target: Option<String>,
    /// A command that runs a shell line on the machine, given as its last argument (a provider's own tool).
    pub via: Option<String>,
    /// The name to give it; derived from the target when absent (a `via` machine needs one).
    pub name: Option<String>,
    /// The backend's session on that machine (its default one when absent).
    pub session: Option<String>,
    /// A short-lived machine (a sandbox for a task); a client may show it apart.
    pub temporary: bool,
}

/// Machines the backend reaches: list, add, remove, reconnect.
pub trait MachineAdmin {
    /// Lists the machine the backend runs on and the machines added to it.
    ///
    /// # Parameters
    /// - `connection`: the id the caller gave this connection; it becomes the connection part of every machine id
    ///   returned.
    /// - `options`: deadline and cancellation.
    ///
    /// # Returns
    /// The host machine first, then the added ones in the backend's order. Their workspaces are empty: the world
    /// watch has the terminals.
    ///
    /// # Errors
    /// `Unsupported`, `Timeout`, `Closed`.
    fn list(&self, connection: &ConnectionId, options: CallOptions) -> Result<Vec<Machine>, Error>;

    /// Adds a machine. It talks to the machine, so it can take a while (the default wait is 90 s).
    ///
    /// # Parameters
    /// - `connection`: the id the caller gave this connection (as for [`MachineAdmin::list`]).
    /// - `request`: how to reach the machine.
    /// - `options`: deadline and cancellation.
    ///
    /// # Returns
    /// The machine as the backend saved it.
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` when the request names no way or two ways to reach the
    /// machine (nothing is sent); `Conflict` with `NameTaken` or `AlreadyAdded`; `Unsupported` with
    /// `BackendMissing` or `Incompatible`; `Transport` with `LoginNeeded`, `AuthFailed`, `HostKey` or
    /// `Unreachable`, which a person may be able to fix.
    fn add(
        &self,
        connection: &ConnectionId,
        request: &AddMachine,
        options: CallOptions,
    ) -> Result<Machine, Error>;

    /// Removes an added machine. Its terminals there keep running; only this backend forgets the machine.
    ///
    /// # Parameters
    /// - `machine`: the machine to remove.
    /// - `options`: deadline and cancellation.
    ///
    /// # Errors
    /// `Unsupported` for the host machine, `NotFound` when the backend does not list it.
    fn remove(&self, machine: &ScopedMachineId, options: CallOptions) -> Result<(), Error>;

    /// Dials a machine again now (after a login, or a network that came back) and waits for the answer.
    ///
    /// # Parameters
    /// - `machine`: the machine to connect.
    /// - `options`: deadline and cancellation.
    ///
    /// # Returns
    /// The machine with its link state after the attempt.
    ///
    /// # Errors
    /// The errors of [`MachineAdmin::remove`].
    fn connect(&self, machine: &ScopedMachineId, options: CallOptions) -> Result<Machine, Error>;

    /// Gives an added machine a new name. Only this backend's name for it changes; addresses that use the old name
    /// stop working (design D37).
    ///
    /// The default answers `Unsupported`, so a backend that cannot rename needs no code for it.
    ///
    /// # Parameters
    /// - `machine`: the machine to rename.
    /// - `new_name`: its new name; not empty.
    /// - `options`: deadline and cancellation.
    ///
    /// # Returns
    /// The machine as it is called now.
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` for an empty name; `Conflict` with `NameTaken`;
    /// otherwise the errors of [`MachineAdmin::remove`].
    fn rename(
        &self,
        machine: &ScopedMachineId,
        new_name: &str,
        options: CallOptions,
    ) -> Result<Machine, Error> {
        let _ = (machine, new_name, options);
        Err(Error::new(
            ErrorKind::Unsupported,
            "this backend cannot rename a machine",
        ))
    }
}

/// What a program run on a machine left behind.
// TEST:herdr_services[a_program_is_run_and_its_output_is_read]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExecReply {
    /// The exit code; `None` when the program was ended by a signal or by the timeout.
    pub code: Option<i32>,
    /// The signal that ended it, when one did.
    pub signal: Option<i32>,
    /// What it wrote to its standard output (the backend keeps the first 8 MiB).
    pub stdout: Vec<u8>,
    /// What it wrote to its standard error (the backend keeps the first 1 MiB).
    pub stderr: Vec<u8>,
    /// Whether the backend cut the output.
    pub truncated: bool,
    /// Whether the program was ended because it ran past its own time limit.
    pub timed_out: bool,
    /// How long it ran.
    pub elapsed: Duration,
}

impl ExecReply {
    /// Whether the program ended by itself with exit code 0.
    pub fn success(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }

    /// The standard output as text; bytes that are not UTF-8 become the replacement character.
    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// The standard error as text; bytes that are not UTF-8 become the replacement character.
    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// What to run: a program with its arguments, or one line for the machine's shell.
// TEST:herdr_services[a_program_is_run_with_input_and_environment]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecProgram {
    /// A program and its arguments, passed as they are (never joined into a shell line, so nothing needs quoting).
    Argv(Vec<String>),
    /// One line the machine's own shell runs (`sh -c`), for a caller that wants pipes, globs or variables.
    Line(String),
}

/// A request to run one program on a machine without a terminal.
///
/// Build one with [`ExecRequest::new`] and set the fields that differ from the defaults. The library checks the
/// request before it sends anything ([`ExecRequest::check`]).
// TEST:herdr_services[a_program_is_run_with_input_and_environment]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecRequest {
    /// What to run.
    pub program: ExecProgram,
    /// The working directory there; the machine's home when absent.
    pub cwd: Option<String>,
    /// Environment variables added to the program's environment. A value is visible to anyone who can list that
    /// machine's processes, so a secret goes in [`ExecRequest::input`] instead.
    pub env: BTreeMap<String, String>,
    /// Bytes written to the program's standard input, which is then closed (at most [`EXEC_MAX_INPUT`]).
    pub input: Vec<u8>,
    /// How long the program may run before the backend ends it; the backend keeps its own upper limit.
    pub timeout: Duration,
}

/// How much standard input one [`ExecRequest`] may carry, in bytes (the core's own limit).
pub const EXEC_MAX_INPUT: usize = 8 << 20;

/// How long a program may run when the caller names no limit.
pub const EXEC_DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// How much longer than a program's own limit a call waits for the backend's answer (the backend needs a moment to
/// end the program and to send the result over a slow link).
pub const EXEC_SLACK: Duration = Duration::from_secs(3);

/// How long a call that dials a machine (`machine.add`, `machine.connect`) may take: a machine that needs a login or
/// a slow link takes a while.
pub const MACHINE_DIAL_TIMEOUT: Duration = Duration::from_secs(90);

/// How long a call that sends a file (`terminal.put`, `file.write`, `file.edit`) may take: up to 8 MiB goes over the
/// link in one request, and a slow ssh link needs more than the usual short step.
pub const FILE_WRITE_TIMEOUT: Duration = Duration::from_secs(60);

impl ExecRequest {
    /// A request for a program with the default limit, no input, no extra environment and the machine's home.
    ///
    /// * `program` - what to run.
    pub fn new(program: ExecProgram) -> ExecRequest {
        ExecRequest {
            program,
            cwd: None,
            env: BTreeMap::new(),
            input: Vec::new(),
            timeout: EXEC_DEFAULT_TIMEOUT,
        }
    }

    /// Checks what the library can check without asking the backend.
    ///
    /// # Errors
    /// `Protocol` with `InvalidInput` for a program list that is empty or starts with an empty program, an empty
    /// line, an empty working directory, a variable name that is empty or contains `=`, input larger than
    /// [`EXEC_MAX_INPUT`], or a limit of zero. Nothing is sent then.
    // TEST:herdr_services[a_program_is_run_with_input_and_environment]
    pub fn check(&self) -> Result<(), Error> {
        let invalid = |text: &str| {
            Error::new(ErrorKind::Protocol, text).with_action(ActionRequired::InvalidInput)
        };
        match &self.program {
            ExecProgram::Argv(argv) => {
                if argv.first().is_none_or(|program| program.is_empty()) {
                    return Err(invalid("a program to run is needed"));
                }
            }
            ExecProgram::Line(line) => {
                if line.trim().is_empty() {
                    return Err(invalid("a line to run is needed"));
                }
            }
        }
        if self.cwd.as_deref() == Some("") {
            return Err(invalid("the working directory is empty"));
        }
        if self
            .env
            .keys()
            .any(|name| name.is_empty() || name.contains('='))
        {
            return Err(invalid(
                "an environment variable needs a name that is not empty and has no `=`",
            ));
        }
        if self.input.len() > EXEC_MAX_INPUT {
            return Err(invalid(&format!(
                "the input is {} bytes; at most {EXEC_MAX_INPUT} can be sent",
                self.input.len()
            )));
        }
        if self.timeout.is_zero() {
            return Err(invalid("the time limit of the program is zero"));
        }
        Ok(())
    }
}

/// Runs a program on a machine without a terminal and collects its output (git facts, a probe, an installer).
pub trait MachineExec {
    /// Runs a program and waits for it to end.
    ///
    /// The call is sent as a mutating call: a program may have effects, so a lost reply is `OutcomeUnknown` and
    /// the library never runs it again.
    ///
    /// # Parameters
    /// - `machine`: where to run it.
    /// - `request`: what to run, with its directory, environment, input and time limit.
    /// - `options`: deadline and cancellation of the call. Its default wait is the request's limit plus a few
    ///   seconds, so a program that runs to its limit still reports.
    ///
    /// # Returns
    /// What the program left behind, also when it failed or timed out.
    ///
    /// # Errors
    /// What [`ExecRequest::check`] says (nothing is sent); `Unsupported`, `NotFound`, `Transport`, `Timeout`,
    /// `OutcomeUnknown`.
    // TEST:herdr_services[a_program_is_run_with_input_and_environment]
    fn exec_with(
        &self,
        machine: &ScopedMachineId,
        request: &ExecRequest,
        options: CallOptions,
    ) -> Result<ExecReply, Error>;

    /// Runs a program given as a list, with nothing but a directory and a limit: [`MachineExec::exec_with`] for the
    /// common case.
    ///
    /// The arguments are passed as they are, never joined into a shell line, so nothing in them needs quoting.
    ///
    /// # Parameters
    /// - `machine`: where to run it.
    /// - `argv`: the program and its arguments; not empty.
    /// - `cwd`: the working directory there (the machine's home when absent).
    /// - `program_timeout`: how long the program may run before the backend ends it.
    /// - `options`: deadline and cancellation of the call, as for [`MachineExec::exec_with`].
    ///
    /// # Returns
    /// What the program left behind, also when it failed or timed out.
    ///
    /// # Errors
    /// `Protocol` with `InvalidInput` for an empty `argv`; `Unsupported`, `NotFound`, `Transport`, `Timeout`,
    /// `OutcomeUnknown`.
    // TEST:herdr_services[a_program_is_run_and_its_output_is_read]
    fn exec(
        &self,
        machine: &ScopedMachineId,
        argv: &[String],
        cwd: Option<&str>,
        program_timeout: Duration,
        options: CallOptions,
    ) -> Result<ExecReply, Error> {
        let mut request = ExecRequest::new(ExecProgram::Argv(argv.to_vec()));
        request.cwd = cwd.map(str::to_owned);
        request.timeout = program_timeout;
        self.exec_with(machine, &request, options)
    }
}

/// How to start a terminal.
// TEST:herdr_services[a_terminal_is_started_on_a_machine]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOptions {
    /// The machine to start it on.
    pub target: ScopedMachineId,
    /// The program and its arguments; empty starts the machine's own shell.
    pub argv: Vec<String>,
    /// The working directory there (the machine's home when absent).
    pub cwd: Option<String>,
    /// Environment variables that replace the backend's own for this terminal.
    pub env: BTreeMap<String, String>,
    /// Labels to put on the terminal (free text the backend never interprets); a later pair with the same key wins.
    pub labels: Vec<(String, String)>,
    /// The size before the first viewer attaches (the backend's headless size when absent).
    pub size: Option<Size>,
    /// What the client's terminal looks like, so the program's color queries are answered from its start.
    pub display: Option<DisplayFacts>,
    /// Replace a lost program with a shell in place instead of ending the terminal.
    pub keep: bool,
}

impl RunOptions {
    /// Options that start a plain shell on a machine, with nothing else set.
    ///
    /// # Parameters
    /// - `target`: the machine to start it on.
    pub fn shell(target: ScopedMachineId) -> Self {
        Self {
            target,
            argv: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            labels: Vec::new(),
            size: None,
            display: None,
            keep: false,
        }
    }
}

/// Starting, ending and labelling terminals.
pub trait TerminalAdmin {
    /// Starts a terminal.
    ///
    /// # Parameters
    /// - `options`: what to start and where.
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The new pane's id.
    ///
    /// # Errors
    /// `Unsupported`, `NotFound` for an unknown machine, `Transport` when the machine cannot be reached,
    /// `OutcomeUnknown` when the reply was lost (the terminal may exist: look at the world before starting
    /// another).
    fn run(&self, options: &RunOptions, call: CallOptions) -> Result<PaneId, Error>;

    /// Ends a terminal's program (hangup, then terminate, then kill).
    ///
    /// # Parameters
    /// - `pane`: the terminal.
    /// - `call`: deadline and cancellation.
    ///
    /// # Errors
    /// `NotFound` when the core does not know the terminal (a finished terminal that the core still keeps is
    /// answered normally, so a second kill succeeds), plus the errors of [`TerminalAdmin::run`].
    fn kill(&self, pane: &PaneId, call: CallOptions) -> Result<(), Error>;

    /// Sets and removes labels on a terminal.
    ///
    /// # Parameters
    /// - `pane`: the terminal.
    /// - `labels`: pairs to set; a pair with an empty value removes that label.
    /// - `call`: deadline and cancellation.
    ///
    /// # Errors
    /// `Protocol` with `InvalidInput` for an empty list, plus the errors of [`TerminalAdmin::kill`].
    fn set_labels(
        &self,
        pane: &PaneId,
        labels: &[(String, String)],
        call: CallOptions,
    ) -> Result<(), Error>;
}

/// Which lines of a text file to read, and where.
///
/// A path that is not absolute starts at `cwd`, else at the folder the backend itself runs in (on another machine,
/// at the home folder there).
// TEST:herdr_services[a_text_file_is_read_by_lines]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadFile {
    /// The file: absolute, or from `cwd`.
    pub path: String,
    /// Where a relative path starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The first line to give, counted from 1; the first line when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// At most this many lines; all of them (up to the backend's size limit) when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

/// The lines of a text file that a read gave.
// TEST:herdr_services[a_text_file_is_read_by_lines]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileText {
    /// The lines as they are in the file, line ends kept.
    pub text: String,
    /// The number of the first line given, from 1.
    pub first: u64,
    /// The number of the last line given; below `first` when no line was given.
    pub last: u64,
    /// How many lines the file has.
    pub lines: u64,
}

/// Where a file was saved or changed and how many bytes it holds, as the machine that keeps it sees the path.
// TEST:commands_herdr[a_file_is_put_beside_a_terminal, a_file_is_edited_by_exact_text]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSaved {
    /// The path of the file on its machine: absolute, so it can be pasted into a terminal of that machine.
    pub path: String,
    /// The number of bytes the file holds.
    pub bytes: u64,
}

/// One replacement of an edit: some exact text and what takes its place.
// TEST:herdr_services[a_text_file_is_edited_by_exact_text]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEdit {
    /// The text to replace. It must be found exactly once in the file as it was before the edit, and it cannot be
    /// empty.
    pub old: String,
    /// What takes its place; empty to delete the text.
    pub new: String,
}

/// Which exact replacements to make in a text file, and where the file is.
///
/// A path that is not absolute starts at `cwd`, else at the folder the backend itself runs in (on another machine,
/// at the home folder there). All the replacements are made, or none: each `old` is looked for in the file as it was,
/// so one replacement never sees the result of another, and two of them may not overlap.
// TEST:herdr_services[a_text_file_is_edited_by_exact_text]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditFile {
    /// The file: absolute, or from `cwd`.
    pub path: String,
    /// Where a relative path starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The replacements, at least one.
    pub edits: Vec<TextEdit>,
}

/// Where a file is written, and whether it may take the place of one that is already there.
///
/// A path that is not absolute starts at `cwd`, else at the folder the backend itself runs in (on another machine,
/// at the home folder there). The bytes are not part of the request: they are the call's own argument.
// TEST:herdr_services[a_file_is_written_when_it_is_not_there]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteFile {
    /// The file: absolute, or from `cwd`.
    pub path: String,
    /// Where a relative path starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Whether a file that is already there may be replaced. Off by default: a write that finds a file is a
    /// `Conflict` with `ActionRequired::FileExists` and changes nothing.
    #[serde(default)]
    pub replace: bool,
}

/// Reading the text files of a machine (a config, a log, a note), and changing them by exact text or by writing
/// the whole file.
pub trait FileAccess {
    /// Reads lines of a text file, here or on another machine.
    ///
    /// # Parameters
    /// - `machine`: the machine that holds the file.
    /// - `request`: the file and the lines.
    /// - `options`: deadline and cancellation.
    ///
    /// # Returns
    /// The lines, and where they sit in the file.
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` for an empty path or an offset of 0 (nothing is sent), and
    /// for a file that is not text; `NotFound` for a file or a machine that is not there; `Unsupported` when the
    /// backend cannot read files (or the machine's version cannot); `Transport` or `Timeout` when the machine
    /// cannot be reached in time.
    fn read_text(
        &self,
        machine: &ScopedMachineId,
        request: &ReadFile,
        options: CallOptions,
    ) -> Result<FileText, Error>;

    /// Replaces exact texts in a text file, here or on another machine: all of them or none. The file keeps its
    /// permissions, and the new content replaces the old one in one step, so a reader sees one or the other.
    ///
    /// # Parameters
    /// - `machine`: the machine that holds the file.
    /// - `request`: the file and the replacements.
    /// - `options`: deadline and cancellation; the call changes something, so a lost reply is never asked again.
    ///
    /// # Returns
    /// The file's absolute path and its new size in bytes.
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` for an empty path, no replacement or an empty `old` (nothing is
    /// sent), and for a path that is not a regular file or a file that is not text; `LimitExceeded` for replacements
    /// larger than one call may carry (nothing is sent); `Conflict` when an `old` is not in the file, is in it more
    /// than once or overlaps another (the file is as it was: read it again and retry); `NotFound` for a file or a
    /// machine that is not there; `Unsupported`; `Transport`, `Timeout` or `OutcomeUnknown`.
    // TEST:herdr_services[a_text_file_is_edited_by_exact_text]
    fn edit_text(
        &self,
        machine: &ScopedMachineId,
        request: &EditFile,
        options: CallOptions,
    ) -> Result<FileSaved, Error>;

    /// Writes a whole file, here or on another machine. By default it only makes a file that is not there: a file
    /// that is there is a `Conflict`, and nothing is written, unless `request.replace` is set. A replaced file keeps
    /// its permissions, a new one gets the usual ones; the new content takes the place of the old in one step, so a
    /// reader sees one or the other. Folders that are missing on the way to the path are made.
    ///
    /// Create-only is a check made before the write, not a lock: a program that makes the same file between the
    /// check and the write has its file replaced, because the backend has no create-new call.
    ///
    /// # Parameters
    /// - `machine`: the machine that will hold the file.
    /// - `request`: the path and whether a file may be replaced.
    /// - `bytes`: the content; any bytes, not only text.
    /// - `options`: deadline and cancellation; the call changes something, so a lost reply is never asked again.
    ///
    /// # Returns
    /// The file's absolute path and its size in bytes.
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput` for an empty path (nothing is sent); `LimitExceeded` for more
    /// bytes than one call may carry (nothing is sent); `Conflict` with `ActionRequired::FileExists` when something
    /// is at the path (a file, an empty one, one that is not text, a folder, a link to a file) and `replace` is off
    /// (nothing is written). With `replace` on, a path that is a folder or lies below a file is refused by the
    /// backend's own `io` word: `Protocol` with no action, and nothing is changed. `NotFound` for a machine that is
    /// not there; `Unsupported`; `Transport`, `Timeout` or `OutcomeUnknown`.
    // TEST:herdr_services[a_file_is_written_when_it_is_not_there]
    fn write_file(
        &self,
        machine: &ScopedMachineId,
        request: &WriteFile,
        bytes: &[u8],
        options: CallOptions,
    ) -> Result<FileSaved, Error>;
}

/// Putting a file next to a terminal, on the terminal's own machine (a pasted picture, a dropped file).
pub trait FileTransfer {
    /// Writes bytes to a file beside a live terminal for its program to read. Nothing is typed into the
    /// terminal: the caller pastes the returned path itself.
    ///
    /// The file lands in a folder of its own that is removed with the terminal. The name is kept (with a suffix
    /// when it is taken), so `.png` stays `.png`. The call is sent as a mutating call.
    ///
    /// # Parameters
    /// - `pane`: the terminal.
    /// - `name`: the file's name, without a folder.
    /// - `bytes`: the content.
    /// - `options`: deadline and cancellation; the wait is for the whole call.
    ///
    /// # Returns
    /// The path of the file as the terminal's machine sees it.
    ///
    /// # Errors
    /// `LimitExceeded` (`UploadBytes`) before anything is sent when the content is larger than the connection's
    /// upload limit; `Unsupported`, `NotFound`, `OutcomeUnknown`.
    fn put_file(
        &self,
        pane: &PaneId,
        name: &str,
        bytes: &[u8],
        options: CallOptions,
    ) -> Result<String, Error>;
}

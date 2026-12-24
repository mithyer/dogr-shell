//! The terminal commands of the tool (design D30): which backend a command talks to, the safety rules around changing
//! things, and running one command into an [`Envelope`].
//!
//! The library does the work (`dogr_shell::commands::Terminals`). This module only decides *where* a command goes and
//! *whether* it may go, and turns what the person typed into a [`Command`]:
//!
//! * A command takes its backend from, in this order, a `--herdr` or `--rex` flag, `-c NAME`, the environment
//!   variable `DGRS_BACKEND` (the name of a saved connection), and the connection `dgrs use` made current ([`choose`]).
//! * A saved connection is read-only until it was saved with `--write`. A command that changes a terminal acts only on a
//!   terminal this tool made, unless `--force` is given ([`allow`]); on herdr-core that is also checked on the terminal's
//!   own label, because its short ids can be used again after a restart. A change of the arrangement (`layout`) names
//!   several terminals and every one of them must be ours. A machine is the same: one this tool added may be removed or
//!   connected, any other needs `--force` (D36).
//! * The exit status of a failed command follows the kind of the error ([`exit_code`]).

use std::path::Path;
use std::str::FromStr;

use dogr_shell::commands::{
    BackendRef, Command, CommandName, Envelope, ExecJob, Key, LayoutAction, LayoutPlacement,
    LayoutSide, MachineAdd, ReadScope, Reply, Terminals, WaitReason, WaitSpec,
    address_text_is_usable, check_document_value, check_old_texts, check_put_name, check_read_path,
    find_machine, needs_a_start,
};
use dogr_shell::live::Terminal;
use dogr_shell::{
    ActionRequired, ActivityState, Axis, EditFile, Error, ErrorKind, HISTORY_PAGE_MAX_ROWS,
    HistoryAnchor, HistoryAround, HistoryCursor, HistoryFetch, HistoryRange, HistorySearch,
    HistoryTarget, ReadFile, Size, TextEdit, WriteFile,
};

use crate::live::{SshFlags, call};
use crate::saved::{self, Made, Saved};
use crate::source::Source;

/// The label every terminal this tool starts on herdr-core carries. It is checked again before a change, so an id that
/// the core hands out a second time after a restart is not taken for one of ours.
pub const MADE_LABEL: (&str, &str) = ("dgr.made", "1");

/// The error of a request the person must change.
fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Unsupported, message).with_action(ActionRequired::InvalidInput)
}

/// The backend a command goes to, and what is known about the way it was chosen.
#[derive(Debug, Clone, PartialEq)]
pub struct Chosen {
    /// The running backend.
    pub source: Source,
    /// The settings of the system `ssh` for an `ssh://` address.
    pub ssh: SshFlags,
    /// The name of the saved connection, when the choice came from one.
    pub connection: Option<String>,
    /// Whether commands that change things are allowed. False only for a saved connection saved without `--write`;
    /// an address typed on this very command line is the person's explicit choice.
    pub writable: bool,
    /// The key under which the terminals made on this backend are kept.
    pub key: String,
}

impl Chosen {
    /// Makes the choice for an address given on the command line.
    fn named(source: Source, ssh: SshFlags) -> Option<Chosen> {
        let key = saved::backend_key(&source)?;
        Some(Chosen {
            source,
            ssh,
            connection: None,
            writable: true,
            key,
        })
    }

    /// Makes the choice for a saved connection.
    fn saved(name: &str, saved: &Saved) -> Result<Chosen, Error> {
        let connection = saved.get(name)?;
        let source = connection.source()?;
        let key = saved::backend_key(&source).ok_or_else(|| invalid("not a running backend"))?;
        Ok(Chosen {
            source,
            ssh: connection.ssh(),
            connection: Some(name.to_owned()),
            writable: connection.write,
            key,
        })
    }
}

/// Chooses the backend of a command.
///
/// * `named` - the source the command line named (`--herdr`, `--rex`, `--stub` or `--fixture`), if any.
/// * `ssh` - the `--ssh-config` and `--ssh-identity` of the command line.
/// * `env_name` - the name of the saved connection to use: `-c NAME`, else the value of `DGRS_BACKEND`, if set.
/// * `saved` - the saved connections.
///
/// Returns the backend, or `None` when nothing names one. An error when the command line names a stub or a world file
/// (nothing can be done to data), or a saved connection that does not exist or whose address cannot be used.
// TEST:term[a_command_takes_its_backend_from_the_flag_then_the_variable_then_the_saved_one]
pub fn choose(
    named: Option<Source>,
    ssh: SshFlags,
    env_name: Option<&str>,
    saved: &Saved,
) -> Result<Option<Chosen>, Error> {
    if let Some(source) = named {
        return Chosen::named(source, ssh).map(Some).ok_or_else(|| {
            invalid("a stub or a world file has no terminals; use --herdr, --dogr-backend or --rex")
        });
    }
    if let Some(name) = env_name.filter(|name| !name.is_empty()) {
        return Chosen::saved(name, saved).map(Some);
    }
    match &saved.current {
        Some(name) => Chosen::saved(name, saved).map(Some),
        None => Ok(None),
    }
}

/// Checks that the texts of a file edit go in pairs: the two lists are matched by place, so a different count is a
/// mistake in the command line, and it is said before a backend is looked for.
///
/// * `old` - the texts to replace.
/// * `new` - what takes the place of each of them.
///
/// Fails with an invalid-input error when there is no replacement or the counts differ.
// TEST:cli_terminals[file_edit_needs_every_old_text_with_its_new_one]
pub fn check_edit_pairs(old: &[String], new: &[String]) -> Result<(), Error> {
    if old.is_empty() || old.len() != new.len() {
        return Err(invalid(format!(
            "every --old needs its --new: got {} old and {} new texts",
            old.len(),
            new.len()
        )));
    }
    Ok(())
}

/// The error a terminal command gives when nothing names a backend.
// TEST:term[a_terminal_command_with_no_backend_is_refused]
pub fn no_backend() -> Error {
    invalid(format!(
        "no backend chosen: use --herdr, --dogr-backend or --rex, or -c <name> (sample data is --stub or --fixture), set {}, or save one with `dgrs use <name> --herdr[=session]|--dogr-backend[=session]|--rex[=address]`",
        saved::BACKEND_VARIABLE
    ))
}

/// Which rows of a terminal's stored history `history` asks for, as typed.
///
/// An anchor is written `SEQ` or `SEQ.SUB` (`SUB` is the wrapped row of the line, from 0), the way the pages print it.
// TEST:term[a_history_request_becomes_a_command]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryPlace {
    /// The newest rows.
    Newest,
    /// The page that ends this many rows above the newest.
    Up(u64),
    /// The rows right above this anchor.
    Before(String),
    /// The rows right below this anchor.
    After(String),
    /// The rows around this anchor.
    Around(String),
    /// The rows around a row counted from 0 at the oldest (the width must be counted already).
    Row(u64),
}

/// The width and height the history is counted at when `--grid` is not given.
const DEFAULT_HISTORY_GRID: Size = Size { cols: 80, rows: 24 };

/// The most matches the backend returns for one search.
const HISTORY_SEARCH_MAX_ITEMS: u32 = 1_000;

/// The longest text a search may look for, in bytes (the backend's own limit).
const HISTORY_QUERY_MAX_BYTES: usize = 1_024;

/// The command the person typed, before the backend has read the terminal's address. Texts only, so the command line
/// parser needs nothing from the library.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// List the terminals.
    Ls,
    /// Show one terminal.
    Get {
        /// The terminal, as typed.
        terminal: String,
    },
    /// Start a terminal.
    Run {
        /// The program and its arguments; empty is the machine's own shell.
        argv: Vec<String>,
        /// The working directory there.
        cwd: Option<String>,
        /// Labels as `key=value`.
        labels: Vec<String>,
        /// Replace a lost program with a shell in place.
        keep: bool,
        /// The size as `COLSxROWS`.
        size: Option<String>,
    },
    /// End a terminal's program.
    Kill {
        /// The terminal, as typed.
        terminal: String,
    },
    /// Remove what is left of an ended terminal.
    Rm {
        /// The terminal, as typed.
        terminal: String,
    },
    /// Set or remove labels.
    Label {
        /// The terminal, as typed.
        terminal: String,
        /// Labels as `key=value`; `key=` removes.
        labels: Vec<String>,
    },
    /// Choose whether a lost program is replaced by a shell in place.
    Keep {
        /// The terminal, as typed.
        terminal: String,
        /// The choice.
        keep: bool,
    },
    /// Paste text.
    Send {
        /// The terminal, as typed.
        terminal: String,
        /// The text.
        text: String,
        /// Press Enter after it.
        submit: bool,
    },
    /// Put a file beside a terminal.
    Put {
        /// The terminal, as typed.
        terminal: String,
        /// The file on this computer, when its content is to be read from there.
        file: Option<String>,
        /// Whether the content is to be read from this tool's standard input.
        stdin: bool,
        /// The name the file gets; the caller fills it from `file` when it was not typed.
        name: Option<String>,
        /// The content; the caller reads it from `file` or the standard input before the connection is made.
        input: Vec<u8>,
    },
    /// Press keys.
    Keys {
        /// The terminal, as typed.
        terminal: String,
        /// The keys, as typed.
        keys: Vec<String>,
    },
    /// Press the stop key.
    Interrupt {
        /// The terminal, as typed.
        terminal: String,
    },
    /// Read the text of a terminal.
    Read {
        /// The terminal, as typed.
        terminal: String,
        /// History lines above the screen (herdr-core), when given.
        lines: Option<u32>,
        /// The whole scrollback (Rex).
        all: bool,
    },
    /// Count a terminal's stored history at a width (dogr-backend).
    HistoryInfo {
        /// The terminal, as typed.
        terminal: String,
        /// The grid as `COLSxROWS`; 80x24 when not given.
        grid: Option<String>,
    },
    /// Read a page of a terminal's stored history at a width (dogr-backend).
    History {
        /// The terminal, as typed.
        terminal: String,
        /// The grid as `COLSxROWS`; 80x24 when not given.
        grid: Option<String>,
        /// The most rows, at most 512; the grid's height when not given.
        limit: Option<u32>,
        /// Which rows.
        place: HistoryPlace,
    },
    /// Copy the text between two places of a terminal's stored history (dogr-backend).
    HistoryCopy {
        /// The terminal, as typed.
        terminal: String,
        /// The width the places were counted at; 80 when not given.
        cols: Option<u16>,
        /// The start, as `SEQ[.SUB]:COL`.
        from: String,
        /// The end, as `SEQ[.SUB]:COL`.
        to: String,
    },
    /// Search a terminal's stored history, newest match first (dogr-backend).
    HistorySearch {
        /// The terminal, as typed.
        terminal: String,
        /// The text to find, or the regular expression when `regex` is set.
        query: String,
        /// Read `query` as a regular expression.
        regex: bool,
        /// Go on from this place, as `SEQ:BYTE` (the `next` of the call before).
        before: Option<String>,
        /// The width to tell each match's wrapped row at.
        cols: Option<u16>,
        /// The most matches, at most 1000.
        limit: Option<u32>,
        /// The most lines to look through in this call.
        scan_lines: Option<u64>,
    },
    /// Read named arguments of the command that starts a terminal's program again (dogr-backend).
    ResumeArgs {
        /// The terminal, as typed.
        terminal: String,
        /// The arguments to look up, none of them empty.
        names: Vec<String>,
    },
    /// Wait for a terminal.
    Wait {
        /// The terminal, as typed.
        terminal: String,
        /// End when the program is idle.
        idle: bool,
        /// End when the program is done.
        done: bool,
        /// End when the program is blocked.
        blocked: bool,
        /// End when this text is printed.
        output: Option<String>,
        /// The longest wait in seconds; the library's default when not given.
        timeout_secs: Option<f64>,
    },
    /// Change how the terminals of one Rex window are arranged.
    Layout(LayoutRequest),
    /// List the machines the backend reaches.
    MachineLs,
    /// Add a machine.
    MachineAdd {
        /// The name to show.
        name: Option<String>,
        /// herdr-core: an ssh destination.
        ssh: Option<String>,
        /// herdr-core: a command that runs a shell line on the machine.
        via: Option<String>,
        /// herdr-core: the session on that machine.
        session: Option<String>,
        /// herdr-core: a short-lived machine.
        temporary: bool,
        /// Rex: the addresses to try, in order.
        endpoints: Vec<String>,
    },
    /// Remove a machine this tool added.
    MachineRm {
        /// The machine's id or name as `machine ls` shows it.
        machine: String,
    },
    /// Dial a machine this tool added again now.
    MachineConnect {
        /// The machine's id or name as `machine ls` shows it.
        machine: String,
    },
    /// Give a machine this tool added a new name.
    MachineRename {
        /// The machine's id or name as `machine ls` shows it.
        machine: String,
        /// The new name.
        name: String,
    },
    /// Run a program on a machine without a terminal.
    Exec {
        /// The machine's name or id as `machine ls` shows it; the backend's own host when not given.
        on: Option<String>,
        /// The working directory on the machine.
        cwd: Option<String>,
        /// Variables as `NAME=VALUE`.
        env: Vec<String>,
        /// How long the program may run, in seconds; the library's default when not given.
        timeout_secs: Option<f64>,
        /// One line for the machine's shell; exclusive with `argv`.
        line: Option<String>,
        /// The program and its arguments; exclusive with `line`.
        argv: Vec<String>,
        /// Whether the standard input of this tool is to be sent to the program (read by the caller into `input`).
        stdin: bool,
        /// The bytes to send as the program's standard input.
        input: Vec<u8>,
    },
    /// Read lines of a text file on a machine.
    FileRead {
        /// The machine's name or id as `machine ls` shows it; the backend's own host when not given.
        on: Option<String>,
        /// The file: absolute, or relative to `cwd`.
        path: String,
        /// The folder a relative path starts from.
        cwd: Option<String>,
        /// The first line to read, counted from 1.
        offset: Option<u64>,
        /// How many lines to read at most.
        limit: Option<u64>,
    },
    /// Replace exact texts in a text file on a machine.
    FileEdit {
        /// The machine's name or id as `machine ls` shows it; the backend's own host when not given.
        on: Option<String>,
        /// The file: absolute, or relative to `cwd`.
        path: String,
        /// The folder a relative path starts from.
        cwd: Option<String>,
        /// The texts to replace, in order.
        old: Vec<String>,
        /// What takes the place of each text in `old`, in the same order.
        new: Vec<String>,
    },
    /// Write a whole file on a machine, by default only if it is not there yet.
    FileWrite {
        /// The machine's name or id as `machine ls` shows it; the backend's own host when not given.
        on: Option<String>,
        /// The file to make: absolute, or relative to `cwd`.
        path: String,
        /// The folder a relative path starts from.
        cwd: Option<String>,
        /// Whether a file that is already there may be replaced.
        replace: bool,
        /// The file on this computer, when its content is to be read from there.
        from: Option<String>,
        /// Whether the content is to be read from this tool's standard input.
        stdin: bool,
        /// The content; the caller reads it from `from` or the standard input before the connection is made.
        input: Vec<u8>,
    },
    /// Read a named document of the backend.
    DocGet {
        /// The machine's name or id as `machine ls` shows it; the backend's own host when not given.
        on: Option<String>,
        /// The document's name.
        name: String,
    },
    /// Write a named document of the backend, only if its version is the one that was read.
    DocSet {
        /// The machine's name or id as `machine ls` shows it; the backend's own host when not given.
        on: Option<String>,
        /// The document's name.
        name: String,
        /// The version that was read; 0 for a document that was never written.
        version: u64,
        /// The new value as JSON text, when it was typed on the command line.
        value: Option<String>,
        /// Whether the value is to be read from this tool's standard input (the caller puts it into `input`).
        stdin: bool,
        /// The JSON text read from the standard input.
        input: Vec<u8>,
    },
}

/// Where a terminal goes next to another one, in the words of the command line.
// TEST:term[a_layout_request_becomes_a_command]
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Place {
    /// To the right of the other terminal (side by side); the default.
    Right,
    /// To the left of it.
    Left,
    /// Below it (one above the other).
    Below,
    /// Above it.
    Above,
}

impl Place {
    /// Turns the words into the library's placement.
    ///
    /// * `ratio` - the share the left or upper part gets, or `None` for an even split.
    // TEST:term[a_layout_request_becomes_a_command]
    fn placement(self, ratio: Option<f32>) -> LayoutPlacement {
        let (axis, side) = match self {
            Place::Right => (Axis::Horizontal, LayoutSide::After),
            Place::Left => (Axis::Horizontal, LayoutSide::Before),
            Place::Below => (Axis::Vertical, LayoutSide::After),
            Place::Above => (Axis::Vertical, LayoutSide::Before),
        };
        LayoutPlacement { axis, side, ratio }
    }
}

/// How two terminals sit next to each other, in the words of the command line.
// TEST:term[a_layout_request_becomes_a_command]
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Along {
    /// Side by side: one is on the left of the other.
    Horizontal,
    /// One above the other.
    Vertical,
}

/// A change of the arrangement as typed: texts and words only.
#[derive(Debug, Clone, PartialEq)]
pub enum LayoutRequest {
    /// Start a shell beside a terminal.
    Split {
        /// The terminal to split, as typed.
        anchor: String,
        /// Where the new terminal goes.
        place: Place,
        /// The share the left or upper part gets; an even split when not given.
        ratio: Option<f32>,
    },
    /// Move a terminal into a new split beside another one.
    Move {
        /// The terminal to move, as typed.
        terminal: String,
        /// The terminal to place it beside, as typed.
        anchor: String,
        /// Where the moved terminal goes.
        place: Place,
        /// The share the left or upper part gets; an even split when not given.
        ratio: Option<f32>,
    },
    /// Swap the places of two terminals.
    Swap {
        /// One terminal, as typed.
        first: String,
        /// The other terminal, as typed.
        second: String,
    },
    /// Move the border between two terminals.
    Resize {
        /// The terminal on the left of the border, or above it, as typed.
        before: String,
        /// The terminal on the right of the border, or below it, as typed.
        after: String,
        /// How the two sit.
        along: Along,
        /// The share the left or upper part gets.
        ratio: f32,
    },
    /// Add a window with one shell to the session of a terminal.
    NewWindow {
        /// Any terminal of the session, as typed.
        terminal: String,
    },
}

/// Checks a share the way the command line promises it: a number above 0 and below 1.
///
/// * `ratio` - what was typed.
///
/// Returns the share, or an error (exit status 2) that says what a share is. The same message on every backend, so a
/// wrong number never depends on which one is connected.
// TEST:term[a_bad_request_asks_for_a_change]
fn checked_ratio(ratio: f32) -> Result<f32, Error> {
    if ratio.is_finite() && ratio > 0.0 && ratio < 1.0 {
        Ok(ratio)
    } else {
        Err(invalid(format!(
            "--ratio needs a number above 0 and below 1, not {ratio}"
        )))
    }
}

/// The longest limit of a wait the command line takes, in seconds: a day. A longer one is a mistake in the unit.
const MAX_WAIT_SECS: f64 = 86_400.0;

/// Turns the flags of `wait` into the library's request.
///
/// * `idle`, `done`, `blocked` - the activities that end the wait.
/// * `output` - the text that ends the wait.
/// * `timeout_secs` - the limit in seconds, or `None` for the default.
///
/// Returns the request; `Err` (exit status 2) for an empty text, and for a limit that is not above zero, not a number
/// or longer than a day.
// TEST:term[a_wait_request_is_built_from_the_flags]
fn wait_spec(
    idle: bool,
    done: bool,
    blocked: bool,
    output: Option<&str>,
    timeout_secs: Option<f64>,
) -> Result<WaitSpec, Error> {
    let mut spec = WaitSpec::exit();
    for (wanted, state) in [
        (idle, ActivityState::Idle),
        (done, ActivityState::Done),
        (blocked, ActivityState::Blocked),
    ] {
        if wanted {
            spec.states.push(state);
        }
    }
    if let Some(text) = output {
        // An empty text is in every text, so it would end the wait at once or never, whichever way it is counted.
        if text.is_empty() {
            return Err(invalid("--output needs a text"));
        }
        spec.output = Some(text.to_owned());
    }
    if let Some(secs) = timeout_secs {
        spec.timeout_ms = limit_ms(secs)?;
    }
    Ok(spec)
}

/// Turns the seconds of a `--timeout` into milliseconds.
///
/// * `secs` - the limit in seconds.
///
/// Returns the milliseconds, at least 1; `Err` (exit status 2) for a number that is not above zero, not finite or
/// longer than a day.
// TEST:term[a_wait_request_is_built_from_the_flags, an_exec_request_becomes_a_job]
fn limit_ms(secs: f64) -> Result<u64, Error> {
    if !(secs.is_finite() && secs > 0.0 && secs <= MAX_WAIT_SECS) {
        return Err(invalid(
            "--timeout needs a number of seconds above 0 and at most 86400",
        ));
    }
    // Milliseconds are the finest the library counts; a limit below one is rounded up so it stays above zero.
    Ok(((secs * 1000.0).round() as u64).max(1))
}

/// Reads `NAME=VALUE` pairs of `exec --env` into a map; a later pair with the same name wins.
///
/// * `pairs` - the pairs as typed.
///
/// Returns the map; `Err` (exit status 2) for a pair without `=` or with an empty name.
// TEST:term[an_exec_request_becomes_a_job]
fn env_map(pairs: &[String]) -> Result<std::collections::BTreeMap<String, String>, Error> {
    let mut map = std::collections::BTreeMap::new();
    for pair in pairs {
        match pair.split_once('=') {
            Some((name, value)) if !name.is_empty() => {
                map.insert(name.to_owned(), value.to_owned());
            }
            _ => {
                return Err(invalid(
                    "--env is written NAME=VALUE; the part before `=` cannot be empty".to_owned(),
                ));
            }
        }
    }
    Ok(map)
}

/// Reads the `key=value` words of `run --label` into pairs; none is fine.
///
/// * `labels` - the labels as typed.
///
/// Returns the pairs in the order typed; `Err` (exit status 2) for a word with no `=` or an empty key.
fn label_pairs(labels: &[String]) -> Result<Vec<(String, String)>, Error> {
    labels.iter().map(|text| label_pair(text)).collect()
}

/// Reads the `key=value` words of `label` into pairs; at least one is needed, because no label is no change.
///
/// * `labels` - the labels as typed.
///
/// Returns the pairs in the order typed; `Err` (exit status 2) for no word at all, and as [`label_pairs`].
fn label_pairs_needed(labels: &[String]) -> Result<Vec<(String, String)>, Error> {
    if labels.is_empty() {
        return Err(invalid("name at least one label, as key=value"));
    }
    label_pairs(labels)
}

/// Reads the key names of `keys`; at least one is needed.
///
/// * `keys` - the keys as typed, for example `ctrl+c`.
///
/// Returns the keys in the order typed; `Err` (exit status 2) for no key at all and for a name outside the shared
/// vocabulary (an unknown key, a repeated modifier, a modifier with no key).
fn key_list(keys: &[String]) -> Result<Vec<Key>, Error> {
    if keys.is_empty() {
        return Err(invalid("name at least one key, for example ctrl+c"));
    }
    keys.iter().map(|text| Key::from_str(text)).collect()
}

/// Reads the name an uploaded file gets.
///
/// * `name` - the name as typed, or filled from the file's own.
///
/// Returns the name; `Err` (exit status 2) when there is none (the message names the flag), or when the library's own
/// rule ([`check_put_name`]) refuses it: it is empty or contains a folder separator.
// TEST:cli_preflight[empty_put_name_is_rejected_before_reading_stdin, put_name_with_folder_separator_is_rejected_before_reading_stdin, put_name_with_folder_separator_is_rejected_before_opening_file]
fn put_name(name: Option<&str>) -> Result<String, Error> {
    let name = name
        .filter(|name| !name.is_empty())
        .ok_or_else(|| invalid("name the file with --name"))?;
    check_put_name(name)?;
    Ok(name.to_owned())
}

/// Checks that a terminal address is not empty and carries no whitespace (neither backend accepts either; both use the
/// library's [`address_text_is_usable`]).
///
/// * `text` - the terminal address as typed.
///
/// Returns an invalid-input error (exit status 2) for an empty or whitespace-containing address.
// TEST:cli_preflight[empty_terminal_address_is_rejected_before_reading_stdin, empty_or_whitespace_terminal_addresses_are_rejected_before_connecting]
/// Checks the names `resume-args` looks up.
///
/// * `names` - the names as typed.
///
/// # Errors
/// An invalid request (exit status 2) when there is no name or one of them is empty.
// TEST:cli_terminals[resume_args_needs_names_and_refuses_redaction]
fn check_argument_names(names: &[String]) -> Result<(), Error> {
    if names.is_empty() || names.iter().any(String::is_empty) {
        return Err(invalid(
            "name each argument to look up, for example --name --session",
        ));
    }
    Ok(())
}

fn check_terminal_address(text: &str) -> Result<(), Error> {
    if !address_text_is_usable(text) {
        return Err(invalid(format!("not a terminal address: {text:?}")));
    }
    Ok(())
}

/// Reads the grid a history call counts at.
///
/// * `text` - the `--grid` value as `COLSxROWS`, or `None` for 80x24.
///
/// Returns the size, or an invalid-input error when the text is not two positive numbers.
// TEST:term[a_history_request_becomes_a_command]
fn history_grid(text: Option<&str>) -> Result<Size, Error> {
    match text {
        Some(text) => crate::bench::parse_grid(text),
        None => Ok(DEFAULT_HISTORY_GRID),
    }
}

/// Reads a row's place in a line: `SEQ` (the line's first row) or `SEQ.SUB` (its wrapped row `SUB`, from 0).
///
/// * `text` - the anchor as typed.
///
/// Returns the anchor, or an invalid-input error that shows both forms.
// TEST:term[history_places_are_read_as_the_pages_print_them]
fn parse_anchor(text: &str) -> Result<HistoryAnchor, Error> {
    let bad = || {
        invalid(format!(
            "not a place in the history: {text:?}; write SEQ or SEQ.SUB, for example 1200 or 1200.2"
        ))
    };
    let (seq, sub) = match text.split_once('.') {
        Some((seq, sub)) => (seq, Some(sub)),
        None => (text, None),
    };
    let seq: u64 = seq.parse().map_err(|_| bad())?;
    let sub_wrap: u32 = match sub {
        Some(sub) => sub.parse().map_err(|_| bad())?,
        None => 0,
    };
    Ok(HistoryAnchor { seq, sub_wrap })
}

/// Reads a cell of the history: `SEQ[.SUB]:COL`, the column counted from 0 in that row.
///
/// * `text` - the place as typed.
///
/// Returns the anchor and the column, or an invalid-input error that shows the form.
// TEST:term[history_places_are_read_as_the_pages_print_them]
fn parse_cell(text: &str) -> Result<(HistoryAnchor, u16), Error> {
    let bad = || {
        invalid(format!(
            "not a cell of the history: {text:?}; write SEQ[.SUB]:COL, for example 1200.1:0"
        ))
    };
    let (anchor, col) = text.rsplit_once(':').ok_or_else(bad)?;
    let col: u16 = col.parse().map_err(|_| bad())?;
    // A bad row part reads as a bad cell: the person typed a cell, so the cell's form is the one to show.
    Ok((parse_anchor(anchor).map_err(|_| bad())?, col))
}

/// Reads the place a search goes on from: `SEQ:BYTE`, the `next` a search printed.
///
/// * `text` - the cursor as typed.
///
/// Returns the cursor, or an invalid-input error that shows the form.
// TEST:term[history_places_are_read_as_the_pages_print_them]
fn parse_cursor(text: &str) -> Result<HistoryCursor, Error> {
    let bad = || {
        invalid(format!(
            "not a search place: {text:?}; write SEQ:BYTE as the last search printed it"
        ))
    };
    let (seq, byte) = text.split_once(':').ok_or_else(bad)?;
    Ok(HistoryCursor {
        seq: seq.parse().map_err(|_| bad())?,
        byte_offset: byte.parse().map_err(|_| bad())?,
    })
}

/// Makes the request for one page of the history.
///
/// * `limit` - the most rows; `None` leaves it to the backend (the grid's height).
/// * `place` - which rows.
///
/// Returns the request, or an invalid-input error for a limit outside 1 to 512 or a place that cannot be read.
// TEST:term[a_history_request_becomes_a_command]
fn history_fetch(limit: Option<u32>, place: &HistoryPlace) -> Result<HistoryFetch, Error> {
    if let Some(limit) = limit
        && !(1..=HISTORY_PAGE_MAX_ROWS).contains(&limit)
    {
        return Err(invalid(format!(
            "--limit is a number from 1 to {HISTORY_PAGE_MAX_ROWS}"
        )));
    }
    let target = match place {
        HistoryPlace::Newest => HistoryTarget::newest(),
        HistoryPlace::Up(rows) => HistoryTarget::Tail {
            scroll_up: Some(*rows),
            scroll_cols: None,
        },
        HistoryPlace::Before(text) => HistoryTarget::Before(parse_anchor(text)?),
        HistoryPlace::After(text) => HistoryTarget::After(parse_anchor(text)?),
        HistoryPlace::Around(text) => {
            HistoryTarget::Around(HistoryAround::Anchor(parse_anchor(text)?))
        }
        HistoryPlace::Row(row) => HistoryTarget::Around(HistoryAround::VisualRow(*row)),
    };
    Ok(HistoryFetch { target, limit })
}

/// Makes the range of a history copy.
///
/// * `cols` - the width the places were counted at; it must be at least 1 when given.
/// * `from` - the start as `SEQ[.SUB]:COL`.
/// * `to` - the end as `SEQ[.SUB]:COL`.
///
/// Returns the range, or an invalid-input error for a width of 0 or a place that cannot be read.
// TEST:term[a_history_request_becomes_a_command]
fn history_range(cols: Option<u16>, from: &str, to: &str) -> Result<HistoryRange, Error> {
    if cols == Some(0) {
        return Err(invalid("--cols must be at least 1"));
    }
    let (start, start_col) = parse_cell(from)?;
    let (end, end_col) = parse_cell(to)?;
    Ok(HistoryRange {
        start,
        start_col,
        end,
        end_col,
    })
}

/// Makes one search of the history.
///
/// * `query` - the text to find: 1 to 1,024 bytes.
/// * `regex` - whether `query` is a regular expression.
/// * `before` - where the call before stopped, as `SEQ:BYTE`.
/// * `cols` - the width to tell each match's wrapped row at; at least 1 when given.
/// * `limit` - the most matches; 0 only counts, at most 1,000.
/// * `scan_lines` - the most lines to look through; at least 1 when given.
///
/// Returns the search, or an invalid-input error for an empty or too long query or a number out of range.
// TEST:term[a_history_request_becomes_a_command]
fn history_search(
    query: &str,
    regex: bool,
    before: Option<&str>,
    cols: Option<u16>,
    limit: Option<u32>,
    scan_lines: Option<u64>,
) -> Result<HistorySearch, Error> {
    if query.is_empty() || query.len() > HISTORY_QUERY_MAX_BYTES {
        return Err(invalid(format!(
            "the text to search for is 1 to {HISTORY_QUERY_MAX_BYTES} bytes"
        )));
    }
    if cols == Some(0) {
        return Err(invalid("--cols must be at least 1"));
    }
    if limit.is_some_and(|limit| limit > HISTORY_SEARCH_MAX_ITEMS) {
        return Err(invalid(format!(
            "--limit is a number from 0 to {HISTORY_SEARCH_MAX_ITEMS}"
        )));
    }
    if scan_lines == Some(0) {
        return Err(invalid("--scan-lines must be at least 1"));
    }
    Ok(HistorySearch {
        query: query.to_owned(),
        regex,
        before: before.map(parse_cursor).transpose()?,
        cols,
        limit,
        scan_lines,
    })
}

/// Checks an optional `--on` machine selector: when present, it cannot be empty.
///
/// * `on` - the machine name or id as typed, or `None` for the backend's own host.
///
/// Returns an invalid-input error (exit status 2) for an empty selector.
// TEST:cli_preflight[empty_on_machine_is_rejected_before_reading_stdin]
fn check_on_machine(on: Option<&str>) -> Result<(), Error> {
    if on == Some("") {
        return Err(invalid("the machine's name or id is empty"));
    }
    Ok(())
}

/// Checks the `--old` and `--new` lists of `file edit`: equal counts, non-empty list (the command line's own rule), and
/// no empty `--old` text (the library's [`check_old_texts`]).
///
/// * `old` - the texts to replace.
/// * `new` - what takes the place of each of them.
///
/// Returns an invalid-input error (exit status 2) when the lists do not pair or any `old` text is empty.
// TEST:cli_preflight[herdr_discovery_does_not_hide_invalid_arguments, invalid_file_edit_paths_and_empty_old_are_rejected_before_connecting]
fn check_edit_texts(old: &[String], new: &[String]) -> Result<(), Error> {
    check_edit_pairs(old, new)?;
    check_old_texts(old.iter().map(String::as_str))
}

/// Checks the backend-independent rules of `machine add`: no blank text fields, no mixing of herdr-core fields with
/// Rex `--endpoint`, and at least one way to reach the machine.
///
/// * `add` - the machine-add fields as typed.
///
/// Returns an invalid-input error (exit status 2) when the fields are blank, empty or contradictory.
// TEST:cli_preflight[invalid_machine_add_arguments_are_rejected_before_connecting]
fn check_machine_add(add: &MachineAdd) -> Result<(), Error> {
    add.check_texts()?;
    let has_herdr =
        add.target.is_some() || add.via.is_some() || add.session.is_some() || add.temporary;
    let has_rex = !add.endpoints.is_empty();
    if has_herdr && has_rex {
        return Err(invalid(
            "endpoints belong to a Rex host; herdr-core takes --ssh or --via",
        ));
    }
    if add.target.is_some() && add.via.is_some() {
        return Err(invalid(
            "give either an ssh destination or a command to reach the machine, not both",
        ));
    }
    if add.target.is_none() && add.via.is_none() && !has_rex {
        return Err(invalid(
            "give --ssh or --via (herdr-core), or --endpoint (Rex) to reach the machine",
        ));
    }
    Ok(())
}

/// Checks that a machine selector (`machine rm`, `machine connect`, `machine rename`) is not empty.
///
/// * `machine` - the machine id or name as typed.
///
/// Returns an invalid-input error (exit status 2) when empty.
// TEST:cli_preflight[empty_machine_selectors_and_new_names_are_rejected_before_connecting]
fn check_machine_selector(machine: &str) -> Result<(), Error> {
    if machine.is_empty() {
        return Err(invalid("the machine's name or id is empty"));
    }
    Ok(())
}

/// Checks that the new name of `machine rename` is not empty.
///
/// * `name` - the new name as typed.
///
/// Returns an invalid-input error (exit status 2) when empty or whitespace-only.
// TEST:cli_preflight[empty_machine_selectors_and_new_names_are_rejected_before_connecting]
fn check_machine_new_name(name: &str) -> Result<(), Error> {
    if name.trim().is_empty() {
        return Err(invalid("the machine's new name is empty"));
    }
    Ok(())
}

/// Builds the job of `exec` from its flags, without its input, and checks the parts a flag can get wrong.
///
/// * `cwd`, `env`, `timeout_secs`, `line`, `argv` - the flags as typed.
///
/// Returns the job; `Err` (exit status 2) for a bad `NAME=VALUE` pair or limit. Whether the job names a program is
/// asked of the library with [`ExecJob::to_request`], which the caller does when it can (it needs nothing else).
fn exec_job(
    cwd: &Option<String>,
    env: &[String],
    timeout_secs: Option<f64>,
    line: &Option<String>,
    argv: &[String],
) -> Result<ExecJob, Error> {
    Ok(ExecJob {
        argv: argv.to_vec(),
        line: line.clone(),
        cwd: cwd.clone(),
        env: env_map(env)?,
        timeout_ms: timeout_secs.map(limit_ms).transpose()?,
        ..ExecJob::default()
    })
}

/// Reads a document that came through the standard input: UTF-8 text that is JSON.
///
/// * `bytes` - everything the pipe gave.
///
/// Returns the value; `Err` (exit status 2) for bytes that are not UTF-8 or text that is not JSON.
// TEST:cli_preflight[invalid_piped_document_json_is_rejected_before_connecting, non_utf8_piped_documents_are_rejected_before_connecting]
fn piped_document(bytes: &[u8]) -> Result<serde_json::Value, Error> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| invalid("the standard input is not UTF-8 text"))?;
    document_value(text)
}

/// Reads the value of `doc set` as JSON.
///
/// * `text` - the value as typed or piped in.
///
/// Returns the value; `Err` (exit status 2) when the text is not JSON, so a typing mistake is never stored as a string
/// by accident.
// TEST:cli_preflight[invalid_document_json_is_rejected_before_connecting]
fn document_value(text: &str) -> Result<serde_json::Value, Error> {
    serde_json::from_str(text).map_err(|e| invalid(format!("the value is not JSON: {e}")))
}

/// Reads `key=value` into a pair; a missing `=` is an error because it would silently be a label with no value.
fn label_pair(text: &str) -> Result<(String, String), Error> {
    match text.split_once('=') {
        Some((key, value)) if !key.is_empty() => Ok((key.to_owned(), value.to_owned())),
        _ => Err(invalid(format!(
            "a label is written key=value (key= removes it); got `{text}`"
        ))),
    }
}

/// Reads the text of a terminal's address; only the backend can do it (`t7`, or a Rex session and block).
pub type ParseTerminal<'a> = &'a dyn Fn(&str) -> Result<Terminal, Error>;

/// Reads the `dgr.made` label of a terminal, asking the backend; `None` when the terminal has no such label.
pub type MadeMark<'a> = &'a dyn Fn(&Terminal) -> Result<Option<String>, Error>;

impl Request {
    /// Checks what the command line alone can say, before an input is read or a backend is looked for.
    ///
    /// It covers the grid and labels of `run`, the labels of `label`, the keys of `keys`, the output text and limit of
    /// `wait`, the program, directory, variables and limit of `exec`, the upload name of `put`, the share of a split
    /// or a resize and the JSON of a `doc set --value`: arguments whose answer never depends on a backend. The address
    /// of a terminal is not checked (only the backend can read it), and nor is a document that comes through the
    /// standard input (it has not been read yet: [`Request::check_input`] does that after the read);
    /// [`Request::to_command`] still checks all of it, with the same functions and messages.
    ///
    /// Returns `Ok` when nothing is wrong, or the error of the first bad argument (exit status 2).
    // TEST:cli_preflight[invalid_layout_ratios_are_rejected_before_connecting, invalid_wait_limits_are_rejected_before_connecting, invalid_exec_environment_is_rejected_before_connecting, invalid_document_json_is_rejected_before_connecting, invalid_run_sizes_are_rejected_before_connecting, invalid_run_labels_are_rejected_before_connecting, invalid_label_updates_are_rejected_before_connecting, invalid_keys_are_rejected_before_connecting, empty_wait_output_is_rejected_before_connecting, exec_without_a_program_is_rejected_before_connecting, exec_without_a_program_is_rejected_before_reading_stdin, empty_put_name_is_rejected_before_reading_stdin]
    // TEST:term[the_arguments_are_checked_before_any_input_is_read]
    pub fn check_arguments(&self) -> Result<(), Error> {
        match self {
            Request::Ls | Request::MachineLs => {}
            Request::Get { terminal }
            | Request::Kill { terminal }
            | Request::Rm { terminal }
            | Request::Keep { terminal, .. }
            | Request::Send { terminal, .. }
            | Request::Interrupt { terminal }
            | Request::Read { terminal, .. } => {
                check_terminal_address(terminal)?;
            }
            Request::HistoryInfo { terminal, grid } => {
                check_terminal_address(terminal)?;
                history_grid(grid.as_deref())?;
            }
            Request::History {
                terminal,
                grid,
                limit,
                place,
            } => {
                check_terminal_address(terminal)?;
                history_grid(grid.as_deref())?;
                history_fetch(*limit, place)?;
            }
            Request::HistoryCopy {
                terminal,
                cols,
                from,
                to,
            } => {
                check_terminal_address(terminal)?;
                history_range(*cols, from, to)?;
            }
            Request::HistorySearch {
                terminal,
                query,
                regex,
                before,
                cols,
                limit,
                scan_lines,
            } => {
                check_terminal_address(terminal)?;
                history_search(query, *regex, before.as_deref(), *cols, *limit, *scan_lines)?;
            }
            Request::ResumeArgs { terminal, names } => {
                check_terminal_address(terminal)?;
                check_argument_names(names)?;
            }
            Request::Run { labels, size, .. } => {
                label_pairs(labels)?;
                if let Some(size) = size {
                    crate::bench::parse_grid(size)?;
                }
            }
            Request::Label { terminal, labels } => {
                check_terminal_address(terminal)?;
                label_pairs_needed(labels)?;
            }
            Request::Keys { terminal, keys } => {
                check_terminal_address(terminal)?;
                key_list(keys)?;
            }
            Request::Wait {
                terminal,
                idle,
                done,
                blocked,
                output,
                timeout_secs,
            } => {
                check_terminal_address(terminal)?;
                wait_spec(*idle, *done, *blocked, output.as_deref(), *timeout_secs)?;
            }
            Request::Exec {
                on,
                cwd,
                env,
                timeout_secs,
                line,
                argv,
                ..
            } => {
                check_on_machine(on.as_deref())?;
                // The input is not here yet (it comes through the standard input), and has no part in the checks.
                exec_job(cwd, env, *timeout_secs, line, argv)?.to_request()?;
            }
            // A name that was typed is checked at once (empty or carrying `/`). A name that was not typed is filled
            // from the file (`--file`) or required by the command line (`--stdin`), and `to_command` sees the result.
            Request::Put { terminal, name, .. } => {
                check_terminal_address(terminal)?;
                if let Some(name) = name {
                    put_name(Some(name.as_str()))?;
                }
            }
            Request::FileRead { on, path, cwd, .. } => {
                check_on_machine(on.as_deref())?;
                check_read_path(path, cwd.as_deref())?;
            }
            Request::FileEdit {
                on,
                path,
                cwd,
                old,
                new,
            } => {
                check_on_machine(on.as_deref())?;
                needs_a_start(path, cwd.as_deref())?;
                check_edit_texts(old, new)?;
            }
            Request::FileWrite { on, path, cwd, .. } => {
                check_on_machine(on.as_deref())?;
                needs_a_start(path, cwd.as_deref())?;
            }
            Request::DocGet { on, .. } => {
                check_on_machine(on.as_deref())?;
            }
            // A value from the standard input is read later and checked by `check_input` and `to_command`.
            Request::DocSet {
                on,
                value,
                stdin: false,
                ..
            } => {
                check_on_machine(on.as_deref())?;
                let parsed = document_value(value.as_deref().unwrap_or_default())?;
                check_document_value(&parsed)?;
            }
            Request::DocSet {
                on, stdin: true, ..
            } => {
                check_on_machine(on.as_deref())?;
            }
            Request::MachineAdd {
                name,
                ssh,
                via,
                session,
                temporary,
                endpoints,
            } => {
                check_machine_add(&MachineAdd {
                    name: name.clone(),
                    target: ssh.clone(),
                    via: via.clone(),
                    session: session.clone(),
                    temporary: *temporary,
                    endpoints: endpoints.clone(),
                })?;
            }
            Request::MachineRm { machine } | Request::MachineConnect { machine } => {
                check_machine_selector(machine)?;
            }
            Request::MachineRename { machine, name } => {
                check_machine_selector(machine)?;
                check_machine_new_name(name)?;
            }
            Request::Layout(LayoutRequest::Split { anchor, ratio, .. }) => {
                check_terminal_address(anchor)?;
                if let Some(ratio) = ratio {
                    checked_ratio(*ratio)?;
                }
            }
            Request::Layout(LayoutRequest::Move {
                terminal,
                anchor,
                ratio,
                ..
            }) => {
                check_terminal_address(terminal)?;
                check_terminal_address(anchor)?;
                if let Some(ratio) = ratio {
                    checked_ratio(*ratio)?;
                }
            }
            Request::Layout(LayoutRequest::Swap { first, second }) => {
                check_terminal_address(first)?;
                check_terminal_address(second)?;
            }
            Request::Layout(LayoutRequest::Resize {
                before,
                after,
                ratio,
                ..
            }) => {
                check_terminal_address(before)?;
                check_terminal_address(after)?;
                checked_ratio(*ratio)?;
            }
            Request::Layout(LayoutRequest::NewWindow { terminal }) => {
                check_terminal_address(terminal)?;
            }
        }
        Ok(())
    }

    /// Checks what only a finished read of the standard input can show, before a backend is looked for.
    ///
    /// Today that is the document of `doc set --stdin`: it must be UTF-8, JSON and not `null`, as a `--value` must.
    /// Every other request has nothing to say here.
    ///
    /// Returns `Ok` when nothing is wrong, or the error (exit status 2).
    // TEST:cli_preflight[invalid_piped_document_json_is_rejected_before_connecting, non_utf8_piped_documents_are_rejected_before_connecting, null_piped_document_is_rejected_before_connecting]
    // TEST:term[the_arguments_are_checked_before_any_input_is_read]
    pub fn check_input(&self) -> Result<(), Error> {
        if let Request::DocSet {
            stdin: true, input, ..
        } = self
        {
            let parsed = piped_document(input)?;
            check_document_value(&parsed)?;
        }
        Ok(())
    }

    /// Reads what the person typed into a [`Command`].
    ///
    /// * `parse` - reads a terminal address as typed (the backend's own reader: `Terminals::terminal`).
    ///
    /// Returns the command, or an error that asks the person to change what was typed.
    // TEST:term[a_request_becomes_a_command, a_bad_request_asks_for_a_change]
    pub fn to_command(&self, parse: ParseTerminal) -> Result<Command, Error> {
        let one = |text: &str| parse(text);
        Ok(match self {
            Request::Ls => Command::Ls,
            Request::Get { terminal } => Command::Get {
                terminal: one(terminal)?,
            },
            Request::Run {
                argv,
                cwd,
                labels,
                keep,
                size,
            } => {
                let mut options = dogr_shell::live::StartOptions::new();
                options.argv = argv.clone();
                options.cwd = cwd.clone();
                options.labels = label_pairs(labels)?;
                options.keep = *keep;
                options.size = size.as_deref().map(crate::bench::parse_grid).transpose()?;
                Command::Run { options }
            }
            Request::Kill { terminal } => Command::Kill {
                terminal: one(terminal)?,
            },
            Request::Rm { terminal } => Command::Rm {
                terminal: one(terminal)?,
            },
            Request::Label { terminal, labels } => Command::Label {
                labels: label_pairs_needed(labels)?,
                terminal: one(terminal)?,
            },
            Request::Keep { terminal, keep } => Command::Keep {
                terminal: one(terminal)?,
                keep: *keep,
            },
            Request::Send {
                terminal,
                text,
                submit,
            } => Command::Send {
                terminal: one(terminal)?,
                text: text.clone(),
                submit: *submit,
            },
            Request::Put {
                terminal,
                name,
                input,
                ..
            } => {
                let name = put_name(name.as_deref())?;
                Command::put(one(terminal)?, name, input)
            }
            Request::Keys { terminal, keys } => Command::Keys {
                keys: key_list(keys)?,
                terminal: one(terminal)?,
            },
            Request::Interrupt { terminal } => Command::Interrupt {
                terminal: one(terminal)?,
            },
            Request::Read {
                terminal,
                lines,
                all,
            } => Command::Read {
                terminal: one(terminal)?,
                scope: match (lines, all) {
                    (Some(_), true) => {
                        return Err(invalid("--lines and --all cannot be given together"));
                    }
                    (Some(lines), false) => ReadScope::Lines(*lines),
                    (None, true) => ReadScope::All,
                    (None, false) => ReadScope::Default,
                },
            },
            Request::HistoryInfo { terminal, grid } => Command::HistoryInfo {
                terminal: one(terminal)?,
                size: history_grid(grid.as_deref())?,
            },
            Request::History {
                terminal,
                grid,
                limit,
                place,
            } => Command::History {
                terminal: one(terminal)?,
                size: history_grid(grid.as_deref())?,
                fetch: history_fetch(*limit, place)?,
            },
            Request::HistoryCopy {
                terminal,
                cols,
                from,
                to,
            } => {
                let range = history_range(*cols, from, to)?;
                Command::HistoryCopy {
                    terminal: one(terminal)?,
                    cols: cols.unwrap_or(DEFAULT_HISTORY_GRID.cols),
                    range,
                }
            }
            Request::HistorySearch {
                terminal,
                query,
                regex,
                before,
                cols,
                limit,
                scan_lines,
            } => Command::HistorySearch {
                terminal: one(terminal)?,
                search: history_search(
                    query,
                    *regex,
                    before.as_deref(),
                    *cols,
                    *limit,
                    *scan_lines,
                )?,
            },
            Request::ResumeArgs { terminal, names } => {
                check_argument_names(names)?;
                Command::ResumeArgs {
                    terminal: one(terminal)?,
                    names: names.clone(),
                }
            }
            Request::Wait {
                terminal,
                idle,
                done,
                blocked,
                output,
                timeout_secs,
            } => Command::Wait {
                terminal: one(terminal)?,
                spec: wait_spec(*idle, *done, *blocked, output.as_deref(), *timeout_secs)?,
            },
            Request::MachineLs => Command::MachineLs,
            Request::MachineAdd {
                name,
                ssh,
                via,
                session,
                temporary,
                endpoints,
            } => Command::MachineAdd {
                add: MachineAdd {
                    name: name.clone(),
                    target: ssh.clone(),
                    via: via.clone(),
                    session: session.clone(),
                    temporary: *temporary,
                    endpoints: endpoints.clone(),
                },
            },
            Request::MachineRm { machine } => Command::MachineRm {
                machine: machine.clone(),
            },
            Request::MachineConnect { machine } => Command::MachineConnect {
                machine: machine.clone(),
            },
            Request::MachineRename { machine, name } => Command::MachineRename {
                machine: machine.clone(),
                name: name.clone(),
            },
            Request::Exec {
                on,
                cwd,
                env,
                timeout_secs,
                line,
                argv,
                input,
                ..
            } => {
                let mut job = exec_job(cwd, env, *timeout_secs, line, argv)?;
                job.set_input(input);
                Command::Exec {
                    on: on.clone(),
                    job,
                }
            }
            Request::FileRead {
                on,
                path,
                cwd,
                offset,
                limit,
            } => Command::FileRead {
                on: on.clone(),
                file: ReadFile {
                    path: path.clone(),
                    cwd: cwd.clone(),
                    offset: *offset,
                    limit: *limit,
                },
            },
            Request::FileEdit {
                on,
                path,
                cwd,
                old,
                new,
            } => {
                check_edit_pairs(old, new)?;
                Command::FileEdit {
                    on: on.clone(),
                    edit: EditFile {
                        path: path.clone(),
                        cwd: cwd.clone(),
                        edits: old
                            .iter()
                            .zip(new)
                            .map(|(old, new)| TextEdit {
                                old: old.clone(),
                                new: new.clone(),
                            })
                            .collect(),
                    },
                }
            }
            Request::FileWrite {
                on,
                path,
                cwd,
                replace,
                from,
                stdin,
                input,
            } => {
                // Nothing to write is not "write an empty file": that is asked for with an empty standard input.
                if from.is_none() && !*stdin {
                    return Err(invalid("give the content with --from or --stdin"));
                }
                Command::file_write(
                    on.clone(),
                    WriteFile {
                        path: path.clone(),
                        cwd: cwd.clone(),
                        replace: *replace,
                    },
                    input,
                )
            }
            Request::DocGet { on, name } => Command::DocGet {
                on: on.clone(),
                name: name.clone(),
            },
            Request::DocSet {
                on,
                name,
                version,
                value,
                stdin,
                input,
            } => {
                // The value is JSON text from the command line or from the standard input; either way it must be
                // JSON, so a typing mistake is refused here and not stored as a string by accident.
                let value = if *stdin {
                    piped_document(input)?
                } else {
                    document_value(value.as_deref().unwrap_or_default())?
                };
                Command::DocSet {
                    on: on.clone(),
                    name: name.clone(),
                    version: *version,
                    value,
                }
            }
            Request::Layout(request) => Command::Layout {
                action: match request {
                    LayoutRequest::Split {
                        anchor,
                        place,
                        ratio,
                    } => LayoutAction::Split {
                        anchor: one(anchor)?,
                        placement: place.placement(ratio.map(checked_ratio).transpose()?),
                    },
                    LayoutRequest::Move {
                        terminal,
                        anchor,
                        place,
                        ratio,
                    } => LayoutAction::Move {
                        terminal: one(terminal)?,
                        anchor: one(anchor)?,
                        placement: place.placement(ratio.map(checked_ratio).transpose()?),
                    },
                    LayoutRequest::Swap { first, second } => LayoutAction::Swap {
                        first: one(first)?,
                        second: one(second)?,
                    },
                    LayoutRequest::Resize {
                        before,
                        after,
                        along,
                        ratio,
                    } => LayoutAction::Resize {
                        before: one(before)?,
                        after: one(after)?,
                        axis: match along {
                            Along::Horizontal => Axis::Horizontal,
                            Along::Vertical => Axis::Vertical,
                        },
                        ratio: checked_ratio(*ratio)?,
                    },
                    LayoutRequest::NewWindow { terminal } => LayoutAction::NewWindow {
                        terminal: one(terminal)?,
                    },
                },
            },
        })
    }
}

/// The terminals a command acts on: one for most commands, several for a change of the arrangement, none for the
/// commands that name no terminal.
// TEST:term[a_layout_change_needs_every_terminal_to_be_ours]
fn targets(command: &Command) -> Vec<&Terminal> {
    match command {
        Command::Layout { action } => action.terminals(),
        Command::Get { terminal }
        | Command::Kill { terminal }
        | Command::Rm { terminal }
        | Command::Label { terminal, .. }
        | Command::Keep { terminal, .. }
        | Command::Send { terminal, .. }
        | Command::Keys { terminal, .. }
        | Command::Interrupt { terminal }
        | Command::Put { terminal, .. }
        | Command::Read { terminal, .. }
        | Command::HistoryInfo { terminal, .. }
        | Command::History { terminal, .. }
        | Command::HistoryCopy { terminal, .. }
        | Command::HistorySearch { terminal, .. }
        | Command::ResumeArgs { terminal, .. }
        | Command::Wait { terminal, .. } => vec![terminal],
        _ => Vec::new(),
    }
}

/// Tells whether a command that changes something is let through without asking who made what it touches.
///
/// A new terminal and a new machine are ours by definition. A program run beside the terminals touches none of them,
/// and a connection saved with `--write` is the person's permission to change what it reaches (D38). A document write
/// touches neither; its own guard is the version the person must name (D39). [`allow`] and the decision whether
/// `made.json` has to be read at all ([`run`]) both ask this one function, so they cannot disagree.
///
/// * `name` - the command.
///
/// Returns `true` when the command is not held to the list of what this tool made.
// TEST:term[a_change_needs_a_terminal_this_tool_made, a_machine_change_needs_a_machine_this_tool_added, the_commands_that_are_let_through_are_the_ones_that_make_something_new]
// TEST:term[read_only_and_forced_commands_bypass_broken_made_file]
fn ownership_exempt(name: CommandName) -> bool {
    matches!(
        name,
        CommandName::Run
            | CommandName::MachineAdd
            | CommandName::Exec
            | CommandName::DocSet
            | CommandName::FileEdit
            | CommandName::FileWrite
    )
}

/// Decides whether a command may go to the backend (design D30 (6)).
///
/// * `chosen` - the backend and how it was chosen.
/// * `mark` - reads the `dgr.made` label of a terminal, or `None` for a backend without labels (Rex).
/// * `command` - the command.
/// * `force` - the person allowed a change to a terminal or machine this tool did not make.
/// * `made` - the terminals and machines this tool made.
///
/// Returns `Ok` when it may, otherwise an error that asks the person to change the request and says how.
// TEST:term[a_saved_connection_is_read_only_until_it_is_saved_with_write, a_change_needs_a_terminal_this_tool_made, a_reused_id_is_not_taken_for_ours, a_machine_change_needs_a_machine_this_tool_added]
pub fn allow(
    chosen: &Chosen,
    mark: Option<MadeMark>,
    command: &Command,
    force: bool,
    made: &Made,
) -> Result<(), Error> {
    if !command.name().changes() {
        return Ok(());
    }
    if !chosen.writable {
        let name = chosen.connection.as_deref().unwrap_or("name");
        return Err(invalid(format!(
            "the saved connection `{name}` is read-only; save it again with `dgrs use {name} --write`"
        )));
    }
    if ownership_exempt(command.name()) {
        return Ok(());
    }
    // A machine is ours when this tool added it. `run` has already turned the typed name into the machine's id, so
    // an id this tool never recorded is somebody else's machine, even when a name looks the same.
    if let Command::MachineRm { machine }
    | Command::MachineConnect { machine }
    | Command::MachineRename { machine, .. } = command
    {
        return if force || made.contains_machine(&chosen.key, machine) {
            Ok(())
        } else {
            Err(invalid(format!(
                "the machine {machine} was not added by this tool; add --force to change it anyway"
            )))
        };
    }
    let terminals = targets(command);
    if terminals.is_empty() {
        // A command this check does not know changes something it cannot see: refuse until it has been looked at.
        return if force {
            Ok(())
        } else {
            Err(invalid(
                "this command is not covered by the safety check; add --force to run it anyway",
            ))
        };
    }
    if force {
        return Ok(());
    }
    // Every terminal the command names must be ours: a swap or a move changes the place of both, and a split or a new
    // window changes the arrangement of the window the named terminal is in.
    for terminal in terminals {
        let not_ours = || {
            invalid(format!(
                "{terminal} was not made by this tool; add --force to change it anyway"
            ))
        };
        if !made.contains(&chosen.key, &terminal.to_string()) {
            return Err(not_ours());
        }
        // herdr-core reuses short ids after a restart: the terminal must carry the label this tool put on it.
        if let Some(mark) = mark {
            match mark(terminal) {
                Ok(label) => {
                    if label.as_deref() != Some(MADE_LABEL.1) {
                        return Err(not_ours());
                    }
                }
                // The command itself reports a terminal that is gone.
                Err(error) if error.kind == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

/// What running a command gave.
#[derive(Debug)]
pub struct Done {
    /// What to print.
    pub envelope: Envelope,
    /// Things the person should know that did not change the result (for example that the list of made terminals could
    /// not be written). They go to standard error.
    pub warnings: Vec<String>,
}

/// Runs one command on an open connection and makes the envelope.
///
/// * `chosen` - the backend and how it was chosen.
/// * `terminals` - the open connection.
/// * `request` - what the person typed.
/// * `force` - the person allowed a change to a terminal this tool did not make.
/// * `dir` - the folder of the saved files, where the made terminals are noted.
///
/// Returns the envelope (also when the command failed: its `error` is the library's) and the warnings.
// TEST:live_terminals[every_command_runs_through_the_tool_on_both_backends]
pub fn run(
    chosen: &Chosen,
    terminals: &dyn Terminals,
    request: &Request,
    force: bool,
    dir: &Path,
) -> Done {
    let info = terminals.info();
    let backend = BackendRef {
        kind: info.kind,
        version: Some(info.version.clone()),
        transport: terminals.route().transport.to_owned(),
        connection: chosen.connection.clone(),
    };
    let mut warnings = Vec::new();
    let mut name = match request {
        Request::Ls => CommandName::Ls,
        Request::Get { .. } => CommandName::Get,
        Request::Run { .. } => CommandName::Run,
        Request::Kill { .. } => CommandName::Kill,
        Request::Rm { .. } => CommandName::Rm,
        Request::Label { .. } => CommandName::Label,
        Request::Keep { .. } => CommandName::Keep,
        Request::Send { .. } => CommandName::Send,
        Request::Put { .. } => CommandName::Put,
        Request::Keys { .. } => CommandName::Keys,
        Request::Interrupt { .. } => CommandName::Interrupt,
        Request::Read { .. } => CommandName::Read,
        Request::HistoryInfo { .. } => CommandName::HistoryInfo,
        Request::History { .. } => CommandName::History,
        Request::HistoryCopy { .. } => CommandName::HistoryCopy,
        Request::HistorySearch { .. } => CommandName::HistorySearch,
        Request::ResumeArgs { .. } => CommandName::ResumeArgs,
        Request::Wait { .. } => CommandName::Wait,
        Request::Layout(_) => CommandName::Layout,
        Request::MachineLs => CommandName::MachineLs,
        Request::MachineAdd { .. } => CommandName::MachineAdd,
        Request::MachineRm { .. } => CommandName::MachineRm,
        Request::MachineConnect { .. } => CommandName::MachineConnect,
        Request::MachineRename { .. } => CommandName::MachineRename,
        Request::Exec { .. } => CommandName::Exec,
        Request::FileRead { .. } => CommandName::FileRead,
        Request::FileEdit { .. } => CommandName::FileEdit,
        Request::FileWrite { .. } => CommandName::FileWrite,
        Request::DocGet { .. } => CommandName::DocGet,
        Request::DocSet { .. } => CommandName::DocSet,
    };
    let outcome = (|| -> Result<Reply, Error> {
        let parse = |text: &str| terminals.terminal(text);
        let mut command = request.to_command(&parse)?;
        name = command.name();
        // Only load `made.json` when the ownership check will actually read it: a damaged record must not block
        // read-only commands, `--force` commands, or changes that do not check ownership.
        let needs_made = terminals.supports(name)
            && name.changes()
            && chosen.writable
            && !force
            && !ownership_exempt(name);
        let made = if needs_made {
            Made::load(dir)?
        } else {
            Made::default()
        };
        let read_mark = |terminal: &Terminal| {
            terminals
                .get(terminal, call())
                .map(|entry| entry.pane.labels.get(MADE_LABEL.0).cloned())
        };
        let mark: Option<MadeMark> = terminals
            .supports(CommandName::Label)
            .then_some(&read_mark as MadeMark);
        // A command the backend cannot do is reported as that: asking for `--force` first would send the person to a
        // second failure. The backend's own refusal (`Unsupported`, exit status 3) comes from `execute` below.
        if terminals.supports(name) {
            // A machine is named by what the person typed; the safety check needs its id. A read-only connection is
            // refused by `allow` before anything is looked up, and a machine nobody has fails here, as the command
            // itself would.
            if chosen.writable {
                resolve_machine(&mut command, terminals)?;
            }
            allow(chosen, mark, &command, force, &made)?;
        }
        // On a backend that has labels, a terminal this tool starts is marked, so the mark can be checked later.
        if let Command::Run { options } = &mut command
            && terminals.supports(CommandName::Label)
        {
            options
                .labels
                .push((MADE_LABEL.0.to_owned(), MADE_LABEL.1.to_owned()));
        }
        // A program may run for minutes and a machine may need time to be dialled: the command says how long it needs,
        // otherwise the tool's usual step would cut the call and lose an answer that cannot be asked for again.
        let deadline = command
            .deadline()
            .map_or_else(call, dogr_shell::CallOptions::with_timeout);
        let reply = terminals.execute(&command, deadline)?;
        if let Err(error) = note(chosen, &command, &reply, dir) {
            warnings.push(format!(
                "the command worked, but the list of terminals and machines made by this tool could not be updated: {error}"
            ));
        }
        Ok(reply)
    })();
    Done {
        envelope: Envelope::new(backend, name, outcome),
        warnings,
    }
}

/// Puts the id of the machine a command names in place of the text the person typed.
///
/// Only `machine rm`, `machine connect` and `machine rename` name an existing machine; any other command is left
/// alone. The library finds
/// a machine by id before name, so the command still means the same machine when it is run.
///
/// * `command` - the command; its machine text is replaced.
/// * `terminals` - the open connection, whose list is read.
///
/// # Errors
/// What [`find_machine`] says (not found, the backend's own host, an empty text) and the errors of the list.
// TEST:live_terminals[machines_are_added_connected_and_removed_through_the_tool]
fn resolve_machine(command: &mut Command, terminals: &dyn Terminals) -> Result<(), Error> {
    let (Command::MachineRm { machine }
    | Command::MachineConnect { machine }
    | Command::MachineRename { machine, .. }) = command
    else {
        return Ok(());
    };
    let list = terminals.machines(call())?;
    *machine = find_machine(&list, machine)?.id.clone();
    Ok(())
}

/// Keeps the list of made terminals and machines in step with a command that worked.
///
/// * `chosen` - the backend.
/// * `command` - the command that ran.
/// * `reply` - its answer.
/// * `dir` - the folder of the saved files.
fn note(chosen: &Chosen, command: &Command, reply: &Reply, dir: &Path) -> Result<(), Error> {
    let now = saved::now();
    match (command, reply) {
        (Command::Run { .. }, Reply::Run(terminal)) => {
            let mut made = Made::load(dir)?;
            made.record(&chosen.key, &terminal.to_string(), now);
            made.store(dir, now)
        }
        (Command::Rm { terminal }, Reply::Rm) => {
            let mut made = Made::load(dir)?;
            made.forget(&chosen.key, &terminal.to_string());
            made.store(dir, now)
        }
        // A machine this tool added is ours to remove and to connect; a removed one is forgotten.
        (Command::MachineAdd { .. }, Reply::MachineAdd(machine)) => {
            let mut made = Made::load(dir)?;
            made.record_machine(&chosen.key, &machine.id, now);
            made.store(dir, now)
        }
        (Command::MachineRm { machine }, Reply::MachineRm) => {
            let mut made = Made::load(dir)?;
            made.forget_machine(&chosen.key, machine);
            made.store(dir, now)
        }
        // A rename keeps the machine ours. When a backend gave it another id with the new name, the record follows it;
        // a machine that was renamed with `--force` was never ours and stays somebody else's.
        (Command::MachineRename { machine, .. }, Reply::MachineRename(renamed)) => {
            let mut made = Made::load(dir)?;
            if renamed.id != *machine && made.contains_machine(&chosen.key, machine) {
                made.forget_machine(&chosen.key, machine);
                made.record_machine(&chosen.key, &renamed.id, now);
                made.store(dir, now)
            } else {
                Ok(())
            }
        }
        // A split or a new window starts a terminal; it is ours as much as one `run` starts.
        (Command::Layout { .. }, Reply::Layout(result)) => match result.started() {
            Some(terminal) => {
                let mut made = Made::load(dir)?;
                made.record(&chosen.key, &terminal.to_string(), now);
                made.store(dir, now)
            }
            None => Ok(()),
        },
        _ => Ok(()),
    }
}

/// The exit status a failed command gives: 2 when the person must change the request, 3 when the backend cannot do
/// it, 1 for everything else (a backend, connection or file error).
///
/// * `error` - the error.
// TEST:term[exit_statuses_follow_the_error]
pub fn exit_code(error: &Error) -> u8 {
    if error.action == Some(ActionRequired::InvalidInput) {
        2
    } else if error.kind == ErrorKind::Unsupported {
        3
    } else {
        1
    }
}

/// The exit status of a command that worked: 0, except 4 for a wait that ended because its time ran out, so that a
/// script can tell "it happened" from "it did not happen yet" without reading the answer.
///
/// * `reply` - the answer.
// TEST:term[a_wait_that_ran_out_of_time_has_status_4]
pub fn reply_status(reply: &Reply) -> u8 {
    match reply {
        Reply::Wait(outcome) if outcome.reason == WaitReason::Timeout => EXIT_TIMEOUT,
        // The command worked and the program did not: its own failure is an answer, told apart from the tool's.
        Reply::Exec(outcome) if !outcome.success() => EXIT_PROGRAM_FAILED,
        _ => 0,
    }
}

/// The exit status of a wait that ran out of time.
pub const EXIT_TIMEOUT: u8 = 4;

/// The exit status of an `exec` whose program ended with a failing code, a signal or its time limit.
pub const EXIT_PROGRAM_FAILED: u8 = 5;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved::{SavedConnection, SavedKind};
    use dogr_shell::Origin;
    use dogr_shell::commands::{MachineEntry, WaitOutcome};

    /// A Rex terminal address in the text form `<session>/<block>`, read the way the backend reads it.
    fn parse(text: &str) -> Result<Terminal, Error> {
        match text.split_once('/') {
            Some((session, block)) => Ok(Terminal::Rex {
                session: session.to_owned(),
                block: block.to_owned(),
            }),
            None => Err(invalid(format!("not an address: {text}"))),
        }
    }

    /// A saved Rex connection with an address nobody listens on.
    fn connection(write: bool) -> SavedConnection {
        SavedConnection {
            kind: SavedKind::Rex,
            address: "unix:///tmp/dgr-term-test.sock".to_owned(),
            ssh_config: None,
            ssh_identity: None,
            write,
        }
    }

    /// The backend of a saved connection.
    fn chosen(write: bool) -> Chosen {
        let mut saved = Saved::default();
        saved.save("lab", connection(write)).unwrap();
        choose(None, SshFlags::default(), None, &saved)
            .unwrap()
            .unwrap()
    }

    /// The flag wins over the variable, the variable over the saved current one, and nothing named means `None`.
    // TEST:term[a_command_takes_its_backend_from_the_flag_then_the_variable_then_the_saved_one]
    #[test]
    fn a_command_takes_its_backend_from_the_flag_then_the_variable_then_the_saved_one() {
        let mut saved = Saved::default();
        assert_eq!(
            choose(None, SshFlags::default(), None, &saved).unwrap(),
            None
        );
        saved.save("current", connection(false)).unwrap();
        let mut other = connection(true);
        other.address = "unix:///tmp/dgr-term-other.sock".to_owned();
        saved.save("other", other).unwrap();
        saved.select("current").unwrap();
        // The saved current connection.
        let chosen = choose(None, SshFlags::default(), None, &saved)
            .unwrap()
            .unwrap();
        assert_eq!(chosen.connection.as_deref(), Some("current"));
        assert!(!chosen.writable);
        // The variable beats it; an empty variable is as if it were not set.
        let chosen = choose(None, SshFlags::default(), Some("other"), &saved)
            .unwrap()
            .unwrap();
        assert_eq!(chosen.connection.as_deref(), Some("other"));
        assert!(chosen.writable);
        let chosen = choose(None, SshFlags::default(), Some(""), &saved)
            .unwrap()
            .unwrap();
        assert_eq!(chosen.connection.as_deref(), Some("current"));
        // A flag beats both, and an address typed on the command line is the person's own choice.
        let typed =
            Source::Rex(crate::source::parse_rex("unix:///tmp/dgr-term-flag.sock").unwrap());
        let chosen = choose(Some(typed), SshFlags::default(), Some("other"), &saved)
            .unwrap()
            .unwrap();
        assert_eq!(chosen.connection, None);
        assert!(chosen.writable);
        assert!(chosen.key.starts_with("rex:unix:"), "{}", chosen.key);
        // A name that was never saved is an error the person can fix.
        let error = choose(None, SshFlags::default(), Some("nope"), &saved).unwrap_err();
        assert_eq!(exit_code(&error), 2);
        assert!(error.message.contains("nope"), "{error}");
    }

    /// A stub or a world file has no terminals, and the error says what to use instead.
    // TEST:term[a_stub_has_no_terminals]
    #[test]
    fn a_stub_has_no_terminals() {
        let error = choose(
            Some(Source::Stub(crate::source::Stub::Herdr)),
            SshFlags::default(),
            None,
            &Saved::default(),
        )
        .unwrap_err();
        assert_eq!(exit_code(&error), 2);
        assert!(error.message.contains("--dogr-backend"), "{error}");
    }

    /// Without any backend the error names the three ways to choose one, and the exit status is 2.
    // TEST:term[a_terminal_command_with_no_backend_is_refused]
    #[test]
    fn a_terminal_command_with_no_backend_is_refused() {
        let error = no_backend();
        assert_eq!(exit_code(&error), 2);
        for word in ["--herdr", "--rex", "-c", "DGRS_BACKEND", "dgrs use"] {
            assert!(error.message.contains(word), "{word}: {error}");
        }
    }

    /// What the person typed becomes a command: addresses are read by the backend, labels and sizes are checked.
    // TEST:term[a_request_becomes_a_command, a_bad_request_asks_for_a_change]
    #[test]
    fn a_request_becomes_a_command() {
        let run = Request::Run {
            argv: vec!["sleep".into(), "9".into()],
            cwd: Some("/work".into()),
            labels: vec!["a=b".into(), "empty=".into()],
            keep: true,
            size: Some("90x25".into()),
        };
        let Command::Run { options } = run.to_command(&parse).unwrap() else {
            panic!("a run request is a run command");
        };
        assert_eq!(options.argv, ["sleep", "9"]);
        assert_eq!(options.cwd.as_deref(), Some("/work"));
        assert_eq!(
            options.labels,
            [("a".into(), "b".into()), ("empty".into(), String::new())]
        );
        assert!(options.keep);
        assert_eq!(options.size.map(|s| (s.cols, s.rows)), Some((90, 25)));
        let kill = Request::Kill {
            terminal: "s/b".into(),
        };
        assert_eq!(kill.to_command(&parse).unwrap().name(), CommandName::Kill);
        let keys = Request::Keys {
            terminal: "s/b".into(),
            keys: vec!["ctrl+c".into(), "enter".into()],
        };
        let Command::Keys { keys, .. } = keys.to_command(&parse).unwrap() else {
            panic!("a keys request is a keys command");
        };
        assert_eq!(keys.len(), 2);
    }

    /// The four history requests become the commands the library runs, with the grid, the page and the places read as
    /// the pages print them, and each refuses what the backend would refuse before any call is made.
    // TEST:term[a_history_request_becomes_a_command]
    #[test]
    fn a_history_request_becomes_a_command() {
        // Without a grid the counts are made at 80x24.
        let Command::HistoryInfo { size, .. } = (Request::HistoryInfo {
            terminal: "s/b".into(),
            grid: None,
        })
        .to_command(&parse)
        .unwrap() else {
            panic!("a history-info request is a history_info command");
        };
        assert_eq!((size.cols, size.rows), (80, 24));
        // A page: the newest rows by default, a place when one is named, the limit passed on.
        let page = |place: HistoryPlace, limit: Option<u32>| {
            let command = Request::History {
                terminal: "s/b".into(),
                grid: Some("100x30".into()),
                limit,
                place,
            }
            .to_command(&parse)
            .unwrap();
            let Command::History { size, fetch, .. } = command else {
                panic!("a history request is a history command");
            };
            assert_eq!((size.cols, size.rows), (100, 30));
            fetch
        };
        let newest = page(HistoryPlace::Newest, None);
        assert_eq!(newest.target, HistoryTarget::newest());
        assert_eq!(newest.limit, None);
        assert_eq!(
            page(HistoryPlace::Up(40), Some(512)).target,
            HistoryTarget::Tail {
                scroll_up: Some(40),
                scroll_cols: None
            }
        );
        assert_eq!(
            page(HistoryPlace::Before("1200.2".into()), Some(1)).target,
            HistoryTarget::Before(HistoryAnchor {
                seq: 1200,
                sub_wrap: 2
            })
        );
        assert_eq!(
            page(HistoryPlace::After("7".into()), None).target,
            HistoryTarget::After(HistoryAnchor {
                seq: 7,
                sub_wrap: 0
            })
        );
        assert_eq!(
            page(HistoryPlace::Around("9.1".into()), None).target,
            HistoryTarget::Around(HistoryAround::Anchor(HistoryAnchor {
                seq: 9,
                sub_wrap: 1
            }))
        );
        assert_eq!(
            page(HistoryPlace::Row(33), None).target,
            HistoryTarget::Around(HistoryAround::VisualRow(33))
        );
        // A copy counts at 80 columns unless told, and keeps both cells.
        let Command::HistoryCopy { cols, range, .. } = (Request::HistoryCopy {
            terminal: "s/b".into(),
            cols: None,
            from: "5.1:3".into(),
            to: "6:0".into(),
        })
        .to_command(&parse)
        .unwrap() else {
            panic!("a history-copy request is a history_copy command");
        };
        assert_eq!(cols, 80);
        assert_eq!(
            range,
            HistoryRange {
                start: HistoryAnchor {
                    seq: 5,
                    sub_wrap: 1
                },
                start_col: 3,
                end: HistoryAnchor {
                    seq: 6,
                    sub_wrap: 0
                },
                end_col: 0,
            }
        );
        // A search keeps its text and moves `SEQ:BYTE` into the library's cursor.
        let Command::HistorySearch { search, .. } = (Request::HistorySearch {
            terminal: "s/b".into(),
            query: "error".into(),
            regex: true,
            before: Some("120:44".into()),
            cols: Some(100),
            limit: Some(0),
            scan_lines: Some(5000),
        })
        .to_command(&parse)
        .unwrap() else {
            panic!("a history-search request is a history_search command");
        };
        assert_eq!(search.query, "error");
        assert!(search.regex, "--regex reaches the library's search");
        assert_eq!(
            search.before,
            Some(HistoryCursor {
                seq: 120,
                byte_offset: 44
            })
        );
        assert_eq!(
            (search.cols, search.limit, search.scan_lines),
            (Some(100), Some(0), Some(5000))
        );
        // What the backend would refuse is refused here, with exit status 2.
        let bad = |request: Request| {
            let error = request.to_command(&parse).unwrap_err();
            assert_eq!(exit_code(&error), 2, "{error}");
        };
        let history =
            |grid: Option<&str>, limit: Option<u32>, place: HistoryPlace| Request::History {
                terminal: "s/b".into(),
                grid: grid.map(str::to_owned),
                limit,
                place,
            };
        bad(history(Some("wide"), None, HistoryPlace::Newest));
        bad(history(None, Some(0), HistoryPlace::Newest));
        bad(history(None, Some(513), HistoryPlace::Newest));
        bad(history(None, None, HistoryPlace::Before("x".into())));
        bad(Request::HistoryInfo {
            terminal: "nowhere".into(),
            grid: None,
        });
        let copy = |cols: Option<u16>, from: &str, to: &str| Request::HistoryCopy {
            terminal: "s/b".into(),
            cols,
            from: from.into(),
            to: to.into(),
        };
        bad(copy(Some(0), "1:0", "1:1"));
        bad(copy(None, "1", "1:1"));
        bad(copy(None, "1:0", "1:x"));
        let search = |query: &str, before: Option<&str>, cols: Option<u16>, limit, scan| {
            Request::HistorySearch {
                terminal: "s/b".into(),
                query: query.into(),
                regex: false,
                before: before.map(str::to_owned),
                cols,
                limit,
                scan_lines: scan,
            }
        };
        bad(search("", None, None, None, None));
        bad(search(&"x".repeat(1025), None, None, None, None));
        bad(search("a", Some("12"), None, None, None));
        bad(search("a", None, Some(0), None, None));
        bad(search("a", None, None, Some(1001), None));
        bad(search("a", None, None, None, Some(0)));
    }

    /// A place is written as the pages print it: `SEQ` or `SEQ.SUB`, a cell as `SEQ[.SUB]:COL`, a search place as
    /// `SEQ:BYTE`; anything else says what to write.
    // TEST:term[history_places_are_read_as_the_pages_print_them]
    #[test]
    fn history_places_are_read_as_the_pages_print_them() {
        assert_eq!(
            parse_anchor("1200").unwrap(),
            HistoryAnchor {
                seq: 1200,
                sub_wrap: 0
            }
        );
        assert_eq!(
            parse_anchor("1200.3").unwrap(),
            HistoryAnchor {
                seq: 1200,
                sub_wrap: 3
            }
        );
        for text in ["", ".1", "1.", "1.2.3", "-1", "a.b", "1:2"] {
            let error = parse_anchor(text).unwrap_err();
            assert_eq!(exit_code(&error), 2, "{text}");
            assert!(error.message.contains("SEQ.SUB"), "{text}: {error}");
        }
        assert_eq!(
            parse_cell("4.2:17").unwrap(),
            (
                HistoryAnchor {
                    seq: 4,
                    sub_wrap: 2
                },
                17
            )
        );
        for text in ["4.2", "4.2:", ":3", "4:99999", "4:-1"] {
            let error = parse_cell(text).unwrap_err();
            assert_eq!(exit_code(&error), 2, "{text}");
            assert!(error.message.contains("SEQ[.SUB]:COL"), "{text}: {error}");
        }
        assert_eq!(
            parse_cursor("12:34").unwrap(),
            HistoryCursor {
                seq: 12,
                byte_offset: 34
            }
        );
        for text in ["12", "12:", ":3", "12:3:4", "a:b"] {
            let error = parse_cursor(text).unwrap_err();
            assert_eq!(exit_code(&error), 2, "{text}");
            assert!(error.message.contains("SEQ:BYTE"), "{text}: {error}");
        }
    }

    /// The four machine requests keep what was typed, and each is a change that no terminal is named in.
    // TEST:term[machine_requests_keep_what_was_typed]
    #[test]
    fn machine_requests_keep_what_was_typed() {
        let add = Request::MachineAdd {
            name: Some("lab".into()),
            ssh: Some("me@lab".into()),
            via: None,
            session: Some("work".into()),
            temporary: true,
            endpoints: vec!["lab.example.test".into()],
        };
        assert_eq!(
            add.to_command(&parse).unwrap(),
            Command::MachineAdd {
                add: MachineAdd {
                    name: Some("lab".into()),
                    target: Some("me@lab".into()),
                    via: None,
                    session: Some("work".into()),
                    temporary: true,
                    endpoints: vec!["lab.example.test".into()],
                }
            }
        );
        let rm = Request::MachineRm {
            machine: "lab".into(),
        };
        let connect = Request::MachineConnect {
            machine: "lab".into(),
        };
        assert_eq!(
            rm.to_command(&parse).unwrap(),
            Command::MachineRm {
                machine: "lab".into()
            }
        );
        assert_eq!(
            connect.to_command(&parse).unwrap(),
            Command::MachineConnect {
                machine: "lab".into()
            }
        );
        let rename = Request::MachineRename {
            machine: "lab".into(),
            name: "shelf".into(),
        };
        assert_eq!(
            rename.to_command(&parse).unwrap(),
            Command::MachineRename {
                machine: "lab".into(),
                name: "shelf".into()
            }
        );
        for request in [add, rm, connect, rename] {
            let command = request.to_command(&parse).unwrap();
            assert!(command.name().changes(), "{command:?}");
            assert!(targets(&command).is_empty(), "{command:?}");
        }
    }

    /// An added machine is ours at once; a machine this tool did not add needs `--force` to be removed, connected or
    /// renamed, whatever its name; a read-only connection allows none of the four.
    // TEST:term[a_machine_change_needs_a_machine_this_tool_added]
    #[test]
    fn a_machine_change_needs_a_machine_this_tool_added() {
        let ours = chosen(true);
        let add = Command::MachineAdd {
            add: MachineAdd::default(),
        };
        let rm = |id: &str| Command::MachineRm { machine: id.into() };
        let connect = |id: &str| Command::MachineConnect { machine: id.into() };
        let rename = |id: &str| Command::MachineRename {
            machine: id.into(),
            name: "shelf".into(),
        };
        let mut made = Made::default();
        assert!(allow(&ours, None, &add, false, &made).is_ok());

        for command in [rm("box-id"), connect("box-id"), rename("box-id")] {
            let error = allow(&ours, None, &command, false, &made).unwrap_err();
            assert_eq!(exit_code(&error), 2);
            assert!(error.message.contains("--force"), "{error}");
            assert!(allow(&ours, None, &command, true, &made).is_ok());
        }
        // Once this tool added it, no force is needed, but another id is still somebody else's, and so is the same id
        // on another backend.
        made.record_machine(&ours.key, "box-id", 1);
        assert!(allow(&ours, None, &rm("box-id"), false, &made).is_ok());
        assert!(allow(&ours, None, &connect("box-id"), false, &made).is_ok());
        assert!(allow(&ours, None, &rename("box-id"), false, &made).is_ok());
        assert!(allow(&ours, None, &rm("other-id"), false, &made).is_err());
        assert!(allow(&ours, None, &rename("other-id"), false, &made).is_err());
        made.forget_machine(&ours.key, "box-id");
        assert!(allow(&ours, None, &rm("box-id"), false, &made).is_err());

        let read_only = chosen(false);
        for command in [add, rm("box-id"), connect("box-id"), rename("box-id")] {
            let error = allow(&read_only, None, &command, true, &made).unwrap_err();
            assert!(error.message.contains("--write"), "{error}");
        }
    }

    /// A document write is JSON from the line or from the standard input, names the version that was read, and is a
    /// changing command that needs the write permission but no machine of ours.
    // TEST:term[a_document_write_becomes_a_command]
    #[test]
    fn a_document_write_becomes_a_command() {
        let set = |value: Option<&str>, stdin: bool, input: &[u8]| {
            Request::DocSet {
                on: Some("box".into()),
                name: "notes".into(),
                version: 3,
                value: value.map(str::to_owned),
                stdin,
                input: input.to_vec(),
            }
            .to_command(&parse)
        };
        // A value typed on the line and one read from the standard input give the same command.
        let from_line = set(Some(r#"{"a":[1,2]}"#), false, b"").unwrap();
        let from_stdin = set(None, true, br#" {"a": [1, 2]} "#).unwrap();
        assert_eq!(from_line, from_stdin);
        let Command::DocSet {
            on,
            name,
            version,
            value,
        } = from_line.clone()
        else {
            panic!("a document write is a doc set command");
        };
        assert_eq!(on.as_deref(), Some("box"));
        assert_eq!((name.as_str(), version), ("notes", 3));
        assert_eq!(value, serde_json::json!({"a": [1, 2]}));
        // A string needs its quotes, so a typing mistake is not stored as text by accident; a `null` is JSON, and the
        // library (not this tool) refuses it.
        assert!(set(Some("plain words"), false, b"").is_err());
        assert!(set(Some(""), false, b"").is_err());
        assert!(set(None, true, b"").is_err());
        assert!(set(None, true, &[0xff, 0xfe]).is_err());
        let error = set(Some("{oops"), false, b"").unwrap_err();
        assert_eq!(exit_code(&error), 2, "{error}");
        assert!(set(Some("null"), false, b"").is_ok());

        // It changes something, so a read-only connection refuses it; a writable one does not ask for `--force` or for
        // a machine of ours, because no machine or terminal is changed (D39).
        assert!(from_line.name().changes());
        let made = Made::default();
        let error = allow(&chosen(false), None, &from_line, false, &made).unwrap_err();
        assert!(error.message.contains("--write"), "{error}");
        assert!(allow(&chosen(true), None, &from_line, false, &made).is_ok());
    }

    /// A file edit pairs its old and new texts by place, keeps what was typed (an empty new text deletes), refuses
    /// a line whose counts differ, and is a change that needs the write permission but no terminal or machine of ours.
    // TEST:term[a_file_edit_becomes_a_command]
    #[test]
    fn a_file_edit_becomes_a_command() {
        let edit = |old: &[&str], new: &[&str]| {
            Request::FileEdit {
                on: Some("box".into()),
                path: "notes.txt".into(),
                cwd: Some("/srv".into()),
                old: old.iter().map(|s| (*s).to_owned()).collect(),
                new: new.iter().map(|s| (*s).to_owned()).collect(),
            }
            .to_command(&parse)
        };
        let command = edit(&["a", "gone\n"], &["b", ""]).unwrap();
        assert_eq!(
            command,
            Command::FileEdit {
                on: Some("box".into()),
                edit: EditFile {
                    path: "notes.txt".into(),
                    cwd: Some("/srv".into()),
                    edits: vec![
                        TextEdit {
                            old: "a".into(),
                            new: "b".into()
                        },
                        TextEdit {
                            old: "gone\n".into(),
                            new: String::new()
                        },
                    ],
                },
            }
        );
        // A different count, or nothing to replace, is a mistake of the line (status 2), not an edit.
        for (old, new) in [
            (vec!["a", "b"], vec!["c"]),
            (vec!["a"], vec![]),
            (vec![], vec![]),
        ] {
            let error = edit(&old, &new).unwrap_err();
            assert_eq!(exit_code(&error), 2, "{error}");
            assert!(
                error.message.contains("every --old needs its --new"),
                "{error}"
            );
        }
        // It changes something: a read-only connection refuses it, a writable one does not ask for `--force`.
        assert!(command.name().changes());
        let made = Made::default();
        let error = allow(&chosen(false), None, &command, false, &made).unwrap_err();
        assert!(error.message.contains("--write"), "{error}");
        assert!(allow(&chosen(true), None, &command, false, &made).is_ok());
    }

    /// A file write carries the bytes the caller read, keeps `--replace` off unless it was given, is refused when
    /// no content was asked for, and is a change that needs the write permission but no terminal or machine of ours.
    // TEST:term[a_file_write_becomes_a_command]
    #[test]
    fn a_file_write_becomes_a_command() {
        let write = |replace: bool, from: Option<&str>, stdin: bool| {
            Request::FileWrite {
                on: Some("box".into()),
                path: "out.bin".into(),
                cwd: Some("/srv".into()),
                replace,
                from: from.map(str::to_owned),
                stdin,
                input: vec![0, 255, 10],
            }
            .to_command(&parse)
        };
        let command = write(false, None, true).unwrap();
        assert_eq!(
            command,
            Command::file_write(
                Some("box".into()),
                WriteFile {
                    path: "out.bin".into(),
                    cwd: Some("/srv".into()),
                    replace: false,
                },
                &[0, 255, 10],
            )
        );
        // The content may come from a file of this computer too, and `--replace` is kept as typed.
        let from_file = write(true, Some("local.bin"), false).unwrap();
        assert!(matches!(&from_file, Command::FileWrite { file, .. } if file.replace));
        // No place for the content is a mistake of the line (status 2): nothing is invented, not even an empty file.
        let error = write(false, None, false).unwrap_err();
        assert_eq!(exit_code(&error), 2, "{error}");
        assert!(error.message.contains("--from or --stdin"), "{error}");
        // It changes something: a read-only connection refuses it, a writable one does not ask for `--force`.
        assert!(command.name().changes());
        let made = Made::default();
        let error = allow(&chosen(false), None, &command, false, &made).unwrap_err();
        assert!(error.message.contains("--write"), "{error}");
        assert!(allow(&chosen(true), None, &command, false, &made).is_ok());
    }

    /// A rename keeps a machine of this tool's ours: the record follows an id the backend changed, stays when the id
    /// is the same, and a machine renamed with `--force` is not taken as ours.
    // TEST:term[a_rename_keeps_the_record_of_a_machine_ours]
    #[test]
    fn a_rename_keeps_the_record_of_a_machine_ours() {
        let dir = std::env::temp_dir().join(format!("dgr-term-note-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ours = chosen(true);
        let entry = |id: &str, name: &str| MachineEntry {
            id: id.into(),
            name: name.into(),
            host: None,
            origin: Origin::Proxied,
            route: None,
            endpoints: Vec::new(),
            link: None,
            link_detail: None,
            version: None,
            temporary: false,
        };
        let rename = |id: &str| Command::MachineRename {
            machine: id.into(),
            name: "shelf".into(),
        };
        let mut made = Made::default();
        made.record_machine(&ours.key, "box-id", 1);
        made.store(&dir, 1).unwrap();

        // The same id: nothing moves. Another id: the record follows it.
        note(
            &ours,
            &rename("box-id"),
            &Reply::MachineRename(entry("box-id", "shelf")),
            &dir,
        )
        .unwrap();
        let kept = Made::load(&dir).unwrap();
        assert!(kept.contains_machine(&ours.key, "box-id"));
        note(
            &ours,
            &rename("box-id"),
            &Reply::MachineRename(entry("shelf-id", "shelf")),
            &dir,
        )
        .unwrap();
        let moved = Made::load(&dir).unwrap();
        assert!(!moved.contains_machine(&ours.key, "box-id"));
        assert!(moved.contains_machine(&ours.key, "shelf-id"));
        // A machine this tool never added, renamed by force, does not become ours.
        note(
            &ours,
            &rename("theirs"),
            &Reply::MachineRename(entry("theirs-2", "shelf")),
            &dir,
        )
        .unwrap();
        let theirs = Made::load(&dir).unwrap();
        assert!(!theirs.contains_machine(&ours.key, "theirs-2"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The machine list, a file read and a document read keep what was typed, name no terminal, and change nothing:
    /// even a connection saved without `--write` may send them.
    // TEST:term[machine_file_and_document_reads_change_nothing]
    #[test]
    fn machine_file_and_document_reads_change_nothing() {
        assert_eq!(
            Request::MachineLs.to_command(&parse).unwrap(),
            Command::MachineLs
        );
        let read = Request::FileRead {
            on: Some("box".into()),
            path: "log.txt".into(),
            cwd: Some("/srv".into()),
            offset: Some(5),
            limit: Some(20),
        };
        let command = read.to_command(&parse).unwrap();
        assert_eq!(
            command,
            Command::FileRead {
                on: Some("box".into()),
                file: ReadFile {
                    path: "log.txt".into(),
                    cwd: Some("/srv".into()),
                    offset: Some(5),
                    limit: Some(20),
                },
            }
        );
        let doc = Request::DocGet {
            on: None,
            name: "notes".into(),
        };
        let doc = doc.to_command(&parse).unwrap();
        assert_eq!(
            doc,
            Command::DocGet {
                on: None,
                name: "notes".into()
            }
        );
        let made = Made::default();
        for command in [Command::MachineLs, command, doc] {
            assert!(targets(&command).is_empty(), "{command:?}");
            assert!(!command.name().changes(), "{command:?}");
            // A saved connection without `--write`, and no terminal of ours, still lets them through.
            assert!(allow(&chosen(false), None, &command, false, &made).is_ok());
        }
    }

    /// A bad address, label, size or key is an error the person must change, never a guess.
    // TEST:term[a_request_becomes_a_command, a_bad_request_asks_for_a_change]
    #[test]
    fn a_bad_request_asks_for_a_change() {
        let bad = |request: Request| {
            let error = request.to_command(&parse).unwrap_err();
            assert_eq!(exit_code(&error), 2, "{error}");
        };
        bad(Request::Get {
            terminal: "nowhere".into(),
        });
        bad(Request::Label {
            terminal: "s/b".into(),
            labels: vec!["no-equals-sign".into()],
        });
        bad(Request::Label {
            terminal: "s/b".into(),
            labels: Vec::new(),
        });
        bad(Request::Keys {
            terminal: "s/b".into(),
            keys: Vec::new(),
        });
        bad(Request::Keys {
            terminal: "s/b".into(),
            keys: vec!["not-a-real-key".into()],
        });
        bad(Request::Run {
            argv: Vec::new(),
            cwd: None,
            labels: Vec::new(),
            keep: false,
            size: Some("wide".into()),
        });
        // A share outside 0 to 1, or not a number, is refused the same way on every backend.
        for ratio in [0.0, 1.0, -0.5, 1.5, f32::NAN, f32::INFINITY] {
            bad(Request::Layout(LayoutRequest::Split {
                anchor: "s/b".into(),
                place: Place::Right,
                ratio: Some(ratio),
            }));
            bad(Request::Layout(LayoutRequest::Resize {
                before: "s/a".into(),
                after: "s/b".into(),
                along: Along::Vertical,
                ratio,
            }));
        }
    }

    /// What the command line alone can refuse is refused with no backend and no input; what needs either is not.
    // TEST:term[the_arguments_are_checked_before_any_input_is_read]
    #[test]
    fn the_arguments_are_checked_before_any_input_is_read() {
        let wait = |timeout_secs| Request::Wait {
            terminal: "s/b".into(),
            idle: false,
            done: false,
            blocked: false,
            output: None,
            timeout_secs,
        };
        let exec = |env: &[&str], timeout_secs| Request::Exec {
            on: None,
            cwd: None,
            env: env.iter().map(|pair| (*pair).to_owned()).collect(),
            timeout_secs,
            line: None,
            argv: vec!["true".into()],
            stdin: false,
            input: Vec::new(),
        };
        let doc = |value: Option<&str>, stdin| Request::DocSet {
            on: None,
            name: "notes".into(),
            version: 0,
            value: value.map(str::to_owned),
            stdin,
            input: Vec::new(),
        };
        let split = |ratio| {
            Request::Layout(LayoutRequest::Split {
                anchor: "s/a".into(),
                place: Place::Right,
                ratio,
            })
        };
        // Good arguments, and arguments that are not given, pass.
        for good in [
            wait(None),
            wait(Some(0.5)),
            wait(Some(86_400.0)),
            exec(&["A=1", "B="], Some(2.0)),
            doc(Some("{\"a\":1}"), false),
            split(None),
            split(Some(0.5)),
            Request::Ls,
        ] {
            good.check_arguments().unwrap();
        }
        // Each bad one is an error of the person's, status 2, with the same message `to_command` gives.
        for bad in [
            wait(Some(0.0)),
            wait(Some(86_401.0)),
            wait(Some(f64::NAN)),
            wait(Some(f64::INFINITY)),
            exec(&["NO_EQUALS"], None),
            exec(&["=value"], None),
            exec(&[], Some(0.0)),
            doc(Some("{"), false),
            // No value at all is not JSON either.
            doc(None, false),
            split(Some(0.0)),
            split(Some(1.0)),
            split(Some(f32::NAN)),
            split(Some(f32::INFINITY)),
        ] {
            let early = bad.check_arguments().unwrap_err();
            assert_eq!(exit_code(&early), 2, "{early}");
            let late = bad.to_command(&parse).unwrap_err();
            assert_eq!(early.to_string(), late.to_string());
        }
        // A document that comes through the standard input has not been read yet: it is checked after the read.
        doc(None, true).check_arguments().unwrap();

        // The words of a terminal command that the library's vocabulary can refuse, and what `exec` needs to run.
        let run = |labels: &[&str], size: Option<&str>| Request::Run {
            argv: Vec::new(),
            cwd: None,
            labels: labels.iter().map(|text| (*text).to_owned()).collect(),
            keep: false,
            size: size.map(str::to_owned),
        };
        let label = |labels: &[&str]| Request::Label {
            terminal: "s/b".into(),
            labels: labels.iter().map(|text| (*text).to_owned()).collect(),
        };
        let keys = |keys: &[&str]| Request::Keys {
            terminal: "s/b".into(),
            keys: keys.iter().map(|text| (*text).to_owned()).collect(),
        };
        let wait_output = |output: &str| Request::Wait {
            terminal: "s/b".into(),
            idle: false,
            done: false,
            blocked: false,
            output: Some(output.to_owned()),
            timeout_secs: Some(1.0),
        };
        let program = |argv: &[&str], line: Option<&str>| Request::Exec {
            on: None,
            cwd: None,
            env: Vec::new(),
            timeout_secs: None,
            line: line.map(str::to_owned),
            argv: argv.iter().map(|text| (*text).to_owned()).collect(),
            stdin: true,
            input: Vec::new(),
        };
        let put = |name: Option<&str>| Request::Put {
            terminal: "s/b".into(),
            file: None,
            stdin: true,
            name: name.map(str::to_owned),
            input: Vec::new(),
        };
        for good in [
            run(&[], None),
            run(&["a=b", "c="], Some("100x30")),
            label(&["k=v", "gone="]),
            keys(&["ctrl+c", "enter"]),
            wait_output("ready"),
            program(&["true"], None),
            program(&[], Some("echo hi")),
            // A name that was not typed is filled from the file, or required by the command line: not an early error.
            put(None),
            put(Some("a.bin")),
        ] {
            good.check_arguments().unwrap();
        }
        for (bad, reason) in [
            (run(&["no-equals"], None), "key=value"),
            (run(&["=v"], None), "key=value"),
            (run(&[], Some("0x24")), "COLUMNSxROWS"),
            (run(&[], Some("1001x24")), "COLUMNSxROWS"),
            (run(&[], Some("80by24")), "COLUMNSxROWS"),
            (label(&[]), "at least one label"),
            (label(&["=v"]), "key=value"),
            (keys(&[]), "at least one key"),
            (keys(&["not-a-key"]), "not a key"),
            (keys(&["ctrl+ctrl+c"]), "not a key"),
            (keys(&["ctrl+"]), "not a key"),
            (wait_output(""), "--output needs a text"),
            (program(&[], None), "program"),
            (program(&[""], None), "program"),
            (program(&[], Some("  ")), "line"),
            (put(Some("")), "--name"),
        ] {
            let early = bad.check_arguments().unwrap_err();
            assert_eq!(exit_code(&early), 2, "{early}");
            assert!(early.to_string().contains(reason), "{early}");
        }

        // After the read, a document from the standard input must be UTF-8 and JSON, with the messages of `--value`.
        let piped = |bytes: &[u8]| Request::DocSet {
            on: None,
            name: "notes".into(),
            version: 0,
            value: None,
            stdin: true,
            input: bytes.to_vec(),
        };
        piped(b"{\"a\":1}").check_input().unwrap();
        for (bytes, reason) in [
            (&b"{"[..], "the value is not JSON"),
            (&b""[..], "the value is not JSON"),
            (&b"\xff"[..], "not UTF-8"),
        ] {
            let early = piped(bytes).check_input().unwrap_err();
            assert_eq!(exit_code(&early), 2, "{early}");
            assert!(early.to_string().contains(reason), "{early}");
            let late = piped(bytes).to_command(&parse).unwrap_err();
            assert_eq!(early.to_string(), late.to_string());
        }
        // Other requests have nothing to say after a read, and a document typed with `--value` was checked before it.
        Request::Ls.check_input().unwrap();
        doc(Some("1"), false).check_input().unwrap();
    }

    /// The words of `layout` become the library's change: the four places are an axis and a side, a share is kept as
    /// typed, and every address is read by the backend.
    // TEST:term[a_layout_request_becomes_a_command]
    #[test]
    fn a_layout_request_becomes_a_command() {
        let action = |request: LayoutRequest| match Request::Layout(request).to_command(&parse) {
            Ok(Command::Layout { action }) => action,
            other => panic!("{other:?}"),
        };
        for (place, axis, side) in [
            (Place::Right, Axis::Horizontal, LayoutSide::After),
            (Place::Left, Axis::Horizontal, LayoutSide::Before),
            (Place::Below, Axis::Vertical, LayoutSide::After),
            (Place::Above, Axis::Vertical, LayoutSide::Before),
        ] {
            let split = action(LayoutRequest::Split {
                anchor: "s/a".into(),
                place,
                ratio: Some(0.3),
            });
            assert_eq!(
                split,
                LayoutAction::Split {
                    anchor: parse("s/a").unwrap(),
                    placement: LayoutPlacement {
                        axis,
                        side,
                        ratio: Some(0.3)
                    },
                }
            );
        }
        // No share is an even split, and a move names both terminals.
        let moved = action(LayoutRequest::Move {
            terminal: "s/a".into(),
            anchor: "s/b".into(),
            place: Place::Below,
            ratio: None,
        });
        assert_eq!(
            moved,
            LayoutAction::Move {
                terminal: parse("s/a").unwrap(),
                anchor: parse("s/b").unwrap(),
                placement: LayoutPlacement {
                    axis: Axis::Vertical,
                    side: LayoutSide::After,
                    ratio: None
                },
            }
        );
        let resize = action(LayoutRequest::Resize {
            before: "s/a".into(),
            after: "s/b".into(),
            along: Along::Horizontal,
            ratio: 0.5,
        });
        assert_eq!(
            resize,
            LayoutAction::Resize {
                before: parse("s/a").unwrap(),
                after: parse("s/b").unwrap(),
                axis: Axis::Horizontal,
                ratio: 0.5
            }
        );
        // The name is the one command, whichever change it carries.
        let swap = Request::Layout(LayoutRequest::Swap {
            first: "s/a".into(),
            second: "s/b".into(),
        });
        assert_eq!(swap.to_command(&parse).unwrap().name(), CommandName::Layout);
        // An address the backend cannot read is the person's to fix.
        let bad = Request::Layout(LayoutRequest::NewWindow {
            terminal: "nowhere".into(),
        });
        assert_eq!(exit_code(&bad.to_command(&parse).unwrap_err()), 2);
    }

    /// The flags of `wait` become the library's request: the program's ending always, each activity flag adds one,
    /// the limit is counted in milliseconds, and what cannot be waited for is asked to change.
    // TEST:term[a_wait_request_is_built_from_the_flags]
    #[test]
    fn a_wait_request_is_built_from_the_flags() {
        let wait = |idle, done, blocked, output: Option<&str>, timeout: Option<f64>| {
            Request::Wait {
                terminal: "s/b".into(),
                idle,
                done,
                blocked,
                output: output.map(str::to_owned),
                timeout_secs: timeout,
            }
            .to_command(&parse)
        };
        let Command::Wait { spec, .. } = wait(false, false, false, None, None).unwrap() else {
            panic!("a wait request is a wait command");
        };
        assert_eq!(spec, WaitSpec::exit());
        let Command::Wait { spec, .. } = wait(true, false, true, Some("ready"), Some(2.5)).unwrap()
        else {
            panic!("a wait request is a wait command");
        };
        assert_eq!(spec.states, [ActivityState::Idle, ActivityState::Blocked]);
        assert_eq!(spec.output.as_deref(), Some("ready"));
        assert_eq!(spec.timeout_ms, 2_500);
        // A limit below a millisecond is kept above zero instead of becoming "no wait".
        let Command::Wait { spec, .. } = wait(false, false, false, None, Some(0.0001)).unwrap()
        else {
            panic!("a wait request is a wait command");
        };
        assert_eq!(spec.timeout_ms, 1);
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, 86_401.0] {
            let error = wait(false, false, false, None, Some(bad)).unwrap_err();
            assert_eq!(exit_code(&error), 2, "{bad}: {error}");
        }
        let error = wait(false, false, false, Some(""), None).unwrap_err();
        assert_eq!(exit_code(&error), 2, "{error}");
        // A wait reads, so it needs no mark and no `--force`.
        let command = wait(true, false, false, None, None).unwrap();
        assert!(!command.name().changes());
    }

    /// Only a wait that ran out of time has a status other than 0.
    // TEST:term[a_wait_that_ran_out_of_time_has_status_4]
    #[test]
    fn a_wait_that_ran_out_of_time_has_status_4() {
        let outcome = |reason| {
            Reply::Wait(WaitOutcome {
                reason,
                state: None,
                exit_code: None,
                signal: None,
                waited_ms: 5,
            })
        };
        assert_eq!(reply_status(&outcome(WaitReason::Timeout)), EXIT_TIMEOUT);
        assert_eq!(EXIT_TIMEOUT, 4);
        for reason in [WaitReason::Exit, WaitReason::State, WaitReason::Output] {
            assert_eq!(reply_status(&outcome(reason)), 0);
        }
        assert_eq!(reply_status(&Reply::Kill), 0);
    }

    /// The flags of `exec` become one job: the environment pairs are read as `NAME=VALUE` (a later one wins), the
    /// limit is counted in milliseconds, the input travels as base64, and what cannot be a job is asked to change.
    // TEST:term[an_exec_request_becomes_a_job]
    #[test]
    fn an_exec_request_becomes_a_job() {
        let exec = |env: &[&str], timeout: Option<f64>, input: &[u8]| {
            Request::Exec {
                on: Some("box".into()),
                cwd: Some("/w".into()),
                env: env.iter().map(|e| (*e).to_owned()).collect(),
                timeout_secs: timeout,
                line: None,
                argv: vec!["git".into(), "status".into()],
                stdin: !input.is_empty(),
                input: input.to_vec(),
            }
            .to_command(&parse)
        };
        let Command::Exec { on, job } = exec(&["A=1", "B=", "A=2"], Some(2.5), b"hi").unwrap()
        else {
            panic!("an exec request is an exec command");
        };
        assert_eq!(on.as_deref(), Some("box"));
        assert_eq!(job.argv, ["git", "status"]);
        assert_eq!(job.cwd.as_deref(), Some("/w"));
        // The later pair of a name wins, and a value may be empty.
        assert_eq!(job.env.get("A").map(String::as_str), Some("2"));
        assert_eq!(job.env.get("B").map(String::as_str), Some(""));
        assert_eq!(job.timeout_ms, Some(2_500));
        assert_eq!(job.input_base64.as_deref(), Some("aGk="));
        // No input and no limit leave the fields out.
        let Command::Exec { job, .. } = exec(&[], None, b"").unwrap() else {
            panic!("an exec request is an exec command");
        };
        assert_eq!((job.input_base64, job.timeout_ms), (None, None));
        // A value may hold `=`; only the name ends at the first one.
        let Command::Exec { job, .. } = exec(&["URL=a=b"], None, b"").unwrap() else {
            panic!("an exec request is an exec command");
        };
        assert_eq!(job.env.get("URL").map(String::as_str), Some("a=b"));
        for bad in [&["NOEQUALS"][..], &["=x"][..]] {
            let error = exec(bad, None, b"").unwrap_err();
            assert_eq!(exit_code(&error), 2, "{bad:?}: {error}");
        }
        for bad in [0.0, -1.0, f64::NAN, 86_401.0] {
            let error = exec(&[], Some(bad), b"").unwrap_err();
            assert_eq!(exit_code(&error), 2, "{bad}: {error}");
        }
        // A program changes things, so it is a changing command.
        assert!(exec(&[], None, b"").unwrap().name().changes());
    }

    /// A program that did not end by itself with code 0 has status 5, apart from the tool's own failures.
    // TEST:term[a_program_that_failed_has_status_5]
    #[test]
    fn a_program_that_failed_has_status_5() {
        use dogr_shell::commands::ExecOutcome;
        let outcome = |code, signal, timed_out| {
            Reply::Exec(ExecOutcome {
                code,
                signal,
                timed_out,
                ..ExecOutcome::default()
            })
        };
        assert_eq!(reply_status(&outcome(Some(0), None, false)), 0);
        assert_eq!(
            reply_status(&outcome(Some(1), None, false)),
            EXIT_PROGRAM_FAILED
        );
        assert_eq!(
            reply_status(&outcome(None, Some(9), false)),
            EXIT_PROGRAM_FAILED
        );
        assert_eq!(
            reply_status(&outcome(None, None, true)),
            EXIT_PROGRAM_FAILED
        );
        assert_eq!(EXIT_PROGRAM_FAILED, 5);
        // The exit statuses the tool itself uses do not overlap.
        assert_ne!(EXIT_PROGRAM_FAILED, EXIT_TIMEOUT);
    }

    /// A saved connection allows reading at once and changing only after it was saved with `--write`.
    // TEST:term[a_saved_connection_is_read_only_until_it_is_saved_with_write]
    #[test]
    fn a_saved_connection_is_read_only_until_it_is_saved_with_write() {
        let made = Made::default();
        let kill = Command::Kill {
            terminal: parse("s/b").unwrap(),
        };
        assert!(allow(&chosen(false), None, &Command::Ls, false, &made).is_ok());
        let error = allow(&chosen(false), None, &kill, true, &made).unwrap_err();
        assert_eq!(exit_code(&error), 2);
        assert!(error.message.contains("dgrs use lab --write"), "{error}");
        // Even a start is a change: a read-only connection does not start terminals either.
        let run = Command::Run {
            options: dogr_shell::live::StartOptions::new(),
        };
        assert!(allow(&chosen(false), None, &run, false, &made).is_err());
        assert!(allow(&chosen(true), None, &run, false, &made).is_ok());
        // A program is refused on a read-only connection too, and needs no mark or `--force` on a writable one.
        let exec = Command::Exec {
            on: None,
            job: dogr_shell::commands::ExecJob::default(),
        };
        assert!(allow(&chosen(false), None, &exec, false, &made).is_err());
        assert!(allow(&chosen(true), None, &exec, false, &made).is_ok());
    }

    /// A change goes only to a terminal this tool made, unless `--force` says otherwise.
    // TEST:term[a_change_needs_a_terminal_this_tool_made]
    #[test]
    fn a_change_needs_a_terminal_this_tool_made() {
        let chosen = chosen(true);
        let terminal = parse("s/b").unwrap();
        let kill = Command::Kill {
            terminal: terminal.clone(),
        };
        let mut made = Made::default();
        let error = allow(&chosen, None, &kill, false, &made).unwrap_err();
        assert_eq!(exit_code(&error), 2);
        assert!(error.message.contains("--force"), "{error}");
        assert!(allow(&chosen, None, &kill, true, &made).is_ok());
        made.record(&chosen.key, &terminal.to_string(), 1);
        assert!(allow(&chosen, None, &kill, false, &made).is_ok());
        // The list of made terminals is per backend: the same address on another one is not ours.
        let mut elsewhere = chosen.clone();
        elsewhere.key = "rex:unix:/tmp/other".to_owned();
        assert!(allow(&elsewhere, None, &kill, false, &made).is_err());
        // Reading a terminal that is not ours is fine.
        let get = Command::Get { terminal };
        assert!(allow(&elsewhere, None, &get, false, &made).is_ok());
    }

    /// A put goes to a terminal this tool made, like a send; `--force` lets it reach another one.
    // TEST:term[a_put_needs_a_terminal_this_tool_made]
    #[test]
    fn a_put_needs_a_terminal_this_tool_made() {
        let chosen = chosen(true);
        let terminal = parse("s/b").unwrap();
        let put = Command::put(terminal.clone(), "a.png", b"x");
        let mut made = Made::default();
        let error = allow(&chosen, None, &put, false, &made).unwrap_err();
        assert_eq!(exit_code(&error), 2);
        assert!(error.message.contains("--force"), "{error}");
        assert!(allow(&chosen, None, &put, true, &made).is_ok());
        made.record(&chosen.key, &terminal.to_string(), 1);
        assert!(allow(&chosen, None, &put, false, &made).is_ok());
    }

    /// A put request carries the name and the bytes the caller read, and is refused without a name.
    // TEST:term[a_put_request_becomes_a_command]
    #[test]
    fn a_put_request_becomes_a_command() {
        let request = |name: Option<&str>| Request::Put {
            terminal: "s/b".into(),
            file: None,
            stdin: true,
            name: name.map(str::to_owned),
            input: vec![1, 2, 3],
        };
        assert_eq!(
            request(Some("a.bin")).to_command(&parse).unwrap(),
            Command::put(parse("s/b").unwrap(), "a.bin", &[1, 2, 3])
        );
        for name in [None, Some("")] {
            let error = request(name).to_command(&parse).unwrap_err();
            assert_eq!(exit_code(&error), 2, "{name:?}");
        }
    }

    /// A change of the arrangement names several terminals, and every one of them must be ours; a terminal that is
    /// the odd one out is named in the refusal, and `--force` lets all of them through.
    // TEST:term[a_layout_change_needs_every_terminal_to_be_ours]
    #[test]
    fn a_layout_change_needs_every_terminal_to_be_ours() {
        let chosen = chosen(true);
        let (mine, theirs) = (parse("s/mine").unwrap(), parse("s/theirs").unwrap());
        let mut made = Made::default();
        made.record(&chosen.key, &mine.to_string(), 1);
        let swap = Command::Layout {
            action: LayoutAction::Swap {
                first: mine.clone(),
                second: theirs.clone(),
            },
        };
        let error = allow(&chosen, None, &swap, false, &made).unwrap_err();
        assert_eq!(exit_code(&error), 2);
        assert!(error.message.contains("s/theirs"), "{error}");
        assert!(!error.message.contains("s/mine"), "{error}");
        assert!(allow(&chosen, None, &swap, true, &made).is_ok());
        // Once both are ours, it goes through, whichever one is named first.
        made.record(&chosen.key, &theirs.to_string(), 2);
        assert!(allow(&chosen, None, &swap, false, &made).is_ok());
        // A new window names one terminal, which has to be ours as well.
        let window = Command::Layout {
            action: LayoutAction::NewWindow {
                terminal: parse("s/other").unwrap(),
            },
        };
        assert!(allow(&chosen, None, &window, false, &made).is_err());
        // A saved connection without `--write` refuses it before the terminals are looked at.
        let mut read_only = chosen.clone();
        read_only.writable = false;
        assert!(allow(&read_only, None, &swap, true, &made).is_err());
    }

    /// herdr-core hands out an id again after a restart: the label put on the terminal decides, not the id alone.
    // TEST:term[a_reused_id_is_not_taken_for_ours]
    #[test]
    fn a_reused_id_is_not_taken_for_ours() {
        let chosen = chosen(true);
        let terminal = parse("s/b").unwrap();
        let kill = Command::Kill {
            terminal: terminal.clone(),
        };
        let mut made = Made::default();
        made.record(&chosen.key, &terminal.to_string(), 1);
        let marked = |_: &Terminal| Ok(Some(MADE_LABEL.1.to_owned()));
        let unmarked = |_: &Terminal| Ok(None);
        let other_mark = |_: &Terminal| Ok(Some("0".to_owned()));
        let gone = |_: &Terminal| Err(Error::new(ErrorKind::NotFound, "no such terminal"));
        let broken = |_: &Terminal| Err(Error::new(ErrorKind::Transport, "link down"));
        assert!(allow(&chosen, Some(&marked), &kill, false, &made).is_ok());
        assert!(allow(&chosen, Some(&unmarked), &kill, false, &made).is_err());
        assert!(allow(&chosen, Some(&other_mark), &kill, false, &made).is_err());
        // `--force` skips the label; a terminal that is gone is left to the command, which says so itself.
        assert!(allow(&chosen, Some(&unmarked), &kill, true, &made).is_ok());
        assert!(allow(&chosen, Some(&gone), &kill, false, &made).is_ok());
        // A link that fails is the person's to see, not a silent yes.
        let error = allow(&chosen, Some(&broken), &kill, false, &made).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Transport);
    }

    /// 2 when the request must change, 3 when the backend cannot do it, 1 for everything else.
    // TEST:term[exit_statuses_follow_the_error]
    #[test]
    fn exit_statuses_follow_the_error() {
        assert_eq!(exit_code(&invalid("x")), 2);
        assert_eq!(exit_code(&Error::new(ErrorKind::Unsupported, "x")), 3);
        assert_eq!(exit_code(&Error::new(ErrorKind::Transport, "x")), 1);
        assert_eq!(exit_code(&Error::new(ErrorKind::NotFound, "x")), 1);
    }

    /// Minimal in-memory backend for `term::run` regression tests that need no live socket.
    struct FakeTerminals;

    impl dogr_shell::live::Live for FakeTerminals {
        fn kind(&self) -> dogr_shell::BackendKind {
            dogr_shell::BackendKind::Rex
        }

        fn route(&self) -> dogr_shell::live::Route {
            dogr_shell::live::Route::UNIX_SOCKET
        }

        fn watch(&self, _epoch: u64) -> Result<Box<dyn dogr_shell::watch::WorldWatch>, Error> {
            Err(Error::new(ErrorKind::Unsupported, "unused in fake"))
        }

        fn start(
            &self,
            _options: &dogr_shell::live::StartOptions,
            _call: dogr_shell::CallOptions,
        ) -> Result<Terminal, Error> {
            Err(Error::new(ErrorKind::Unsupported, "unused in fake"))
        }

        fn start_support(&self) -> dogr_shell::live::StartSupport {
            dogr_shell::live::StartSupport::NONE
        }

        fn attach(
            &self,
            _terminal: &Terminal,
            _size: dogr_shell::Size,
            _options: &dogr_shell::AttachOptions,
            _call: dogr_shell::CallOptions,
        ) -> Result<dogr_shell::Attachment, Error> {
            Err(Error::new(ErrorKind::Unsupported, "unused in fake"))
        }

        fn stop(&self, _terminal: &Terminal, _call: dogr_shell::CallOptions) -> Result<(), Error> {
            Err(Error::new(ErrorKind::Unsupported, "unused in fake"))
        }

        fn close(&self) {}
    }

    impl Terminals for FakeTerminals {
        fn info(&self) -> dogr_shell::BackendInfo {
            dogr_shell::BackendInfo {
                kind: dogr_shell::BackendKind::Rex,
                version: "1.0.1".to_owned(),
                generation: None,
                revision: Some(31),
                capabilities: Vec::new(),
            }
        }

        fn supports(&self, command: CommandName) -> bool {
            matches!(command, CommandName::Ls | CommandName::Kill)
        }

        fn terminal(&self, text: &str) -> Result<Terminal, Error> {
            parse(text)
        }

        fn list(
            &self,
            _call: dogr_shell::CallOptions,
        ) -> Result<Vec<dogr_shell::commands::TerminalEntry>, Error> {
            Ok(Vec::new())
        }

        fn kill(&self, _terminal: &Terminal, _call: dogr_shell::CallOptions) -> Result<(), Error> {
            Ok(())
        }

        fn rm(&self, _terminal: &Terminal, _call: dogr_shell::CallOptions) -> Result<(), Error> {
            Err(Error::new(ErrorKind::Unsupported, "unused in fake"))
        }

        fn label(
            &self,
            _terminal: &Terminal,
            _labels: &[(String, String)],
            _call: dogr_shell::CallOptions,
        ) -> Result<(), Error> {
            Err(Error::new(ErrorKind::Unsupported, "unused in fake"))
        }

        fn keep(
            &self,
            _terminal: &Terminal,
            _keep: bool,
            _call: dogr_shell::CallOptions,
        ) -> Result<(), Error> {
            Err(Error::new(ErrorKind::Unsupported, "unused in fake"))
        }

        fn send(
            &self,
            _terminal: &Terminal,
            _text: &str,
            _submit: bool,
            _call: dogr_shell::CallOptions,
        ) -> Result<(), Error> {
            Err(Error::new(ErrorKind::Unsupported, "unused in fake"))
        }

        fn keys(
            &self,
            _terminal: &Terminal,
            _keys: &[Key],
            _call: dogr_shell::CallOptions,
        ) -> Result<(), Error> {
            Err(Error::new(ErrorKind::Unsupported, "unused in fake"))
        }

        fn interrupt(
            &self,
            _terminal: &Terminal,
            _call: dogr_shell::CallOptions,
        ) -> Result<(), Error> {
            Err(Error::new(ErrorKind::Unsupported, "unused in fake"))
        }

        fn read(
            &self,
            _terminal: &Terminal,
            _scope: ReadScope,
            _call: dogr_shell::CallOptions,
        ) -> Result<dogr_shell::commands::ReadOutput, Error> {
            Err(Error::new(ErrorKind::Unsupported, "unused in fake"))
        }

        fn wait(
            &self,
            _terminal: &Terminal,
            _spec: &WaitSpec,
            _call: dogr_shell::CallOptions,
        ) -> Result<WaitOutcome, Error> {
            Err(Error::new(ErrorKind::Unsupported, "unused in fake"))
        }
    }

    /// The commands that are let through without the list of what this tool made are exactly the ones that make
    /// something new or touch nothing the list names, and every one of them changes something (a read is never in it:
    /// it is let through earlier, by `changes`). A command added to the library is held to the list until someone
    /// decides otherwise here, and this test says so.
    // TEST:term[the_commands_that_are_let_through_are_the_ones_that_make_something_new]
    #[test]
    fn the_commands_that_are_let_through_are_the_ones_that_make_something_new() {
        let exempt: Vec<CommandName> = CommandName::ALL
            .into_iter()
            .filter(|name| ownership_exempt(*name))
            .collect();
        assert_eq!(
            exempt,
            [
                CommandName::Run,
                CommandName::MachineAdd,
                CommandName::Exec,
                CommandName::DocSet,
                CommandName::FileEdit,
                CommandName::FileWrite,
            ]
        );
        assert!(exempt.iter().all(|name| name.changes()));
    }

    /// A damaged `made.json` must not break read-only commands or `--force` commands that do not consult the ownership
    /// record, and the damaged file must stay untouched.
    // TEST:term[read_only_and_forced_commands_bypass_broken_made_file]
    #[test]
    fn read_only_and_forced_commands_bypass_broken_made_file() {
        let dir = std::env::temp_dir().join(format!("dgr-term-made-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("made.json");
        let broken = b"{\"terminals\":";
        std::fs::write(&path, broken).unwrap();

        let ls = run(&chosen(true), &FakeTerminals, &Request::Ls, false, &dir);
        let forced_kill = run(
            &chosen(true),
            &FakeTerminals,
            &Request::Kill {
                terminal: "s/b".into(),
            },
            true,
            &dir,
        );
        let still = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(still, broken, "the damaged file must not be rewritten");
        assert!(
            matches!(ls.envelope.outcome, Ok(Reply::Ls(ref entries)) if entries.is_empty()),
            "read-only `ls` must not fail on a damaged made.json; got: {:?}",
            ls.envelope.outcome
        );
        assert!(
            matches!(forced_kill.envelope.outcome, Ok(Reply::Kill)),
            "forced `kill` must not fail on a damaged made.json; got: {:?}",
            forced_kill.envelope.outcome
        );
    }
}

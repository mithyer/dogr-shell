//! `dgrs`: shows what a terminal backend reports, and measures it.
//!
//! Everything that talks to a backend is behind the word `shell` (design D50): `dgrs shell info`, `dgrs shell ls`,
//! `dgrs shell run`, and so on. `info`, `world` and `watch` also take sample data (`--stub`, `--fixture`); the terminal
//! commands need a running backend. The tool's own commands stand beside it: `use` saves a connection under a name,
//! `scratch` starts a backend of its own, `bench` measures one, and `version` says what the tool was tested with. Output
//! on a terminal is a table; `--json` switches to JSON, and so does a pipe, so scripts always get JSON (design section
//! 11). The hidden command `probe` is the program the benchmark runs inside the terminal under test (see [`probe`]).
//!
//! The whole command line is a function of the library ([`run`]), not only of the `dgrs` binary, so that another program can
//! carry it (design D55): the program checks [`is_program_name`] on its own name first and calls [`run`] when it was
//! started as `dgrs`.

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use dogr_shell::commands::{CommandName, MachineEntry, Reply, TerminalEntry, Terminals};
use dogr_shell::fixture::samples;
use dogr_shell::watch::WatchState;
use dogr_shell::{Backend, Error, ErrorKind, FixtureBackend, World};

use crate::bench::{self, BackendChoice, Plan, Scenario, Target, TransportChoice, compare};
use crate::live::{self, Live, SshFlags};
use crate::saved::{self, Saved, SavedConnection};
use crate::source::{self, Source, Stub};
use crate::term::{self, Chosen};
use crate::{probe, render};

/// The command line.
///
/// The first word chooses between what talks to a backend (`shell`, design D50) and the tool's own commands
/// (`use`, `scratch`, `bench`, `version`).
#[derive(Parser, Debug)]
#[command(
    name = "dgrs",
    version,
    about = "Shows and measures terminal backends through dogr-shell",
    long_about = "Shows and measures terminal backends through dogr-shell.\n\n\
        What talks to a backend is behind `shell` (dgrs shell ls, dgrs shell run, ...); `use`, `scratch`, `bench` and \
        `version` are the tool's own."
)]
struct Cli {
    /// Print JSON instead of a table. JSON is also printed when the output is not a terminal.
    #[arg(long, global = true)]
    json: bool,

    /// Replace names, folders, titles, hosts and ids with placeholders so the output can be shared. For `shell` this
    /// covers `ls`, `get` and the machine commands.
    #[arg(long, global = true)]
    redact: bool,

    /// What to do.
    #[command(subcommand)]
    command: Command,
}

/// The tool's commands: `shell` for everything that talks to a backend, and the tool's own commands beside it.
#[derive(Subcommand, Debug)]
enum Command {
    /// Talk to a backend: show it, start and end terminals, send input, read output, run programs on its machines.
    /// Name the backend with a source option, `DGRS_BACKEND` or the connection `dgrs use` made current.
    Shell(ShellArgs),
    /// Save a connection under a name, choose the current one, list or forget them.
    Use(UseArgs),
    /// Start, list and stop scratch backends that are not yours, to try the commands that change terminals on.
    Scratch {
        /// What to do.
        #[command(subcommand)]
        command: ScratchCommand,
    },
    /// Measure a backend, or compare two measurements.
    Bench {
        /// What to do.
        #[command(subcommand)]
        command: BenchCommand,
    },
    /// Print the version of this tool and of the library, and the backend versions they were tested with.
    Version,
    /// The program the benchmark runs inside the terminal under test. Not meant to be run by hand.
    #[command(hide = true)]
    Probe(ProbeArgs),
}

/// The arguments of `shell`: which backend to talk to, then what to ask of it.
#[derive(clap::Args, Debug)]
struct ShellArgs {
    /// Which backend to talk to.
    #[command(flatten)]
    source: SourceArgs,

    /// What to ask of the backend.
    #[command(subcommand)]
    command: ShellCommand,
}

/// The address of a running backend, as `--herdr`, `--dogr-backend` or `--rex` and the `ssh` settings that go with a
/// Rex address.
///
/// The options are global, so they may stand before or after the command (`dgrs shell --herdr ls` and
/// `dgrs shell ls --herdr`). They are flattened into `shell`, `use` and `bench run`: the places where an address means
/// something. A value needs an equals sign (`--herdr=work`), so `--herdr ls` is the default session and the command
/// `ls`.
#[derive(clap::Args, Debug, Default)]
struct AddressArgs {
    /// The running herdr-core of this computer. The socket is found by herdr-core's own rules (`HC_SOCKET`, its
    /// configuration file, the runtime and state folders); `=SESSION` names another session (default: `HC_SESSION`,
    /// else `default`).
    #[arg(
        long,
        global = true,
        value_name = "SESSION",
        num_args = 0..=1,
        require_equals = true
    )]
    herdr: Option<Option<String>>,

    /// The running dogr-backend of this computer: herdr-core's relative, which also keeps every terminal's history on
    /// disk (the `history`, `history-copy` and `history-search` commands read it). The socket is found by its own rules
    /// (`DGRN_SOCKET`, its configuration file, the runtime and state folders); `=SESSION` names another session
    /// (default: `DGRN_SESSION`, else `default`).
    #[arg(
        long = "dogr-backend",
        global = true,
        value_name = "SESSION",
        num_args = 0..=1,
        require_equals = true
    )]
    dogr_backend: Option<Option<String>>,

    /// A running Rex server. Without a value, the one of this computer (asked of the `rex` program); or
    /// `=unix:///path`, `=/path`, or `=ssh://[user@]host[:port]`.
    #[arg(
        long,
        global = true,
        value_name = "ADDRESS",
        num_args = 0..=1,
        require_equals = true
    )]
    rex: Option<Option<String>>,

    /// For an `ssh://` address: the `ssh -F` configuration file.
    #[arg(long, global = true, value_name = "FILE")]
    ssh_config: Option<PathBuf>,

    /// For an `ssh://` address: the `ssh -i` identity file.
    #[arg(long, global = true, value_name = "FILE")]
    ssh_identity: Option<PathBuf>,
}

impl AddressArgs {
    /// Whether `--herdr`, `--dogr-backend` or `--rex` is given.
    fn is_named(&self) -> bool {
        self.herdr.is_some() || self.dogr_backend.is_some() || self.rex.is_some()
    }

    /// Whether `--ssh-config` or `--ssh-identity` is given.
    fn has_ssh(&self) -> bool {
        self.ssh_config.is_some() || self.ssh_identity.is_some()
    }

    /// Checks the syntax and mutual exclusion of `--herdr`, `--dogr-backend` and `--rex` without probing the disk or
    /// spawning `rex`.
    ///
    /// Returns an invalid-input error (exit status 2) when more than one flag is given, a session name is invalid, or
    /// an explicit Rex address cannot be parsed.
    // TEST:cli_preflight[herdr_discovery_does_not_hide_invalid_arguments, bare_rex_discovery_does_not_hide_invalid_arguments, bench_run_validates_target_flags_before_discovering_herdr]
    fn check_syntax(&self) -> Result<(), Error> {
        match (&self.herdr, &self.dogr_backend, &self.rex) {
            (Some(_), None, None) => {
                let env = std::env::var("HC_SESSION").ok();
                source::herdr_session(
                    self.herdr.as_ref().and_then(|s| s.as_deref()),
                    env.as_deref(),
                )
                .map(|_| ())
            }
            (None, Some(session), None) => {
                let env = std::env::var("DGRN_SESSION").ok();
                source::dogr_session(session.as_deref(), env.as_deref()).map(|_| ())
            }
            (None, None, Some(Some(text))) => source::parse_rex(text).map(|_| ()),
            (None, None, Some(None)) | (None, None, None) => Ok(()),
            _ => Err(source_error(
                "choose one address: --herdr, --dogr-backend or --rex",
            )),
        }
    }

    /// The address the flags name, when they name one. The socket of `--herdr` and the server of a bare `--rex` are
    /// looked for now, so a backend that is not running is reported here.
    ///
    /// Returns `None` when none of `--herdr`, `--dogr-backend` and `--rex` is given, and an error when more than one
    /// is, when the address is not usable, or when nothing is running there.
    // TEST:cli[two_sources_are_refused]
    fn named(&self) -> Result<Option<Source>, Error> {
        match (&self.herdr, &self.dogr_backend, &self.rex) {
            (Some(session), None, None) => Ok(Some(Source::Socket(source::herdr_socket(
                session.as_deref(),
            )?))),
            (None, Some(session), None) => {
                Ok(Some(Source::Dogr(source::dogr_socket(session.as_deref())?)))
            }
            (None, None, Some(None)) => Ok(Some(Source::Rex(source::rex_local()?))),
            (None, None, Some(Some(text))) => Ok(Some(Source::Rex(source::parse_rex(text)?))),
            (None, None, None) => Ok(None),
            _ => Err(source_error(
                "choose one address: --herdr, --dogr-backend or --rex",
            )),
        }
    }

    /// The settings of the system `ssh` the flags name.
    fn ssh(&self) -> SshFlags {
        SshFlags {
            config: self.ssh_config.clone(),
            identity: self.ssh_identity.clone(),
        }
    }
}

/// Where `shell` gets its backend: an address, or sample data that needs no backend.
#[derive(clap::Args, Debug)]
struct SourceArgs {
    /// Source: read the world from a JSON file written by `world --json`.
    #[arg(long, global = true, value_name = "FILE")]
    fixture: Option<PathBuf>,

    /// Source: a built-in synthetic world. It is never chosen by itself: a command with no source is an error.
    #[arg(long, global = true, value_enum)]
    stub: Option<Stub>,

    /// Source: a connection saved with `dgrs use`, by its name (it beats `DGRS_BACKEND` and the current connection).
    #[arg(short = 'c', long = "conn", global = true, value_name = "NAME")]
    conn: Option<String>,

    /// Source: the address of a running backend.
    #[command(flatten)]
    address: AddressArgs,
}

impl SourceArgs {
    /// Checks the syntax and mutual exclusion of source flags without touching disk sockets, spawning `rex` or
    /// reading `connections.json`.
    ///
    /// Returns an invalid-input error (exit status 2) for an empty `-c`, conflicting sources, an invalid `--herdr` or
    /// `--dogr-backend` session name, or an unparseable `--rex=<address>`.
    // TEST:cli_preflight[conflicting_sources_are_rejected_before_reading_stdin, an_empty_connection_name_does_not_fall_back_to_current, herdr_discovery_does_not_hide_invalid_arguments, bare_rex_discovery_does_not_hide_invalid_arguments]
    fn check_syntax(&self) -> Result<(), Error> {
        // An empty name is a mistake, not "no name": a script whose variable came out empty must not quietly follow the
        // current connection, which may be another machine. (`DGRS_BACKEND=` empty is a different case: an environment
        // that is set and empty is how a shell says "unset", and it is read that way.)
        if self.conn.as_deref() == Some("") {
            return Err(source_error(
                "-c needs the name of a saved connection; an empty name is not one",
            ));
        }
        let named = [
            self.fixture.is_some(),
            self.stub.is_some(),
            self.address.herdr.is_some(),
            self.address.dogr_backend.is_some(),
            self.address.rex.is_some(),
            self.conn.is_some(),
        ]
        .into_iter()
        .filter(|named| *named)
        .count();
        if named > 1 {
            return Err(source_error(
                "choose one source: --stub, --fixture, --herdr, --dogr-backend, --rex or -c NAME",
            ));
        }
        self.address.check_syntax()
    }

    /// Checks that a terminal command has a usable backend choice before any standard input or local file is read,
    /// without probing live sockets or spawning `rex`.
    ///
    /// Refuses sample sources (`--stub`, `--fixture`), a missing backend choice and an unknown saved connection name.
    /// When `--herdr`, `--dogr-backend` or `--rex` was given explicitly, `connections.json` is not read.
    // TEST:cli_preflight[sample_sources_are_rejected_before_reading_stdin_or_files, missing_backend_is_rejected_before_reading_stdin, unknown_saved_connection_is_rejected_before_reading_stdin]
    fn check_terminal_source(&self) -> Result<(), Error> {
        self.check_syntax()?;
        if self.stub.is_some() || self.fixture.is_some() {
            return Err(source_error(
                "a stub or a world file has no terminals; use --herdr, --dogr-backend or --rex",
            ));
        }
        if self.address.is_named() {
            return Ok(());
        }
        // The choice is made by the very function that makes it for the command itself (`-c`, `DGRS_BACKEND`, the
        // current connection), so what is refused here and what is refused later cannot differ. It only reads
        // `connections.json` and builds the source; nothing is probed or started.
        match self.saved_choice(None)? {
            Some(_) => Ok(()),
            None => Err(term::no_backend()),
        }
    }

    /// The source the flags name, when they name one. `-c NAME` is not one of them: it names a saved connection, which
    /// [`saved_choice`](Self::saved_choice) reads.
    ///
    /// Returns `None` when no flag names a source, and an error when more than one (`-c` included) does, or when `-c`
    /// is given an empty name.
    // TEST:cli[two_sources_are_refused]
    // TEST:cli_preflight[conflicting_sources_are_rejected_before_reading_stdin, an_empty_connection_name_does_not_fall_back_to_current]
    fn named_source(&self) -> Result<Option<Source>, Error> {
        self.check_syntax()?;
        if let Some(path) = &self.fixture {
            return Ok(Some(Source::Fixture(path.clone())));
        }
        if let Some(source) = self.address.named()? {
            return Ok(Some(source));
        }
        Ok(self.stub.map(Source::Stub))
    }

    /// The source and the `ssh` settings a showing command (`info`, `world`, `watch`) uses.
    ///
    /// The order is: a source flag, `-c NAME`, the connection named by `DGRS_BACKEND`, and the connection `dgrs use` made
    /// current.
    /// There is no fallback: sample data has to be asked for with `--stub`, so it is never mistaken for a backend.
    ///
    /// Returns an error when more than one source is named, an address is not usable, a named connection does not
    /// exist, or nothing is chosen.
    // TEST:cli_terminals[a_showing_command_follows_the_saved_connection]
    // TEST:cli[a_command_with_no_source_is_refused]
    fn source(&self) -> Result<(Source, SshFlags), Error> {
        if let Some(source) = self.named_source()? {
            return Ok((source, self.ssh()));
        }
        match self.saved_choice(None)? {
            Some(chosen) => Ok((chosen.source, chosen.ssh)),
            None => Err(term::no_backend()),
        }
    }

    /// The backend of a saved connection, when no source flag is given.
    ///
    /// * `named` - the source the flags named, if any (a stub or a world file is refused by [`term::choose`]).
    ///
    /// Returns `None` when nothing is chosen. A configuration folder that cannot be found is an error only when
    /// `DGRS_BACKEND` names a connection: a stub needs no folder.
    fn saved_choice(&self, named: Option<Source>) -> Result<Option<Chosen>, Error> {
        // An address on the command line wins over everything saved (D30), so the saved connections are not even read:
        // a damaged address book must not stop a command that does not use it, as `info` already shows.
        // TEST:cli_preflight[an_explicit_backend_bypasses_broken_saved_connections]
        if named.is_some() {
            return term::choose(named, self.ssh(), None, &Saved::default());
        }
        // `-c NAME` is the same choice as `DGRS_BACKEND=NAME`, and the one made on this very command line wins.
        let env_name = std::env::var(saved::BACKEND_VARIABLE).ok();
        let name = self.conn.clone().or(env_name);
        let saved = match saved::config_dir() {
            Ok(dir) => Saved::load(&dir)?,
            Err(error) if name.as_deref().is_some_and(|name| !name.is_empty()) => {
                return Err(error);
            }
            Err(_) => Saved::default(),
        };
        term::choose(named, self.ssh(), name.as_deref(), &saved)
    }

    /// The settings of the system `ssh` the flags name.
    fn ssh(&self) -> SshFlags {
        self.address.ssh()
    }
}

/// What one `shell` run needs from the command line: how to print, which backend, and what to ask of it.
struct Ctx<'a> {
    /// `--json` was given.
    json: bool,
    /// `--redact` was given.
    redact: bool,
    /// Where the backend comes from.
    source: &'a SourceArgs,
    /// What to ask of it.
    command: &'a ShellCommand,
}

impl Ctx<'_> {
    /// The source the flags name, when they name one (see [`SourceArgs::named_source`]).
    fn named_source(&self) -> Result<Option<Source>, Error> {
        self.source.named_source()
    }

    /// The source and `ssh` settings a showing command uses (see [`SourceArgs::source`]).
    fn source(&self) -> Result<(Source, SshFlags), Error> {
        self.source.source()
    }

    /// The backend of a saved connection (see [`SourceArgs::saved_choice`]).
    fn saved_choice(&self, named: Option<Source>) -> Result<Option<Chosen>, Error> {
        self.source.saved_choice(named)
    }
}

/// The error of a command line that cannot be followed.
fn source_error(text: &str) -> Error {
    Error::new(ErrorKind::Unsupported, text).with_action(dogr_shell::ActionRequired::InvalidInput)
}

/// The commands of `shell`: the ones that ask something of a backend.
#[derive(Subcommand, Debug)]
enum ShellCommand {
    /// Show what the backend is and what it can do.
    Info,
    /// Show one snapshot of the world: machines, workspaces, tabs and panes.
    World,
    /// Print the world again every time it changes, one JSON object per line. Ends when the backend goes away.
    Watch {
        /// Stop after this many worlds (the first one included).
        #[arg(long, value_name = "N")]
        count: Option<u64>,
    },
    /// List the terminals of the backend, one per line, with the address every other command accepts.
    Ls,
    /// Show one terminal.
    Get {
        /// The terminal: an address from `ls`.
        terminal: String,
    },
    /// Start a terminal: a program, or the machine's own shell when none is given. Prints its address.
    Run(RunArgs),
    /// End the program of a terminal that this tool made.
    Kill(Aim),
    /// Remove what is left of an ended terminal that this tool made.
    Rm(Aim),
    /// Set labels on a terminal that this tool made: `key=value`, and `key=` removes a label.
    Label {
        /// The terminal: an address from `ls`.
        terminal: String,
        /// The labels, each `key=value`.
        #[arg(required = true)]
        labels: Vec<String>,
        /// Change a terminal that this tool did not make.
        #[arg(long)]
        force: bool,
    },
    /// Choose whether a terminal whose program is lost gets a shell in its place instead of closing.
    Keep {
        /// The terminal: an address from `ls`.
        terminal: String,
        /// Turn the choice off.
        #[arg(long)]
        off: bool,
        /// Change a terminal that this tool did not make.
        #[arg(long)]
        force: bool,
    },
    /// Paste text into a terminal, and press Enter after it unless `--no-enter` is given.
    Send {
        /// The terminal: an address from `ls`.
        terminal: String,
        /// The text.
        text: String,
        /// Do not press Enter after the text (not every backend can do this).
        #[arg(long)]
        no_enter: bool,
        /// Change a terminal that this tool did not make.
        #[arg(long)]
        force: bool,
    },
    /// Put a file beside a terminal, on the terminal's own machine, for its program to read (a picture, a patch).
    /// It lands in a folder of its own that goes away with the terminal, a taken name gets a suffix, and nothing is
    /// typed into the terminal. Prints the path to use. At most 8 MiB.
    Put {
        /// The terminal: an address from `ls`.
        terminal: String,
        /// The file on this computer.
        #[arg(
            long,
            value_name = "PATH",
            conflicts_with = "stdin",
            required_unless_present = "stdin"
        )]
        file: Option<String>,
        /// Read the content from the standard input instead (it needs `--name`).
        #[arg(long, requires = "name")]
        stdin: bool,
        /// The name the file gets there, without a folder; the file's own name when `--file` is given.
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// Change a terminal that this tool did not make.
        #[arg(long)]
        force: bool,
    },
    /// Press keys in a terminal, for example `ctrl+c` or `up enter`.
    Keys {
        /// The terminal: an address from `ls`.
        terminal: String,
        /// The keys, in order.
        #[arg(required = true)]
        keys: Vec<String>,
        /// Change a terminal that this tool did not make.
        #[arg(long)]
        force: bool,
    },
    /// Press the stop key (ctrl+c) in a terminal.
    Interrupt(Aim),
    /// Print the text of a terminal. The backends give different amounts: herdr-core reads the screen and, with
    /// `--lines N`, N lines of history above it; Rex always reads the whole scrollback.
    Read {
        /// The terminal: an address from `ls`.
        terminal: String,
        /// Also this many lines of history above the screen (herdr-core only).
        #[arg(long, value_name = "N", conflicts_with = "all")]
        lines: Option<u32>,
        /// The whole scrollback and the screen (Rex only; it is also what Rex reads without an option).
        #[arg(long)]
        all: bool,
    },
    /// Count what a terminal's stored history holds at a width: how many rows it takes and whether they can be read
    /// yet. Only dogr-backend keeps the history; other backends end with exit status 3.
    HistoryInfo {
        /// The terminal: an address from `ls`.
        terminal: String,
        /// The grid the rows are counted at, as COLSxROWS (default 80x24).
        #[arg(long, value_name = "COLSxROWS")]
        grid: Option<String>,
    },
    /// Print a page of rows of a terminal's stored history, cut at a width. Without a place it is the newest rows. Only
    /// dogr-backend keeps the history; other backends end with exit status 3.
    #[command(group(clap::ArgGroup::new("place").args(["up", "before", "after", "around", "row"])))]
    History {
        /// The terminal: an address from `ls`.
        terminal: String,
        /// The grid the rows are cut at, as COLSxROWS (default 80x24); its height is the default page length.
        #[arg(long, value_name = "COLSxROWS")]
        grid: Option<String>,
        /// The most rows, 1 to 512 (default: the grid's height).
        #[arg(long, value_name = "N")]
        limit: Option<u32>,
        /// End the page this many rows above the newest.
        #[arg(long, value_name = "ROWS")]
        up: Option<u64>,
        /// The rows right above a place, written SEQ or SEQ.SUB as the pages print it.
        #[arg(long, value_name = "PLACE")]
        before: Option<String>,
        /// The rows right below a place, written SEQ or SEQ.SUB.
        #[arg(long, value_name = "PLACE")]
        after: Option<String>,
        /// The rows around a place, written SEQ or SEQ.SUB.
        #[arg(long, value_name = "PLACE")]
        around: Option<String>,
        /// The rows around a row counted from 0 at the oldest (the width must be counted: see `history-info`).
        #[arg(long, value_name = "ROW")]
        row: Option<u64>,
    },
    /// Print the text between two cells of a terminal's stored history: the rows of a line are joined and a line ends
    /// with a newline. Only dogr-backend keeps the history; other backends end with exit status 3.
    HistoryCopy {
        /// The terminal: an address from `ls`.
        terminal: String,
        /// The start, written SEQ[.SUB]:COL (the column counts from 0).
        #[arg(long, value_name = "CELL")]
        from: String,
        /// The end, written SEQ[.SUB]:COL.
        #[arg(long, value_name = "CELL")]
        to: String,
        /// The width the cells were counted at (default 80).
        #[arg(long, value_name = "COLS")]
        cols: Option<u16>,
    },
    /// Search a terminal's stored history for a text, newest match first, in a window of lines. Only dogr-backend keeps
    /// the history; other backends end with exit status 3. A letter matches in either case.
    HistorySearch {
        /// The terminal: an address from `ls`.
        terminal: String,
        /// The text to find, 1 to 1024 bytes, as it is (not a pattern unless `--regex` is given).
        query: String,
        /// Read the text as a regular expression (Rust `regex` syntax, matched per line without regard to case).
        /// Needs a dogr-backend that announces `regex_search`; an older one ends with exit status 3.
        #[arg(long)]
        regex: bool,
        /// Go on from here, written SEQ:BYTE as the last search printed it after `next`.
        #[arg(long, value_name = "PLACE")]
        before: Option<String>,
        /// The width to tell each match's wrapped row at.
        #[arg(long, value_name = "COLS")]
        cols: Option<u16>,
        /// The most matches, 0 to 1000 (default 200); 0 only counts.
        #[arg(long, value_name = "N")]
        limit: Option<u32>,
        /// The most lines to look through in this call (default: the backend's own limit).
        #[arg(long, value_name = "LINES")]
        scan_lines: Option<u64>,
    },
    /// Say how the program in a terminal would be started again, as the program itself reported it: its name, its
    /// folder and the value of each asked argument, for example which session a coding agent is in. Only dogr-backend
    /// keeps it; other backends end with exit status 3.
    ResumeArgs {
        /// The terminal: an address from `ls`.
        terminal: String,
        /// An argument to look up, as the program writes it (`--session`). Repeat it for more.
        #[arg(
            long = "name",
            value_name = "ARG",
            required = true,
            allow_hyphen_values = true
        )]
        names: Vec<String>,
    },
    /// Hold until a terminal's program ends, reaches an activity, prints a text, or the time runs out. The program's
    /// ending always counts. A time limit is an answer, not a failure: it ends with exit status 4.
    Wait {
        /// The terminal: an address from `ls`.
        terminal: String,
        /// Also end when the program is idle (an idle terminal ends it at once).
        #[arg(long)]
        idle: bool,
        /// Also end when the program is done.
        #[arg(long)]
        done: bool,
        /// Also end when the program is blocked (it waits for an answer, or failed).
        #[arg(long)]
        blocked: bool,
        /// Also end when the terminal prints this text after the wait began (the text on the screen now does not
        /// count).
        #[arg(long, value_name = "TEXT")]
        output: Option<String>,
        /// The longest wait, in seconds (default 180).
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<f64>,
    },
    /// Change how the terminals of a Rex window are arranged: split, move, swap, resize, add a window. herdr-core keeps
    /// its layout in a document, not behind a terminal command, so there these end with exit status 3.
    Layout {
        /// What to do.
        #[command(subcommand)]
        command: LayoutCommand,
    },
    /// The machines a backend reaches: list them, add one, remove one, dial one again. herdr-core connects its machines; Rex only keeps the addresses of its host list (no link state).
    Machine {
        /// What to do.
        #[command(subcommand)]
        command: MachineCommand,
    },
    /// Run one program on a machine without a terminal and print what it wrote. Only herdr-core can; Rex runs
    /// programs only inside its terminals, so it ends with exit status 3. A program that fails (a failing exit code,
    /// a signal or its time limit) ends this tool with exit status 5.
    Exec(ExecArgs),
    /// Read a text file on a machine. Only herdr-core can; Rex ends with exit status 3.
    File {
        /// What to do.
        #[command(subcommand)]
        command: FileCommand,
    },
    /// Read a named document that a backend keeps. Only herdr-core has them; Rex ends with exit status 3.
    Doc {
        /// What to do.
        #[command(subcommand)]
        command: DocCommand,
    },
}

impl ShellCommand {
    /// What the command asks of a backend, when it is a terminal command.
    ///
    /// Returns the request and whether `--force` was given, or `None` for the commands that are not terminal commands.
    // TEST:cli_terminals[a_request_becomes_a_command]
    fn request(&self) -> Option<(term::Request, bool)> {
        use term::Request as R;
        let one = |terminal: &String| terminal.clone();
        Some(match self {
            ShellCommand::Ls => (R::Ls, false),
            ShellCommand::Get { terminal } => (
                R::Get {
                    terminal: one(terminal),
                },
                false,
            ),
            // A terminal this tool starts is its own, so `run` has nothing to force.
            ShellCommand::Run(args) => (
                R::Run {
                    argv: args.argv.clone(),
                    cwd: args.cwd.clone(),
                    labels: args.label.clone(),
                    keep: args.keep,
                    size: args.size.clone(),
                },
                false,
            ),
            ShellCommand::Kill(aim) => (
                R::Kill {
                    terminal: one(&aim.terminal),
                },
                aim.force,
            ),
            ShellCommand::Rm(aim) => (
                R::Rm {
                    terminal: one(&aim.terminal),
                },
                aim.force,
            ),
            ShellCommand::Label {
                terminal,
                labels,
                force,
            } => (
                R::Label {
                    terminal: one(terminal),
                    labels: labels.clone(),
                },
                *force,
            ),
            ShellCommand::Put {
                terminal,
                file,
                stdin,
                name,
                force,
            } => (
                R::Put {
                    terminal: one(terminal),
                    file: file.clone(),
                    stdin: *stdin,
                    name: name.clone(),
                    // `run` reads the file or the standard input before the connection.
                    input: Vec::new(),
                },
                *force,
            ),
            ShellCommand::Keep {
                terminal,
                off,
                force,
            } => (
                R::Keep {
                    terminal: one(terminal),
                    keep: !off,
                },
                *force,
            ),
            ShellCommand::Send {
                terminal,
                text,
                no_enter,
                force,
            } => (
                R::Send {
                    terminal: one(terminal),
                    text: text.clone(),
                    submit: !no_enter,
                },
                *force,
            ),
            ShellCommand::Keys {
                terminal,
                keys,
                force,
            } => (
                R::Keys {
                    terminal: one(terminal),
                    keys: keys.clone(),
                },
                *force,
            ),
            ShellCommand::Interrupt(aim) => (
                R::Interrupt {
                    terminal: one(&aim.terminal),
                },
                aim.force,
            ),
            // Reading changes nothing, so there is nothing to force.
            ShellCommand::Read {
                terminal,
                lines,
                all,
            } => (
                R::Read {
                    terminal: one(terminal),
                    lines: *lines,
                    all: *all,
                },
                false,
            ),
            // The four history commands only read, like `read`.
            ShellCommand::HistoryInfo { terminal, grid } => (
                R::HistoryInfo {
                    terminal: one(terminal),
                    grid: grid.clone(),
                },
                false,
            ),
            ShellCommand::History {
                terminal,
                grid,
                limit,
                up,
                before,
                after,
                around,
                row,
            } => (
                R::History {
                    terminal: one(terminal),
                    grid: grid.clone(),
                    limit: *limit,
                    // The clap group lets at most one of the five through.
                    place: match (up, before, after, around, row) {
                        (Some(rows), ..) => term::HistoryPlace::Up(*rows),
                        (_, Some(text), ..) => term::HistoryPlace::Before(text.clone()),
                        (_, _, Some(text), ..) => term::HistoryPlace::After(text.clone()),
                        (_, _, _, Some(text), _) => term::HistoryPlace::Around(text.clone()),
                        (_, _, _, _, Some(row)) => term::HistoryPlace::Row(*row),
                        _ => term::HistoryPlace::Newest,
                    },
                },
                false,
            ),
            ShellCommand::HistoryCopy {
                terminal,
                from,
                to,
                cols,
            } => (
                R::HistoryCopy {
                    terminal: one(terminal),
                    cols: *cols,
                    from: from.clone(),
                    to: to.clone(),
                },
                false,
            ),
            ShellCommand::HistorySearch {
                terminal,
                query,
                regex,
                before,
                cols,
                limit,
                scan_lines,
            } => (
                R::HistorySearch {
                    terminal: one(terminal),
                    query: query.clone(),
                    regex: *regex,
                    before: before.clone(),
                    cols: *cols,
                    limit: *limit,
                    scan_lines: *scan_lines,
                },
                false,
            ),
            // Reading the command of a program changes nothing either.
            ShellCommand::ResumeArgs { terminal, names } => (
                R::ResumeArgs {
                    terminal: one(terminal),
                    names: names.clone(),
                },
                false,
            ),
            // Waiting changes nothing either.
            ShellCommand::Wait {
                terminal,
                idle,
                done,
                blocked,
                output,
                timeout,
            } => (
                R::Wait {
                    terminal: one(terminal),
                    idle: *idle,
                    done: *done,
                    blocked: *blocked,
                    output: output.clone(),
                    timeout_secs: *timeout,
                },
                false,
            ),
            // A program changes whatever it is told to; `allow` decides, as for a new terminal, that it may go.
            ShellCommand::Exec(args) => (
                R::Exec {
                    on: args.on.clone(),
                    cwd: args.cwd.clone(),
                    env: args.env.clone(),
                    timeout_secs: args.timeout,
                    line: args.line.clone(),
                    argv: args.argv.clone(),
                    stdin: args.stdin,
                    // `run` reads the standard input just before the call, when `stdin` asks for it.
                    input: Vec::new(),
                },
                false,
            ),
            ShellCommand::Layout { command } => command.request(),
            // The three below only read, so there is nothing to force either.
            ShellCommand::Machine {
                command: MachineCommand::Ls,
            } => (R::MachineLs, false),
            // A machine added by this tool is ours; the rest is `allow`'s to refuse without `--force`.
            ShellCommand::Machine {
                command: MachineCommand::Add(args),
            } => (
                R::MachineAdd {
                    name: args.name.clone(),
                    ssh: args.ssh.clone(),
                    via: args.via.clone(),
                    session: args.session.clone(),
                    temporary: args.temporary,
                    endpoints: args.endpoints.clone(),
                },
                false,
            ),
            ShellCommand::Machine {
                command: MachineCommand::Rm(aim),
            } => (
                R::MachineRm {
                    machine: aim.machine.clone(),
                },
                aim.force,
            ),
            ShellCommand::Machine {
                command: MachineCommand::Connect(aim),
            } => (
                R::MachineConnect {
                    machine: aim.machine.clone(),
                },
                aim.force,
            ),
            ShellCommand::Machine {
                command: MachineCommand::Rename(args),
            } => (
                R::MachineRename {
                    machine: args.machine.clone(),
                    name: args.name.clone(),
                },
                args.force,
            ),
            ShellCommand::File {
                command:
                    FileCommand::Read {
                        path,
                        on,
                        cwd,
                        offset,
                        limit,
                    },
            } => (
                R::FileRead {
                    on: on.clone(),
                    path: path.clone(),
                    cwd: cwd.clone(),
                    offset: *offset,
                    limit: *limit,
                },
                false,
            ),
            ShellCommand::File {
                command:
                    FileCommand::Edit {
                        path,
                        old,
                        new,
                        on,
                        cwd,
                    },
            } => (
                R::FileEdit {
                    on: on.clone(),
                    path: path.clone(),
                    cwd: cwd.clone(),
                    old: old.clone(),
                    new: new.clone(),
                },
                false,
            ),
            ShellCommand::File {
                command:
                    FileCommand::Write {
                        path,
                        from,
                        stdin,
                        replace,
                        on,
                        cwd,
                    },
            } => (
                R::FileWrite {
                    on: on.clone(),
                    path: path.clone(),
                    cwd: cwd.clone(),
                    replace: *replace,
                    from: from.clone(),
                    stdin: *stdin,
                    // `run` reads the file or the standard input before the connection.
                    input: Vec::new(),
                },
                false,
            ),
            ShellCommand::Doc {
                command: DocCommand::Get { name, on },
            } => (
                R::DocGet {
                    on: on.clone(),
                    name: name.clone(),
                },
                false,
            ),
            ShellCommand::Doc {
                command:
                    DocCommand::Set {
                        name,
                        version,
                        value,
                        stdin,
                        on,
                    },
            } => (
                R::DocSet {
                    on: on.clone(),
                    name: name.clone(),
                    version: *version,
                    value: value.clone(),
                    stdin: *stdin,
                    // `run` reads the standard input before the connection, when `stdin` asks for it.
                    input: Vec::new(),
                },
                false,
            ),
            _ => return None,
        })
    }
}

/// The commands of `machine`.
#[derive(Subcommand, Debug)]
enum MachineCommand {
    /// List the machines the backend reaches: its own host first, then the ones added to it. `--on` of `file read`
    /// and `doc get` takes a name or an id from this list.
    Ls,
    /// Add a machine. herdr-core needs `--ssh` or `--via` and connects the machine itself; Rex needs a name and
    /// `--endpoint` and only stores the addresses (it does not connect a listed host). Prints the machine as saved.
    Add(MachineAddArgs),
    /// Remove a machine this tool added; its terminals there keep running. Another machine needs `--force`.
    Rm(MachineAim),
    /// Dial a machine this tool added again now and print how it ended up. herdr-core only (a Rex client dials a
    /// host by itself, so this ends with exit status 3).
    Connect(MachineAim),
    /// Give a machine this tool added a new name; it keeps its id and its terminals. Another machine needs
    /// `--force`. Addresses that use the old name stop working. Prints the machine as saved.
    Rename(MachineRenameArgs),
}

/// The arguments of `machine rename`.
#[derive(clap::Args, Debug)]
struct MachineRenameArgs {
    /// The machine: an id or a name from `machine ls`.
    machine: String,
    /// The new name. herdr-core refuses one another machine has; Rex compares without case and allows 64 characters.
    name: String,
    /// Rename a machine that this tool did not add.
    #[arg(long)]
    force: bool,
}

/// The arguments of `machine add`. Which of them count depends on the backend; the library refuses the others before
/// it sends anything (exit status 2).
#[derive(clap::Args, Debug)]
struct MachineAddArgs {
    /// The name to show. Rex needs it; herdr-core makes one from the destination when it is left out.
    name: Option<String>,

    /// herdr-core: an ssh destination (`user@host`, `user@host:port`, or a name from the ssh configuration).
    #[arg(long, value_name = "DESTINATION", conflicts_with = "via")]
    ssh: Option<String>,

    /// herdr-core: a command that runs a shell line on the machine, given to it as the last argument (needs a name).
    #[arg(long, value_name = "COMMAND")]
    via: Option<String>,

    /// herdr-core: the session on that machine (its default one when left out).
    #[arg(long, value_name = "SESSION")]
    session: Option<String>,

    /// herdr-core: a short-lived machine.
    #[arg(long)]
    temporary: bool,

    /// Rex: an address that reaches the host; repeat it for more, in the order to try them.
    #[arg(long = "endpoint", value_name = "ADDRESS")]
    endpoints: Vec<String>,
}

/// The machine a command acts on.
#[derive(clap::Args, Debug)]
struct MachineAim {
    /// The machine: an id or a name from `machine ls`.
    machine: String,
    /// Change a machine that this tool did not add.
    #[arg(long)]
    force: bool,
}

/// The arguments of `exec`.
#[derive(clap::Args, Debug)]
struct ExecArgs {
    /// The machine, by name or id from `machine ls` (the backend's own host without it).
    #[arg(long, value_name = "MACHINE")]
    on: Option<String>,

    /// The working directory on the machine (its home without it).
    #[arg(long, value_name = "DIR")]
    cwd: Option<String>,

    /// A variable for the program, as `NAME=VALUE`. May be given more than once. Anyone who can list the machine's
    /// processes can read it, so a secret goes in through `--stdin`.
    #[arg(long, value_name = "NAME=VALUE")]
    env: Vec<String>,

    /// The longest the program may run, in seconds (default 60).
    #[arg(long, value_name = "SECONDS")]
    timeout: Option<f64>,

    /// Send this tool's standard input to the program (at most 8 MiB), then close the program's input.
    #[arg(long)]
    stdin: bool,

    /// One line for the machine's own shell (`sh -c`), for pipes and variables. Use it or a program after `--`.
    #[arg(long, value_name = "TEXT", conflicts_with = "argv")]
    line: Option<String>,

    /// The program and its arguments, after `--`, passed as they are (never joined into a shell line).
    #[arg(last = true)]
    argv: Vec<String>,
}

/// The commands of `file`.
#[derive(Subcommand, Debug)]
enum FileCommand {
    /// Replace exact texts in a text file, all of them or none. Give `--old` and `--new` in pairs, in the same order;
    /// each old text must be in the file exactly once as it was before the edit (a text that is missing, found twice
    /// or overlapping another is a `conflict` and the file is unchanged: read it again and retry). An empty `--new`
    /// deletes the text. The file keeps its permissions and is swapped in one step. The path must be absolute, or
    /// `--cwd` must say where it starts. Needs a connection saved with `--write`. Only herdr-core can; Rex ends with
    /// exit status 3. Prints the path and the new size.
    Edit {
        /// The file: absolute, or relative to `--cwd`.
        path: String,
        /// The text to replace, exactly as it is in the file (a newline inside needs the shell's `$'...'`). Repeat it
        /// for more replacements.
        #[arg(long, value_name = "TEXT", required = true, allow_hyphen_values = true)]
        old: Vec<String>,
        /// What takes its place, in the order of the `--old` options; empty to delete the text.
        #[arg(long, value_name = "TEXT", required = true, allow_hyphen_values = true)]
        new: Vec<String>,
        /// The machine, by name or id from `machine ls` (the backend's own host without it).
        #[arg(long, value_name = "MACHINE")]
        on: Option<String>,
        /// The folder a relative path starts from.
        #[arg(long, value_name = "DIR")]
        cwd: Option<String>,
    },
    /// Write a whole file on a machine from a file of this computer or from the standard input (any bytes, at most
    /// 8 MiB). Without `--replace` it only makes a file that is not there: a file, a folder or anything else at the
    /// path is a `conflict` (exit status 1) and nothing is written. With `--replace` the file is replaced in one step
    /// and keeps its permissions. Folders that are missing on the way are made. The path must be absolute, or `--cwd`
    /// must say where it starts. Needs a connection saved with `--write`. Only herdr-core can; Rex ends with exit
    /// status 3. Prints the path and the size.
    Write {
        /// The file to make on the machine: absolute, or relative to `--cwd`.
        path: String,
        /// The file on this computer whose content is written.
        #[arg(
            long,
            value_name = "PATH",
            conflicts_with = "stdin",
            required_unless_present = "stdin"
        )]
        from: Option<String>,
        /// Write what comes from the standard input instead.
        #[arg(long)]
        stdin: bool,
        /// Replace the file when it is already there.
        #[arg(long)]
        replace: bool,
        /// The machine, by name or id from `machine ls` (the backend's own host without it).
        #[arg(long, value_name = "MACHINE")]
        on: Option<String>,
        /// The folder a relative path starts from.
        #[arg(long, value_name = "DIR")]
        cwd: Option<String>,
    },
    /// Print lines of a text file, as they are in the file. The core refuses a file that is not text (exit status 2).
    Read {
        /// The file: absolute, or relative to `--cwd`.
        path: String,
        /// The machine, by name or id from `machine ls` (the backend's own host without it).
        #[arg(long, value_name = "MACHINE")]
        on: Option<String>,
        /// The folder a relative path starts from.
        #[arg(long, value_name = "DIR")]
        cwd: Option<String>,
        /// The first line to read, counted from 1 (the start without it).
        #[arg(long, value_name = "LINE", value_parser = clap::value_parser!(u64).range(1..))]
        offset: Option<u64>,
        /// How many lines to read at most (the core's own limit without it).
        #[arg(long, value_name = "N")]
        limit: Option<u64>,
    },
}

/// The commands of `doc`.
#[derive(Subcommand, Debug)]
enum DocCommand {
    /// Print a document and its version. A document that was never written has version 0 and no value.
    Get {
        /// The document's name.
        name: String,
        /// The machine, by name or id from `machine ls` (the backend's own host without it).
        #[arg(long, value_name = "MACHINE")]
        on: Option<String>,
    },
    /// Write a document, only if nobody wrote it since you read it. Say the version you read (0 for a document that
    /// was never written); a newer one makes the write fail with `conflict` and nothing changes. The value is JSON,
    /// at most 1 MiB, and cannot be `null` (that would delete the document). Prints the new version.
    Set {
        /// The document's name.
        name: String,
        /// The version you read with `doc get`; there is no default, so a write is never blind.
        #[arg(long, value_name = "N")]
        version: u64,
        /// The new value, as JSON text (a string needs its quotes: `'"text"'`).
        #[arg(
            long,
            value_name = "JSON",
            conflicts_with = "stdin",
            required_unless_present = "stdin"
        )]
        value: Option<String>,
        /// Read the new value, as JSON text, from the standard input (at most 1 MiB).
        #[arg(long)]
        stdin: bool,
        /// The machine, by name or id from `machine ls` (the backend's own host without it).
        #[arg(long, value_name = "MACHINE")]
        on: Option<String>,
    },
}

/// The commands of `layout`. Every terminal they name must have been made by this tool, unless `--force` is given.
#[derive(Subcommand, Debug)]
enum LayoutCommand {
    /// Start a shell beside a terminal: the terminal's space is divided and the new shell takes one part. Prints the
    /// new terminal's address.
    Split {
        /// The terminal to split: an address from `ls`.
        anchor: String,
        /// Where the new terminal goes.
        #[arg(long, value_enum, default_value = "right")]
        place: term::Place,
        /// The share the left or upper part gets, above 0 and below 1 (an even split without it).
        #[arg(long, value_name = "SHARE")]
        ratio: Option<f32>,
        /// Change a terminal that this tool did not make.
        #[arg(long)]
        force: bool,
    },
    /// Move a terminal into a new split beside another one. It may come from another window of the same session.
    Move {
        /// The terminal to move: an address from `ls`.
        terminal: String,
        /// The terminal to place it beside: an address from `ls`.
        anchor: String,
        /// Where the moved terminal goes.
        #[arg(long, value_enum, default_value = "right")]
        place: term::Place,
        /// The share the left or upper part gets, above 0 and below 1 (an even split without it).
        #[arg(long, value_name = "SHARE")]
        ratio: Option<f32>,
        /// Change a terminal that this tool did not make.
        #[arg(long)]
        force: bool,
    },
    /// Swap the places of two terminals. Only the two move; the splits and their sizes stay.
    Swap {
        /// One terminal: an address from `ls`.
        first: String,
        /// The other terminal: an address from `ls`.
        second: String,
        /// Change terminals that this tool did not make.
        #[arg(long)]
        force: bool,
    },
    /// Move the border between two terminals. Name the one on the left (or above) first.
    Resize {
        /// The terminal on the left of the border, or above it: an address from `ls`.
        before: String,
        /// The terminal on the right of the border, or below it: an address from `ls`.
        after: String,
        /// How the two sit: side by side (`horizontal`) or one above the other (`vertical`).
        #[arg(long, value_enum)]
        along: term::Along,
        /// The share the left or upper part gets, above 0 and below 1.
        #[arg(long, value_name = "SHARE")]
        ratio: f32,
        /// Change terminals that this tool did not make.
        #[arg(long)]
        force: bool,
    },
    /// Add a window with one shell to the session of a terminal, without taking the view of anyone who looks at the
    /// session. Prints the window and the new terminal's address.
    NewWindow {
        /// Any terminal of that session: an address from `ls`.
        terminal: String,
        /// Change a session whose terminal this tool did not make.
        #[arg(long)]
        force: bool,
    },
}

impl LayoutCommand {
    /// What the command asks of a backend.
    ///
    /// Returns the request and whether `--force` was given.
    // TEST:cli_terminals[a_request_becomes_a_command]
    fn request(&self) -> (term::Request, bool) {
        use term::LayoutRequest as L;
        let (request, force) = match self {
            LayoutCommand::Split {
                anchor,
                place,
                ratio,
                force,
            } => (
                L::Split {
                    anchor: anchor.clone(),
                    place: *place,
                    ratio: *ratio,
                },
                *force,
            ),
            LayoutCommand::Move {
                terminal,
                anchor,
                place,
                ratio,
                force,
            } => (
                L::Move {
                    terminal: terminal.clone(),
                    anchor: anchor.clone(),
                    place: *place,
                    ratio: *ratio,
                },
                *force,
            ),
            LayoutCommand::Swap {
                first,
                second,
                force,
            } => (
                L::Swap {
                    first: first.clone(),
                    second: second.clone(),
                },
                *force,
            ),
            LayoutCommand::Resize {
                before,
                after,
                along,
                ratio,
                force,
            } => (
                L::Resize {
                    before: before.clone(),
                    after: after.clone(),
                    along: *along,
                    ratio: *ratio,
                },
                *force,
            ),
            LayoutCommand::NewWindow { terminal, force } => (
                L::NewWindow {
                    terminal: terminal.clone(),
                },
                *force,
            ),
        };
        (term::Request::Layout(request), force)
    }
}

/// The terminal a command acts on.
#[derive(clap::Args, Debug)]
struct Aim {
    /// The terminal: an address from `ls`.
    terminal: String,
    /// Change a terminal that this tool did not make.
    #[arg(long)]
    force: bool,
}

/// The arguments of `run`.
#[derive(clap::Args, Debug)]
struct RunArgs {
    /// The working directory on the backend's computer.
    #[arg(long, value_name = "DIR")]
    cwd: Option<String>,

    /// A label for the new terminal, as `key=value`. May be given more than once.
    #[arg(long, value_name = "KEY=VALUE")]
    label: Vec<String>,

    /// Put a shell in the place of the program when it is lost, so the terminal stays.
    #[arg(long)]
    keep: bool,

    /// The size of the new terminal, as COLUMNSxROWS.
    #[arg(long, value_name = "COLSxROWS")]
    size: Option<String>,

    /// The program and its arguments, after `--`. Without one the machine's own shell starts.
    #[arg(last = true)]
    argv: Vec<String>,
}

/// The arguments of `use`.
#[derive(clap::Args, Debug)]
struct UseArgs {
    /// The name of the connection (letters, digits, `-` and `_`). Alone it makes a saved connection current; with
    /// `--herdr` or `--rex` it saves one; without it the current one is shown.
    name: Option<String>,

    /// Allow commands that change terminals on this connection. Without an address it changes a saved connection.
    #[arg(long)]
    write: bool,

    /// List the saved connections.
    #[arg(long)]
    list: bool,

    /// Forget the named connection.
    #[arg(long)]
    forget: bool,

    /// The address to save: `--herdr` or `--rex`, and the `ssh` settings of a Rex address.
    #[command(flatten)]
    address: AddressArgs,
}

/// The commands of `scratch`.
#[derive(Subcommand, Debug)]
enum ScratchCommand {
    /// Start a scratch backend of its own that stays until `scratch stop` (its folder is `/tmp/dgr-s<pid>-<kind>`).
    Start(ScratchStart),
    /// Stop a kept scratch backend and remove its folder. Names the instance when more than one is kept.
    Stop {
        /// The instance, as `scratch list` shows it; without it the only kept instance is stopped.
        id: Option<String>,
    },
    /// List the kept scratch backends.
    List,
}

/// The arguments of `scratch start`.
#[derive(clap::Args, Debug)]
struct ScratchStart {
    /// The backend to start.
    #[arg(value_enum)]
    backend: BackendChoice,

    /// The `hc` program for a scratch herdr-core (else the environment variable DOGR_SHELL_HC).
    #[arg(long, value_name = "PATH")]
    hc: Option<PathBuf>,

    /// The Rex server program for a scratch Rex (else the environment variable DOGR_SHELL_REX).
    #[arg(long, value_name = "PATH")]
    rex_program: Option<PathBuf>,

    /// Save a connection of this name to the instance (changes allowed) and make it the current one.
    #[arg(long = "use", value_name = "NAME")]
    use_name: Option<String>,
}

/// The commands of `bench`.
#[derive(Subcommand, Debug)]
enum BenchCommand {
    /// Run one scenario and print JSON Lines: one record per sample and one summary per series. A short summary
    /// for a person goes to standard error.
    // Boxed: the arguments of a run (with the address of a backend) are much larger than those of `compare`.
    Run(Box<BenchRun>),
    /// Put the summaries of two runs side by side. Refuses when the two were not measured the same way.
    Compare(BenchCompare),
}

/// The arguments of `bench run`.
#[derive(clap::Args, Debug)]
struct BenchRun {
    /// The scenario to run.
    #[arg(value_enum)]
    scenario: Scenario,

    /// How many samples count (the scenario has its own default).
    #[arg(long, value_name = "N")]
    samples: Option<usize>,

    /// How many samples are thrown away first (the scenario has its own default).
    #[arg(long, value_name = "N")]
    warmup: Option<usize>,

    /// The lines of history the terminal has and the attachments ask for, as a list; one fresh terminal each.
    #[arg(long, value_name = "N[,N...]", value_delimiter = ',')]
    history: Vec<usize>,

    /// How many terminals `scale` has attached at once, as a list; one run for each count (1 to 64).
    #[arg(long, value_name = "N[,N...]", value_delimiter = ',')]
    panes: Vec<usize>,

    /// The terminal size, as COLUMNSxROWS.
    #[arg(long, value_name = "COLSxROWS", default_value = "100x30")]
    grid: String,

    /// Start a scratch instance of this backend and run on it. Without `--herdr` and `--rex` this is required.
    #[arg(long, value_enum)]
    backend: Option<BackendChoice>,

    /// The `hc` program for a scratch herdr-core (else the environment variable DOGR_SHELL_HC).
    #[arg(long, value_name = "PATH")]
    hc: Option<PathBuf>,

    /// The Rex server program for a scratch Rex (else the environment variable DOGR_SHELL_REX).
    #[arg(long, value_name = "PATH")]
    rex_program: Option<PathBuf>,

    /// The path of `dgrs` on the backend's own computer, when it is not this one (the probe runs inside the terminal).
    #[arg(long, value_name = "PATH")]
    probe_path: Option<PathBuf>,

    /// Agree to run on a backend that is already running (`--herdr` or `--rex`): the run adds and removes a terminal.
    #[arg(long)]
    allow_attach: bool,

    /// A backend that is already running, to measure instead of a scratch one (needs `--allow-attach`).
    #[command(flatten)]
    address: AddressArgs,

    /// How the run reaches a scratch backend: straight on its socket, or through one forward made by the system `ssh`
    /// to a scratch server on this computer (every scenario then runs with the forward in the way; `reconnect` is
    /// skipped). Not for the `transport` scenario, which makes its own forwards.
    #[arg(long, value_enum, default_value = "unix")]
    transport: TransportChoice,
}

/// The arguments of `bench compare`.
#[derive(clap::Args, Debug)]
struct BenchCompare {
    /// The first run's JSON Lines file.
    a: PathBuf,

    /// The second run's JSON Lines file.
    b: PathBuf,

    /// Compare even when the grid, the credit policy, the probe or the transport differ.
    #[arg(long)]
    force: bool,

    /// Accept runs that reached their backend in different ways (straight on a socket, or through an `ssh` forward) and
    /// compare them anyway: the difference is then what the way adds. A different grid, credit policy or probe is
    /// still refused.
    #[arg(long)]
    across_transport: bool,
}

/// The arguments of the hidden `probe` command.
#[derive(clap::Args, Debug)]
struct ProbeArgs {
    /// What to print before answering requests.
    #[arg(value_enum)]
    mode: ProbeMode,

    /// Lines for `history`, bytes for `flood`.
    count: Option<usize>,

    /// The run's nonce, repeated in the ready line.
    #[arg(long, default_value = "0")]
    nonce: String,
}

/// The modes of the probe program.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum ProbeMode {
    /// Print nothing first.
    Echo,
    /// Print numbered lines first.
    History,
    /// Print numbered fixed-size records first.
    Flood,
    /// Print nothing first, then report every read of the input as hex.
    Bytes,
    /// Print nothing first, then print a flood of the size a request names.
    Burst,
    /// Print nothing first, then print a numbered record at the interval a request names.
    Tick,
}

/// What a source opened into.
enum Opened {
    /// A stub or a world file: the world is data.
    Data(FixtureBackend),
    /// A running backend.
    Live(Box<dyn Terminals>),
}

/// Opens the source the command line names.
///
/// * `ctx` - the parsed command line.
///
/// Returns the opened source, or the error from reading the file or connecting.
fn open(ctx: &Ctx) -> Result<Opened, Error> {
    let (source, ssh) = ctx.source()?;
    match source {
        Source::Fixture(path) => {
            let text = std::fs::read_to_string(&path).map_err(|e| {
                // Only the kind of failure is reported, never file content.
                Error::new(
                    ErrorKind::NotFound,
                    format!("cannot read {}: {}", path.display(), e.kind()),
                )
            })?;
            Ok(Opened::Data(FixtureBackend::from_json(&text)?))
        }
        Source::Stub(Stub::Herdr) => Ok(Opened::Data(FixtureBackend::new(samples::herdr_like()))),
        Source::Stub(Stub::Rex) => Ok(Opened::Data(FixtureBackend::new(samples::rex_like()))),
        live_source => Ok(Opened::Live(live::open(&live_source, &ssh)?)),
    }
}

impl Opened {
    /// One snapshot of the world.
    fn world(&self) -> Result<World, Error> {
        match self {
            Opened::Data(backend) => backend.world(),
            Opened::Live(live) => live::snapshot(live.as_ref()),
        }
    }

    /// The commands a running backend supports; `None` for data, which has no terminals.
    fn commands(&self) -> Option<Vec<CommandName>> {
        match self {
            Opened::Data(_) => None,
            Opened::Live(live) => Some(
                CommandName::ALL
                    .into_iter()
                    .filter(|name| live.supports(*name))
                    .collect(),
            ),
        }
    }

    /// What the backend is and can do (without redaction).
    fn info(&self) -> Result<dogr_shell::BackendInfo, Error> {
        match self {
            Opened::Data(backend) => backend.info(),
            Opened::Live(live) => Ok(live::snapshot(live.as_ref())?.backend),
        }
    }
}

/// Writes a serializable value as JSON followed by a newline.
///
/// * `out` - where to write.
/// * `value` - the value to write.
/// * `pretty` - indent the output; used only when a person reads it on a terminal.
fn write_json(out: &mut impl Write, value: &impl serde::Serialize, pretty: bool) -> io::Result<()> {
    let text = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    }
    .map_err(io::Error::other)?;
    writeln!(out, "{text}")
}

/// Runs the probe program in this terminal.
///
/// * `args` - the parsed probe arguments.
///
/// Returns a transport error when the terminal cannot be used (or on a system without the probe).
// TEST:probe[the_probe_answers_requests_in_a_terminal]
fn run_probe(args: &ProbeArgs) -> Result<(), Error> {
    let mode = match args.mode {
        ProbeMode::Echo => probe::Mode::Echo,
        ProbeMode::History => probe::Mode::History(args.count.unwrap_or(0)),
        ProbeMode::Flood => probe::Mode::Flood(args.count.unwrap_or(0)),
        ProbeMode::Bytes => probe::Mode::Bytes,
        ProbeMode::Burst => probe::Mode::Burst,
        ProbeMode::Tick => probe::Mode::Tick,
    };
    #[cfg(unix)]
    {
        probe::run(mode, &args.nonce).map_err(|text| Error::new(ErrorKind::Transport, text))
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        Err(Error::new(
            ErrorKind::Unsupported,
            "the probe needs a Unix terminal",
        ))
    }
}

/// Prints the world every time it changes.
///
/// * `live` - the connection.
/// * `count` - stop after this many worlds, or never.
/// * `redact` - replace personal texts.
/// * `out` - where to write; one JSON object per line, flushed at once so a pipe sees each change when it happens.
///
/// Returns `Ok` after `count` worlds, and the reason when the backend goes away first.
// TEST:live_cli[a_scratch_core_is_shown_and_watched, a_scratch_rex_is_shown_and_watched]
fn watch_live(
    live: &dyn Live,
    count: Option<u64>,
    redact: bool,
    out: &mut impl Write,
) -> Result<(), Error> {
    let io_err = |e: io::Error| {
        Error::new(
            ErrorKind::Transport,
            format!("cannot write output: {}", e.kind()),
        )
    };
    let watch = live.watch(1)?;
    let (mut seen, mut printed) = (None, 0u64);
    while count.is_none_or(|limit| printed < limit) {
        match watch.wait_newer(seen, Duration::from_millis(500)) {
            Some(world) => {
                seen = Some((world.epoch, world.seq));
                let world = if redact { world.redacted() } else { world };
                write_json(out, &world, false).map_err(io_err)?;
                out.flush().map_err(io_err)?;
                printed += 1;
            }
            None => {
                if let WatchState::Ended(error) = watch.state() {
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

/// Runs the chosen command and writes its output.
///
/// * `cli` - the parsed command line.
/// * `out` - where to write.
/// * `is_terminal` - whether `out` is a terminal; decides between a table and JSON.
///
/// Returns the exit status of a command that worked (0, or 4 for a wait that ran out of time), or an error from the
/// backend, or an I/O error text wrapped as a transport error.
fn run_command(cli: &Cli, out: &mut impl Write, is_terminal: bool) -> Result<u8, Error> {
    match &cli.command {
        // The probe is not a view of a backend: it runs inside a terminal and talks to the benchmark.
        Command::Probe(args) => run_probe(args).map(|()| 0),
        Command::Bench { command } => run_bench(cli, command, out, is_terminal).map(|()| 0),
        Command::Use(args) => run_use(cli, args, out, is_terminal).map(|()| 0),
        Command::Scratch { command } => run_scratch(cli, command, out, is_terminal).map(|()| 0),
        Command::Version => run_version(cli, out, is_terminal).map(|()| 0),
        Command::Shell(shell) => {
            let ctx = Ctx {
                json: cli.json,
                redact: cli.redact,
                source: &shell.source,
                command: &shell.command,
            };
            run_shell(&ctx, out, is_terminal)
        }
    }
}

/// Runs a command of `shell` and writes its output.
///
/// * `ctx` - what the command line says: the way to print, the backend and the command.
/// * `out` - where to write.
/// * `is_terminal` - whether `out` is a terminal; decides between a table and JSON.
///
/// Returns the exit status of a command that worked (0, or 4 for a wait that ran out of time), or an error from the
/// backend, or an I/O error text wrapped as a transport error.
// TEST:cli_terminals[a_request_becomes_a_command]
fn run_shell(ctx: &Ctx, out: &mut impl Write, is_terminal: bool) -> Result<u8, Error> {
    if let Some((mut request, force)) = ctx.command.request() {
        // What cannot be done is said first: before a pipe or a file is read, and before any backend socket is probed
        // or `rex` is spawned. A person who pipes a large file into a request that is refused anyway should not wait.
        refuse_redaction(ctx, &request)?;
        // Conflicting sources, an empty `-c`, or bad address syntax are refused without probing a socket.
        ctx.source.check_syntax()?;
        request.check_arguments()?;
        // Sample data (`--stub`, `--fixture`), no backend chosen, or an unknown `-c` name cannot run a terminal
        // command and must be refused before waiting on standard input or opening a local file.
        ctx.source.check_terminal_source()?;
        // The input is read before any connection is made, so a slow pipe does not hold a backend open, and a too
        // long one is refused before anything is sent.
        match &mut request {
            term::Request::Exec {
                stdin: true, input, ..
            } => *input = read_input(&mut io::stdin().lock(), dogr_shell::EXEC_MAX_INPUT)?,
            // A document is at most 1 MiB of JSON text (the core's own limit).
            term::Request::DocSet {
                stdin: true, input, ..
            } => *input = read_input(&mut io::stdin().lock(), DOCUMENT_MAX_INPUT)?,
            // A file comes from a path or from the pipe; the name defaults to the file's own.
            term::Request::Put {
                file,
                stdin,
                name,
                input,
                ..
            } => {
                if let Some(path) = file {
                    *input = read_local_file(path, FILE_MAX_INPUT)?;
                    if name.is_none() {
                        *name = std::path::Path::new(path.as_str())
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(str::to_owned);
                    }
                } else if *stdin {
                    *input = read_input(&mut io::stdin().lock(), FILE_MAX_INPUT)?;
                }
            }
            // The same, for the content of a whole file: from a path of this computer or from the pipe.
            term::Request::FileWrite {
                from, stdin, input, ..
            } => {
                if let Some(path) = from {
                    *input = read_local_file(path, FILE_MAX_INPUT)?;
                } else if *stdin {
                    *input = read_input(&mut io::stdin().lock(), FILE_MAX_INPUT)?;
                }
            }
            _ => {}
        }
        // What only the finished input can show (a piped document that is not JSON) is still said before a backend
        // is looked for.
        request.check_input()?;
        return run_terminal(ctx, &request, force, out, is_terminal);
    }
    let opened = open(ctx)?;
    let result = show(ctx, &opened, out, is_terminal);
    if let Opened::Live(live) = &opened {
        live.close();
    }
    result.map(|()| 0)
}

/// Refuses `--redact` for a command whose answer is the person's own words, before anything is read or connected.
///
/// * `ctx` - what the command line says (`--redact` is read from it).
/// * `request` - the terminal command about to run.
///
/// Returns an error (exit status 2) that says why the answer cannot be redacted. It is the first step of a terminal
/// command, ahead of reading a standard input or a local file and ahead of looking for a backend, so a refused
/// request never waits for a producer and never reports a missing source instead of the real reason.
// TEST:cli_terminals[read_refuses_redaction, file_and_document_refuse_redaction, exec_refuses_redaction]
// TEST:cli_preflight[redacted_put_is_rejected_before_opening_its_source, redacted_file_write_is_rejected_before_opening_its_source, redacted_exec_is_rejected_before_reading_stdin, redacted_document_set_is_rejected_before_reading_stdin, redacted_put_is_rejected_before_reading_stdin, redacted_file_write_is_rejected_before_reading_stdin]
fn refuse_redaction(ctx: &Ctx, request: &term::Request) -> Result<(), Error> {
    if !ctx.redact {
        return Ok(());
    }
    // What a terminal shows cannot be made safe to share by replacing names.
    if matches!(
        request,
        term::Request::Read { .. }
            | term::Request::History { .. }
            | term::Request::HistoryCopy { .. }
            | term::Request::HistorySearch { .. }
    ) {
        return Err(source_error(
            "the text of a terminal cannot be redacted; leave --redact out",
        ));
    }
    // The values of a program's arguments are whatever the program put there; no name in them can be told apart.
    if matches!(request, term::Request::ResumeArgs { .. }) {
        return Err(source_error(
            "the arguments of a program cannot be redacted; leave --redact out",
        ));
    }
    // The same goes for the lines of a file and the value of a document: they are the person's own words.
    if matches!(
        request,
        term::Request::FileRead { .. }
            | term::Request::DocGet { .. }
            | term::Request::DocSet { .. }
    ) {
        return Err(source_error(
            "the text of a file or a document cannot be redacted; leave --redact out",
        ));
    }
    // The path a put, an edit or a write gives back is a folder of the person's machine.
    if matches!(
        request,
        term::Request::Put { .. }
            | term::Request::FileEdit { .. }
            | term::Request::FileWrite { .. }
    ) {
        return Err(source_error(
            "the path of a saved file cannot be redacted; leave --redact out",
        ));
    }
    // What a program wrote is the person's own too.
    if matches!(request, term::Request::Exec { .. }) {
        return Err(source_error(
            "what a program writes cannot be redacted; leave --redact out",
        ));
    }
    Ok(())
}

/// Runs a command that shows a source.
///
/// * `ctx` - what the command line says (the way to print and the command).
/// * `opened` - the opened source.
/// * `out` - where to write.
/// * `is_terminal` - whether `out` is a terminal; decides between a table and JSON.
fn show(ctx: &Ctx, opened: &Opened, out: &mut impl Write, is_terminal: bool) -> Result<(), Error> {
    let json = ctx.json || !is_terminal;
    let io_err = |e: io::Error| {
        Error::new(
            ErrorKind::Transport,
            format!("cannot write output: {}", e.kind()),
        )
    };
    match &ctx.command {
        ShellCommand::Info => {
            let mut info = opened.info()?;
            if ctx.redact {
                // Machine-scoped capabilities name machine ids, which redaction replaces.
                info = opened.world()?.redacted().backend;
            }
            let commands = opened.commands();
            if json {
                // The commands are the tool's addition to the backend's own information, and only a running backend has them.
                let mut value = serde_json::to_value(&info)
                    .map_err(|e| Error::new(ErrorKind::Transport, e.to_string()))?;
                if let (Some(commands), Some(map)) = (&commands, value.as_object_mut()) {
                    map.insert(
                        "commands".to_owned(),
                        commands.iter().map(|c| c.as_str()).collect(),
                    );
                    // A running backend is set against the version the library was tested with; the made-up
                    // version of sample data is not (`commands` is only there for a running one).
                    if let Some(tested) = render::tested_value(&info) {
                        map.insert("tested".to_owned(), tested);
                    }
                }
                write_json(out, &value, is_terminal).map_err(io_err)
            } else {
                let mut text = render::info_table(&info);
                if let Some(commands) = &commands {
                    text.push_str(&render::tested_line(&info));
                    text.push_str(&render::commands_line(commands));
                }
                write!(out, "{text}").map_err(io_err)
            }
        }
        ShellCommand::World => {
            let mut world = opened.world()?;
            if ctx.redact {
                world = world.redacted();
            }
            if json {
                write_json(out, &world, is_terminal).map_err(io_err)
            } else {
                write!(out, "{}", render::world_table(&world)).map_err(io_err)
            }
        }
        ShellCommand::Watch { count } => match opened {
            Opened::Live(live) => watch_live(live.as_ref(), *count, ctx.redact, out),
            // A world that is data never changes: it is printed once, unless `--count 0` asked for none.
            Opened::Data(_) => {
                if *count == Some(0) {
                    return Ok(());
                }
                let mut world = opened.world()?;
                if ctx.redact {
                    world = world.redacted();
                }
                write_json(out, &world, false).map_err(io_err)
            }
        },
        // The commands that are not a view of a backend are run before a source is opened (see `run`).
        _ => unreachable!("handled before the source is opened"),
    }
}

/// The error of a failed write to the output.
fn write_error(e: io::Error) -> Error {
    Error::new(
        ErrorKind::Transport,
        format!("cannot write output: {}", e.kind()),
    )
}

/// The most a document read from the standard input may be, in bytes: the core's own limit for a document.
const DOCUMENT_MAX_INPUT: usize = 1 << 20;

/// The most a file for `put` or `file write` may be, in bytes: the core's own limit for one put or one write.
const FILE_MAX_INPUT: usize = 8 << 20;

/// Reads the standard input that `exec --stdin` sends to a program, `doc set --stdin` takes as a value or `put
/// --stdin` saves as a file.
///
/// * `reader` - where the bytes come from.
/// * `limit` - the most bytes the command accepts.
///
/// Returns the bytes; `Err` (exit status 2) when there are more than the command accepts (the limit is checked here
/// too, so that a huge pipe is not read to its end), or when the input cannot be read.
// TEST:cli_terminals[exec_reads_its_input_up_to_the_limit, doc_set_reads_its_value_up_to_the_limit]
fn read_input(reader: &mut dyn io::Read, limit: usize) -> Result<Vec<u8>, Error> {
    read_bounded(reader, limit, "the standard input")
}

/// Reads at most `limit` bytes, and refuses more.
///
/// * `reader` - where the bytes come from.
/// * `limit` - the most bytes the command accepts.
/// * `what` - what is read, for the messages ("the standard input", "the file").
///
/// Returns the bytes; `Err` (exit status 2) for more than `limit`, and a transport error when reading fails.
fn read_bounded(reader: &mut dyn io::Read, limit: usize, what: &str) -> Result<Vec<u8>, Error> {
    use io::Read;
    let mut bytes = Vec::new();
    // One byte more than the limit is enough to know that it is exceeded.
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::new(ErrorKind::Transport, format!("cannot read {what}: {e}")))?;
    if bytes.len() > limit {
        return Err(source_error(&format!(
            "{what} is longer than {} MiB; send less, or put the data in a file on the machine",
            limit >> 20
        )));
    }
    Ok(bytes)
}

/// Reads a file of this computer for `put --file` and `file write --from`.
///
/// * `path` - the file.
/// * `limit` - the most bytes the command accepts.
///
/// Returns the bytes; `Err` (exit status 2) for a path that is not a regular file (a folder or a pipe: use `--stdin`
/// for a pipe), a file over the limit (said before it is read), or a file that cannot be read.
// TEST:cli_terminals[put_reads_a_file_up_to_the_limit]
fn read_local_file(path: &str, limit: usize) -> Result<Vec<u8>, Error> {
    let cannot = |e: io::Error| source_error(&format!("cannot read {path}: {e}"));
    let meta = std::fs::metadata(path).map_err(cannot)?;
    if !meta.is_file() {
        return Err(source_error(&format!(
            "{path} is not a regular file; for a pipe, use --stdin"
        )));
    }
    if meta.len() > limit as u64 {
        return Err(source_error(&format!(
            "{path} is {} bytes; at most {limit} (8 MiB) can be sent at once",
            meta.len()
        )));
    }
    let mut file = std::fs::File::open(path).map_err(cannot)?;
    read_bounded(&mut file, limit, "the file")
}

/// Runs a terminal command on the chosen backend and writes its envelope (or, on a terminal, the plain answer).
///
/// * `ctx` - the parsed command line.
/// * `request` - what to do.
/// * `force` - allow a change to a terminal this tool did not make.
/// * `out` - where to write.
/// * `is_terminal` - whether `out` is a terminal; decides between a table and JSON.
///
/// Returns the command's error when it failed (after printing the envelope in JSON mode, so a script sees the
/// library's error); or an error that came before a connection existed (no backend chosen, cannot connect), which has
/// no envelope.
// TEST:cli_terminals[a_terminal_command_with_no_backend_is_refused]
// TEST:live_terminals[every_command_runs_through_the_tool_on_both_backends]
fn run_terminal(
    ctx: &Ctx,
    request: &term::Request,
    force: bool,
    out: &mut impl Write,
    is_terminal: bool,
) -> Result<u8, Error> {
    // The refusals of `--redact` and the checks of the command line alone have been made by `run_shell`, before any
    // input was read (see `refuse_redaction`, `SourceArgs::check_terminal_source` and `term::Request::check_arguments`).
    let chosen = ctx
        .saved_choice(ctx.named_source()?)?
        .ok_or_else(term::no_backend)?;
    let dir = saved::config_dir()?;
    let terminals = live::open(&chosen.source, &chosen.ssh)?;
    let mut done = term::run(&chosen, terminals.as_ref(), request, force, &dir);
    terminals.close();
    for warning in &done.warnings {
        eprintln!("warning: {warning}");
    }
    if ctx.redact {
        // Only the lists of terminals carry names and addresses of the person's own; the saved name is theirs too.
        done.envelope.backend.connection = None;
        if let Ok(reply) = &mut done.envelope.outcome {
            match reply {
                Reply::Ls(entries) => *entries = TerminalEntry::redact_all(entries),
                Reply::MachineLs(machines) => *machines = MachineEntry::redact_all(machines),
                Reply::Get(entry) => {
                    if let Some(first) = TerminalEntry::redact_all(std::slice::from_ref(entry))
                        .into_iter()
                        .next()
                    {
                        *entry = first;
                    }
                }
                // The machine an add, a connect or a rename gives back has the same personal names as one of the list.
                Reply::MachineAdd(entry)
                | Reply::MachineConnect(entry)
                | Reply::MachineRename(entry) => {
                    if let Some(first) = MachineEntry::redact_all(std::slice::from_ref(entry))
                        .into_iter()
                        .next()
                    {
                        *entry = first;
                    }
                }
                _ => {}
            }
        }
    }
    let json = ctx.json || !is_terminal;
    match &done.envelope.outcome {
        Ok(reply) => {
            if json {
                write_json(out, &done.envelope, is_terminal).map_err(write_error)?;
            } else if let Reply::Exec(outcome) = reply {
                // The streams go where a shell would send them, so `dgrs shell exec ... | next` and `2>file` work.
                render::write_exec(outcome, out, &mut io::stderr()).map_err(write_error)?;
            } else {
                write!(out, "{}", render::reply_table(reply)).map_err(write_error)?;
            }
            Ok(term::reply_status(reply))
        }
        Err(error) => {
            if json {
                write_json(out, &done.envelope, is_terminal).map_err(write_error)?;
            }
            Err(error.clone())
        }
    }
}

/// Runs `use`: saves, selects, forgets or lists the saved connections, then shows how they stand.
///
/// * `cli` - the parsed command line (the way to print).
/// * `args` - the arguments of `use` (`--herdr`, `--rex` and the `ssh` flags name the address to save).
/// * `out` - where to write.
/// * `is_terminal` - whether `out` is a terminal; decides between a table and JSON.
///
/// Returns an error when the request does not make sense (the person must change it), or the file cannot be read or
/// written.
// TEST:cli_terminals[a_connection_is_saved_selected_and_forgotten, use_refuses_what_does_not_make_sense]
fn run_use(
    cli: &Cli,
    args: &UseArgs,
    out: &mut impl Write,
    is_terminal: bool,
) -> Result<(), Error> {
    // Validate the requested action, name and address flags before reading `connections.json`, so an invalid command
    // line exits 2 even when the address book on disk is damaged.
    enum UseAction<'a> {
        Show,
        Forget(&'a str),
        Save(&'a str, SavedConnection),
        AllowWrite(&'a str),
        Select(&'a str),
    }

    // `use` has no --stub or --fixture of its own, so the only addresses it can be given are a herdr-core, a
    // dogr-backend and a Rex.
    let address = args.address.is_named();
    let has_ssh = args.address.has_ssh();
    let name = args.name.as_deref();
    let action = match (name, address, args.list, args.forget) {
        (_, _, true, false) if name.is_none() && !address && !args.write => UseAction::Show,
        (Some(name), false, false, true) if !args.write => UseAction::Forget(name),
        (Some(name), true, false, false) => {
            saved::check_name(name)?;
            // The three address flags exclude each other; the check names the flags the person typed.
            args.address.check_syntax()?;
            let connection = match args.address.dogr_backend.as_ref() {
                Some(session) => SavedConnection::from_dogr_flag(
                    session.as_deref(),
                    &args.address.ssh(),
                    args.write,
                )?,
                None => SavedConnection::from_flags(
                    args.address
                        .herdr
                        .as_ref()
                        .map(|session| session.as_deref()),
                    args.address.rex.as_ref().map(|address| address.as_deref()),
                    &args.address.ssh(),
                    args.write,
                )?,
            };
            UseAction::Save(name, connection)
        }
        // `--write` alone turns the permission on for a connection that is already saved.
        (Some(name), false, false, false) if args.write => UseAction::AllowWrite(name),
        (Some(name), false, false, false) => UseAction::Select(name),
        (None, false, false, false) if !args.write => UseAction::Show,
        _ => {
            return Err(source_error(
                "use: `dgrs use NAME --herdr[=SESSION]|--dogr-backend[=SESSION]|--rex[=ADDRESS] [--write]` saves, `dgrs use NAME` selects, \
                 `dgrs use NAME --write` allows changes, `dgrs use NAME --forget` forgets, `dgrs use --list` lists",
            ));
        }
    };
    if has_ssh && !matches!(action, UseAction::Save(_, _)) {
        return Err(source_error(
            "--ssh-config and --ssh-identity apply only when saving an ssh:// Rex address",
        ));
    }

    let dir = saved::config_dir()?;
    let mut saved = Saved::load(&dir)?;
    let changed = match action {
        UseAction::Show => false,
        UseAction::Forget(name) => {
            saved.forget(name)?;
            true
        }
        UseAction::Save(name, connection) => {
            saved.save(name, connection)?;
            true
        }
        UseAction::AllowWrite(name) => {
            let mut connection = saved.get(name)?.clone();
            connection.write = true;
            saved.save(name, connection)?;
            true
        }
        UseAction::Select(name) => {
            saved.select(name)?;
            true
        }
    };
    if changed {
        saved.store(&dir)?;
    }
    if cli.json || !is_terminal {
        write_json(out, &render::connections_value(&saved, cli.redact), false).map_err(write_error)
    } else {
        write!(out, "{}", render::connections_table(&saved, cli.redact)).map_err(write_error)
    }
}

/// Runs a `scratch` command.
///
/// * `cli` - the parsed command line (the way to print).
/// * `command` - the scratch command.
/// * `out` - where to write.
/// * `is_terminal` - whether `out` is a terminal; decides between a table and JSON.
///
/// Returns an error when the request is wrong, a program is missing or an instance would not start or stop; a stop that
/// leaves a process behind prints the answer and then fails.
// TEST:cli_scratch[scratch_commands_ask_for_what_they_need], live_scratch[a_kept_core_outlives_its_starter_and_is_stopped_by_name]
#[cfg(unix)]
fn run_scratch(
    cli: &Cli,
    command: &ScratchCommand,
    out: &mut impl Write,
    is_terminal: bool,
) -> Result<(), Error> {
    use crate::scratch;
    let human = is_terminal && !cli.json;
    match command {
        ScratchCommand::Start(args) => {
            // Check local flags before requiring a config directory or resolving the backend program.
            scratch::check_program_flags(
                args.backend,
                args.hc.as_deref(),
                args.rex_program.as_deref(),
            )?;
            if let Some(name) = args.use_name.as_deref() {
                saved::check_name(name)?;
            }
            // The saved file is only needed (and only an error when missing) with `--use`.
            let dir = match &args.use_name {
                Some(_) => Some(saved::config_dir()?),
                None => None,
            };
            let started = scratch::start(
                args.backend,
                args.hc.as_deref(),
                args.rex_program.as_deref(),
                args.use_name.as_deref(),
                dir.as_deref(),
            )?;
            if human {
                write!(out, "{}", scratch::started_table(&started)).map_err(write_error)
            } else {
                write_json(out, &scratch::started_value(&started), false).map_err(write_error)
            }
        }
        ScratchCommand::List => {
            let instances = scratch::list();
            if human {
                write!(out, "{}", scratch::list_table(&instances)).map_err(write_error)
            } else {
                write_json(out, &scratch::list_value(&instances), false).map_err(write_error)
            }
        }
        ScratchCommand::Stop { id } => {
            let stopped = scratch::stop(id.as_deref(), saved::config_dir().ok().as_deref())?;
            let shown = if human {
                write!(out, "{}", scratch::stopped_table(&stopped)).map_err(write_error)
            } else {
                write_json(out, &scratch::stopped_value(&stopped), false).map_err(write_error)
            };
            shown?;
            if stopped.left.is_empty() {
                Ok(())
            } else {
                Err(Error::new(
                    ErrorKind::Transport,
                    format!(
                        "{} is stopped but {} process(es) of it are still running",
                        stopped.kept.id,
                        stopped.left.len()
                    ),
                ))
            }
        }
    }
}

/// Scratch backends are made of Unix processes and sockets.
#[cfg(not(unix))]
fn run_scratch(
    _cli: &Cli,
    _command: &ScratchCommand,
    _out: &mut impl Write,
    _is_terminal: bool,
) -> Result<(), Error> {
    Err(Error::new(
        ErrorKind::Unsupported,
        "scratch backends need a Unix system",
    ))
}

/// Runs `version`: the version of the tool and the library, and the backend versions they were tested with.
///
/// * `cli` - the parsed command line (the way to print).
/// * `out` - where to write.
/// * `is_terminal` - whether `out` is a terminal; decides between a table and JSON.
///
/// Returns an error only when the output cannot be written. It contacts no backend.
// TEST:cli[version_prints_the_tool_the_library_and_the_tested_backends]
fn run_version(cli: &Cli, out: &mut impl Write, is_terminal: bool) -> Result<(), Error> {
    let tool = env!("CARGO_PKG_VERSION");
    if cli.json || !is_terminal {
        write_json(out, &render::version_value(tool), false).map_err(write_error)
    } else {
        write!(out, "{}", render::version_table(tool)).map_err(write_error)
    }
}

/// Runs a `bench` command.
///
/// * `cli` - the parsed command line.
/// * `command` - the bench command.
/// * `out` - where to write.
/// * `is_terminal` - whether `out` is a terminal; decides between a table and JSON for `compare`.
// TEST:cli[bench_asks_for_a_backend, bench_compare_reads_two_files]
fn run_bench(
    cli: &Cli,
    command: &BenchCommand,
    out: &mut impl Write,
    is_terminal: bool,
) -> Result<(), Error> {
    match command {
        BenchCommand::Run(args) => {
            let grid = bench::parse_grid(&args.grid)?;
            let probe_exe = match &args.probe_path {
                Some(path) => path.clone(),
                None => std::env::current_exe().map_err(|e| {
                    Error::new(
                        ErrorKind::NotFound,
                        format!("cannot find this program: {}", e.kind()),
                    )
                })?,
            };
            let mut plan = Plan::new(args.scenario, grid, probe_exe);
            if let Some(samples) = args.samples {
                plan.samples = samples;
            }
            if let Some(warmup) = args.warmup {
                plan.warmup = warmup;
            }
            if !args.history.is_empty() {
                plan.histories = args.history.clone();
            }
            if !args.panes.is_empty() {
                plan.panes = args.panes.clone();
            }
            // Validate plan options, address syntax and target flag combinations before probing sockets or spawning
            // a scratch backend.
            plan.check()?;
            args.address.check_syntax()?;
            bench::check_target_flags(
                args.address.is_named(),
                args.backend,
                args.allow_attach,
                args.transport,
                args.scenario,
            )?;
            let target = Target {
                named: args.address.named()?,
                ssh: args.address.ssh(),
                backend: args.backend,
                hc: args.hc.clone(),
                rex_program: args.rex_program.clone(),
                allow_attach: args.allow_attach,
                transport: args.transport,
            };
            let mut notes = io::stderr().lock();
            bench::run_target(&target, &plan, out, &mut notes)
        }
        BenchCommand::Compare(args) => {
            let read = |path: &PathBuf| -> Result<_, Error> {
                let text = std::fs::read_to_string(path).map_err(|e| {
                    Error::new(
                        ErrorKind::NotFound,
                        format!("cannot read {}: {}", path.display(), e.kind()),
                    )
                })?;
                let (rows, repeated) = compare::read_summaries(&text)?;
                for key in repeated {
                    eprintln!(
                        "warning: {} has more than one run of {} {} history={}; the last one is used",
                        path.display(),
                        key.scenario,
                        key.metric,
                        key.history_lines
                    );
                }
                Ok(rows)
            };
            let (a, b) = (read(&args.a)?, read(&args.b)?);
            let comparison = compare::compare_across(&a, &b, args.force, args.across_transport)?;
            for warning in &comparison.warnings {
                eprintln!("warning: {warning}");
            }
            let io_err = |e: io::Error| {
                Error::new(
                    ErrorKind::Transport,
                    format!("cannot write output: {}", e.kind()),
                )
            };
            if cli.json || !is_terminal {
                write_json(out, &compare::to_json(&comparison), is_terminal).map_err(io_err)
            } else {
                let (label_a, label_b) = (compare::label_of(&a), compare::label_of(&b));
                write!(
                    out,
                    "{}",
                    compare::render_table(&comparison, &label_a, &label_b)
                )
                .map_err(io_err)
            }
        }
    }
}

/// The command word a person typed outside `shell` that `shell` has, such as `ls` in `dgrs ls`.
///
/// * `error` - what the parser said about a command line it could not follow.
///
/// Returns the word when the error is an unknown first word that names a command of `shell`; `None` for every other
/// error, so the tip appears only where it helps.
// TEST:cli[a_backend_command_outside_shell_gets_a_tip]
fn backend_word(error: &clap::Error) -> Option<String> {
    use clap::CommandFactory;
    use clap::error::{ContextKind, ContextValue, ErrorKind as ClapKind};
    if error.kind() != ClapKind::InvalidSubcommand {
        return None;
    }
    let Some(ContextValue::String(word)) = error.get(ContextKind::InvalidSubcommand) else {
        return None;
    };
    let root = Cli::command();
    let shell = root.find_subcommand("shell")?;
    shell.find_subcommand(word)?;
    Some(word.clone())
}

/// The name this tool answers to when a program carries it (design D55).
pub const PROGRAM_NAME: &str = "dgrs";

/// Tells whether a program was started under the tool's name; a host program that carries the command line asks this
/// of its own `argv[0]` before it does anything else.
///
/// Only the file name counts, so `dgrs`, `/usr/local/bin/dgrs` and a symbolic link named `dgrs` all match, and `dgr-old` or
/// `dogr-app` do not. A `.exe` ending is ignored so the rule is the same on every system.
///
/// # Parameters
/// - `argv0`: the first word of the command line as the system gave it (`std::env::args_os().next()`).
///
/// # Returns
/// `true` when the program was started as `dgrs`.
// TEST:cli[a_program_started_as_dgrs_is_recognised]
pub fn is_program_name(argv0: &std::ffi::OsStr) -> bool {
    let name = std::path::Path::new(argv0)
        .file_name()
        .and_then(std::ffi::OsStr::to_str);
    matches!(name, Some(PROGRAM_NAME) | Some("dgrs.exe"))
}

/// Runs the command line of this process: parses it, runs the command and turns an error into an exit status: 2 when the
/// command line cannot be followed (the person must change it), 3 when the backend cannot do what was asked, 1 for
/// everything else (see [`term::exit_code`]). A wait that ran out of time worked and has the status 4
/// (see [`term::reply_status`]). It prints to the process's own output and error streams.
///
/// # Returns
/// The exit status the process should end with.
pub fn run() -> u8 {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let _ = error.print();
            if let Some(word) = backend_word(&error) {
                eprintln!(
                    "tip: commands that talk to a backend go behind `shell`: dgrs shell {word} ..."
                );
            }
            return u8::try_from(error.exit_code()).unwrap_or(2);
        }
    };
    let stdout = io::stdout();
    let is_terminal = stdout.is_terminal();
    let mut out = stdout.lock();
    match run_command(&cli, &mut out, is_terminal) {
        Ok(status) => status,
        Err(error) => {
            eprintln!("error: {error}");
            term::exit_code(&error)
        }
    }
}

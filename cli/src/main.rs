//! `dgr`: shows what a terminal backend reports, and measures it.
//!
//! The commands `info` and `world` are served by a stub backend or by a world file. Output on a terminal is a table;
//! `--json` switches to JSON, and so does a pipe, so scripts always get JSON (design section 11). The hidden command
//! `probe` is the program the benchmark runs inside the terminal under test (see [`probe`]).

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use dogr_shell::fixture::samples;
use dogr_shell::watch::WatchState;
use dogr_shell::{Backend, Error, ErrorKind, FixtureBackend, World};

use dogr_shell_cli::live::{self, Live, SshFlags};
use dogr_shell_cli::source::{self, Source, Stub};
use dogr_shell_cli::{probe, render};

/// The command line.
#[derive(Parser, Debug)]
#[command(
    name = "dgr",
    version,
    about = "Shows and measures terminal backends through dogr-shell"
)]
struct Cli {
    /// Print JSON instead of a table. JSON is also printed when the output is not a terminal.
    #[arg(long, global = true)]
    json: bool,

    /// Replace names, folders, titles, hosts and ids with placeholders so the output can be shared.
    #[arg(long, global = true)]
    redact: bool,

    /// Source: read the world from a JSON file written by `world --json`.
    #[arg(long, global = true, value_name = "FILE")]
    fixture: Option<PathBuf>,

    /// Source: a built-in synthetic world. This is the source when none is given (the herdr one).
    #[arg(long, global = true, value_enum)]
    stub: Option<Stub>,

    /// Source: a running herdr-core, through its own socket (an absolute path).
    #[arg(long, global = true, value_name = "PATH")]
    socket: Option<PathBuf>,

    /// Source: a running Rex server: `unix:///path`, an absolute path, or `ssh://[user@]host[:port]`.
    #[arg(long, global = true, value_name = "ADDRESS")]
    rex: Option<String>,

    /// For an `ssh://` address: the `ssh -F` configuration file.
    #[arg(long, global = true, value_name = "FILE")]
    ssh_config: Option<PathBuf>,

    /// For an `ssh://` address: the `ssh -i` identity file.
    #[arg(long, global = true, value_name = "FILE")]
    ssh_identity: Option<PathBuf>,

    /// What to show.
    #[command(subcommand)]
    command: Command,
}

impl Cli {
    /// The source the flags name.
    ///
    /// Returns the stub of herdr when no flag names a source, and an error when more than one does.
    // TEST:cli[two_sources_are_refused]
    fn source(&self) -> Result<Source, Error> {
        let named = [
            self.fixture.is_some(),
            self.stub.is_some(),
            self.socket.is_some(),
            self.rex.is_some(),
        ]
        .into_iter()
        .filter(|named| *named)
        .count();
        if named > 1 {
            return Err(source_error(
                "choose one source: --stub, --fixture, --socket or --rex",
            ));
        }
        if let Some(path) = &self.fixture {
            return Ok(Source::Fixture(path.clone()));
        }
        if let Some(path) = &self.socket {
            return Ok(Source::Socket(source::check_socket(path.clone())?));
        }
        if let Some(text) = &self.rex {
            return Ok(Source::Rex(source::parse_rex(text)?));
        }
        Ok(Source::Stub(self.stub.unwrap_or(Stub::Herdr)))
    }

    /// The settings of the system `ssh` the flags name.
    fn ssh(&self) -> SshFlags {
        SshFlags {
            config: self.ssh_config.clone(),
            identity: self.ssh_identity.clone(),
        }
    }
}

/// The error of a command line that cannot be followed.
fn source_error(text: &str) -> Error {
    Error::new(ErrorKind::Unsupported, text).with_action(dogr_shell::ActionRequired::InvalidInput)
}

/// The commands.
#[derive(Subcommand, Debug)]
enum Command {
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
    /// The program the benchmark runs inside the terminal under test. Not meant to be run by hand.
    #[command(hide = true)]
    Probe(ProbeArgs),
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
}

/// What a source opened into.
enum Opened {
    /// A stub or a world file: the world is data.
    Data(FixtureBackend),
    /// A running backend.
    Live(Box<dyn Live>),
}

/// Opens the source the command line names.
///
/// * `cli` - the parsed command line.
///
/// Returns the opened source, or the error from reading the file or connecting.
fn open(cli: &Cli) -> Result<Opened, Error> {
    match cli.source()? {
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
        live_source => Ok(Opened::Live(live::open(&live_source, &cli.ssh())?)),
    }
}

/// Reads the first world of a running backend.
///
/// * `live` - the connection.
///
/// Returns the world, the reason the watch ended, or a timeout error.
fn live_world(live: &dyn Live) -> Result<World, Error> {
    let watch = live.watch(1)?;
    if let Some(world) = watch.wait_newer(None, live::STEP) {
        return Ok(world);
    }
    match watch.state() {
        WatchState::Ended(error) => Err(error),
        WatchState::Live => Err(Error::new(ErrorKind::Timeout, "no world arrived in time")),
    }
}

impl Opened {
    /// One snapshot of the world.
    fn world(&self) -> Result<World, Error> {
        match self {
            Opened::Data(backend) => backend.world(),
            Opened::Live(live) => live_world(live.as_ref()),
        }
    }

    /// What the backend is and can do (without redaction).
    fn info(&self) -> Result<dogr_shell::BackendInfo, Error> {
        match self {
            Opened::Data(backend) => backend.info(),
            Opened::Live(live) => Ok(live_world(live.as_ref())?.backend),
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
/// Returns an error from the backend, or an I/O error text wrapped as a transport error.
fn run(cli: &Cli, out: &mut impl Write, is_terminal: bool) -> Result<(), Error> {
    // The probe is not a view of a backend: it runs inside a terminal and talks to the benchmark.
    if let Command::Probe(args) = &cli.command {
        return run_probe(args);
    }
    let opened = open(cli)?;
    let result = show(cli, &opened, out, is_terminal);
    if let Opened::Live(live) = &opened {
        live.close();
    }
    result
}

/// Runs a command that shows a source.
///
/// * `cli` - the parsed command line.
/// * `opened` - the opened source.
/// * `out` - where to write.
/// * `is_terminal` - whether `out` is a terminal; decides between a table and JSON.
fn show(cli: &Cli, opened: &Opened, out: &mut impl Write, is_terminal: bool) -> Result<(), Error> {
    let json = cli.json || !is_terminal;
    let io_err = |e: io::Error| {
        Error::new(
            ErrorKind::Transport,
            format!("cannot write output: {}", e.kind()),
        )
    };
    match &cli.command {
        Command::Info => {
            let mut info = opened.info()?;
            if cli.redact {
                // Machine-scoped capabilities name machine ids, which redaction replaces.
                info = opened.world()?.redacted().backend;
            }
            if json {
                write_json(out, &info, is_terminal).map_err(io_err)
            } else {
                write!(out, "{}", render::info_table(&info)).map_err(io_err)
            }
        }
        Command::World => {
            let mut world = opened.world()?;
            if cli.redact {
                world = world.redacted();
            }
            if json {
                write_json(out, &world, is_terminal).map_err(io_err)
            } else {
                write!(out, "{}", render::world_table(&world)).map_err(io_err)
            }
        }
        Command::Watch { count } => match opened {
            Opened::Live(live) => watch_live(live.as_ref(), *count, cli.redact, out),
            // A world that is data never changes: it is printed once, the same line a watch would print first.
            Opened::Data(_) => {
                let mut world = opened.world()?;
                if cli.redact {
                    world = world.redacted();
                }
                write_json(out, &world, false).map_err(io_err)
            }
        },
        Command::Probe(_) => unreachable!("handled before the source is opened"),
    }
}

/// Entry point: parses the command line, runs the command and turns an error into exit status 1.
fn main() -> ExitCode {
    let cli = Cli::parse();
    let stdout = io::stdout();
    let is_terminal = stdout.is_terminal();
    let mut out = stdout.lock();
    match run(&cli, &mut out, is_terminal) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

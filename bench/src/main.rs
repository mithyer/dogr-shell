//! `dogr-shell-bench`: shows what a terminal backend reports, and (later milestones) measures it.
//!
//! Milestone 1 has two commands, `info` and `world`, served by a stub backend or by a world file. Output on a
//! terminal is a table; `--json` switches to JSON, and so does a pipe, so scripts always get JSON (design
//! section 11).

mod render;

use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use dogr_shell::fixture::samples;
use dogr_shell::{Backend, Error, ErrorKind, FixtureBackend};

/// The command line.
#[derive(Parser, Debug)]
#[command(
    name = "dogr-shell-bench",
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

    /// Read the world from a JSON file written by `world --json` instead of using a stub.
    #[arg(long, global = true, value_name = "FILE", conflicts_with = "stub")]
    fixture: Option<std::path::PathBuf>,

    /// Which built-in synthetic world the stub backend serves.
    #[arg(long, global = true, value_enum, default_value = "herdr")]
    stub: Stub,

    /// What to show.
    #[command(subcommand)]
    command: Command,
}

/// The built-in synthetic worlds.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum Stub {
    /// A herdr-core connection with a proxied machine, an implicit workspace and an unplaced pane.
    Herdr,
    /// A Rex connection with a layout, a floating pane and a detached block.
    Rex,
}

/// The commands of milestone 1.
#[derive(Subcommand, Debug)]
enum Command {
    /// Show what the backend is and what it can do.
    Info,
    /// Show one snapshot of the world: machines, workspaces, tabs and panes.
    World,
}

/// Chooses the backend named by the command line.
///
/// * `cli` - the parsed command line.
///
/// Returns the fixture backend over the chosen world, or the error from reading the file.
fn open(cli: &Cli) -> Result<FixtureBackend, Error> {
    if let Some(path) = &cli.fixture {
        let text = std::fs::read_to_string(path).map_err(|e| {
            // Only the kind of failure is reported, never file content.
            Error::new(
                ErrorKind::NotFound,
                format!("cannot read {}: {}", path.display(), e.kind()),
            )
        })?;
        return FixtureBackend::from_json(&text);
    }
    Ok(FixtureBackend::new(match cli.stub {
        Stub::Herdr => samples::herdr_like(),
        Stub::Rex => samples::rex_like(),
    }))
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

/// Runs the chosen command and writes its output.
///
/// * `cli` - the parsed command line.
/// * `out` - where to write.
/// * `is_terminal` - whether `out` is a terminal; decides between a table and JSON.
///
/// Returns an error from the backend, or an I/O error text wrapped as a transport error.
fn run(cli: &Cli, out: &mut impl Write, is_terminal: bool) -> Result<(), Error> {
    let backend = open(cli)?;
    let json = cli.json || !is_terminal;
    let io_err = |e: io::Error| {
        Error::new(
            ErrorKind::Transport,
            format!("cannot write output: {}", e.kind()),
        )
    };
    match cli.command {
        Command::Info => {
            let mut info = backend.info()?;
            if cli.redact {
                // Machine-scoped capabilities name machine ids, which redaction replaces.
                info = backend.world()?.redacted().backend;
            }
            if json {
                write_json(out, &info, is_terminal).map_err(io_err)
            } else {
                write!(out, "{}", render::info_table(&info)).map_err(io_err)
            }
        }
        Command::World => {
            let mut world = backend.world()?;
            if cli.redact {
                world = world.redacted();
            }
            if json {
                write_json(out, &world, is_terminal).map_err(io_err)
            } else {
                write!(out, "{}", render::world_table(&world)).map_err(io_err)
            }
        }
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

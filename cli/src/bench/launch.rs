//! Where a benchmark runs: on a scratch instance the tool starts and removes itself (the safe default), or, only when
//! the person says so, on a backend that is already running.
//!
//! A benchmark starts a shell in the backend, attaches to it many times and removes it again. On a scratch instance
//! that touches nothing of the person's; on a running backend it adds and removes one terminal there, which is why
//! it needs `--allow-attach` (design section 13).

use std::io::Write;
use std::path::PathBuf;

use clap::ValueEnum;
use dogr_shell::{Error, ErrorKind, Size};

use super::harness::usage;
use super::scenarios::{self, Plan, Scenario};
use crate::live::{self, SshFlags};
use crate::source::Source;

/// The backend a scratch instance is started for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BackendChoice {
    /// A scratch herdr-core (`hc`).
    Herdr,
    /// A scratch Rex server.
    Rex,
}

/// How the run's own connection reaches the backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum TransportChoice {
    /// Straight on the backend's socket (the default).
    #[default]
    Unix,
    /// Through one forward of the socket made by the system `ssh` to a scratch server on this computer, the way a
    /// person's machine on another computer is reached (design D48). Only on a scratch instance.
    Ssh,
}

/// Where the benchmark runs.
#[derive(Debug, Clone, Default)]
pub struct Target {
    /// The source the command line named: a running backend, or nothing (then a scratch instance is started).
    pub named: Option<Source>,
    /// The settings of the system `ssh`, for an `ssh://` address.
    pub ssh: SshFlags,
    /// Which scratch instance to start.
    pub backend: Option<BackendChoice>,
    /// The `hc` program, when not given in the environment.
    pub hc: Option<PathBuf>,
    /// The Rex server program, when not given in the environment.
    pub rex_program: Option<PathBuf>,
    /// Whether the person agreed to run on a backend that is already running.
    pub allow_attach: bool,
    /// How the run's own connection reaches the scratch backend.
    pub transport: TransportChoice,
}

/// Parses a size written as `COLSxROWS`.
///
/// * `text` - the text, for example `100x30`.
///
/// Returns the size, or a usage error when the text is not two positive numbers.
// TEST:bench_scenarios[a_grid_is_two_positive_numbers]
pub fn parse_grid(text: &str) -> Result<Size, Error> {
    let bad = || usage("a grid is written COLUMNSxROWS, for example 100x30");
    let (cols, rows) = text.split_once('x').ok_or_else(bad)?;
    let (cols, rows): (u16, u16) = (
        cols.parse().map_err(|_| bad())?,
        rows.parse().map_err(|_| bad())?,
    );
    if cols == 0 || rows == 0 || cols > 1000 || rows > 1000 {
        return Err(bad());
    }
    Ok(Size { cols, rows })
}

/// Checks target flag combinations that are invalid without looking up a backend socket or starting a scratch
/// instance: `--transport ssh` with `transport` or a live target, a live target without `--allow-attach`, a live
/// target combined with `--backend`, or no target at all.
///
/// * `has_named` - whether `--herdr` or `--rex` was given.
/// * `backend` - whether `--backend` was given.
/// * `allow_attach` - whether `--allow-attach` was given.
/// * `transport` - the chosen transport.
/// * `scenario` - the chosen scenario.
///
/// Returns an invalid-input error (exit status 2) when the flags contradict each other or miss a required choice.
// TEST:cli_preflight[bench_run_validates_target_flags_before_discovering_herdr]
pub fn check_target_flags(
    has_named: bool,
    backend: Option<BackendChoice>,
    allow_attach: bool,
    transport: TransportChoice,
    scenario: Scenario,
) -> Result<(), Error> {
    if transport == TransportChoice::Ssh {
        if scenario == Scenario::Transport {
            return Err(usage(
                "the transport scenario makes its own forwards and measures the direct connection's terminal; leave out --transport ssh",
            ));
        }
        if has_named {
            return Err(usage(
                "--transport ssh needs a scratch instance (--backend): it forwards through a scratch ssh server",
            ));
        }
    }
    if has_named {
        if backend.is_some() {
            return Err(usage(
                "--backend chooses what to start; leave it out with --herdr, --dogr-backend or --rex",
            ));
        }
        if !allow_attach {
            return Err(usage(
                "this runs on a backend that is already running: it adds a terminal there and removes it \
                 again; add --allow-attach to agree, or omit --herdr/--rex to use a scratch instance",
            ));
        }
    } else if backend.is_none() {
        return Err(usage(
            "choose --backend herdr or rex (a scratch instance is started), or --herdr/--rex with --allow-attach",
        ));
    }
    Ok(())
}

/// Runs a plan where the target says.
///
/// * `target` - where to run.
/// * `plan` - what to run.
/// * `out` - where the JSON Lines go.
/// * `notes` - where the short human summary goes.
///
/// Returns the result of the run. On a scratch instance it is also an error when a process of the instance is still
/// there after the instance was stopped: the benchmark must leave nothing behind.
// TEST:live_bench[first_byte_and_echo_run_on_both_backends]
pub fn run_target(
    target: &Target,
    plan: &Plan,
    out: &mut dyn Write,
    notes: &mut dyn Write,
) -> Result<(), Error> {
    plan.check()?;
    check_target_flags(
        target.named.is_some(),
        target.backend,
        target.allow_attach,
        target.transport,
        plan.scenario,
    )?;
    match &target.named {
        Some(source) if source.is_live() => {
            let live = live::open(source, &target.ssh)?;
            // `reconnect` puts a relay in front of the backend's socket, so it must know where it is.
            let mut plan = plan.clone();
            plan.source = Some(source.clone());
            let result = scenarios::run(live.as_ref(), &plan, out, notes);
            live.close();
            result
        }
        Some(_) => Err(usage(
            "a benchmark needs a running backend: use --backend, --herdr, --dogr-backend or --rex",
        )),
        None => run_on_scratch(target, plan, out, notes),
    }
}

/// Starts a scratch instance, runs the plan on it and stops it.
///
/// * `target` - the target (its `backend` must be set).
/// * `plan` - what to run.
/// * `out` - where the JSON Lines go.
/// * `notes` - where the short human summary goes.
#[cfg(unix)]
fn run_on_scratch(
    target: &Target,
    plan: &Plan,
    out: &mut dyn Write,
    notes: &mut dyn Write,
) -> Result<(), Error> {
    use crate::instance::{HC_VARIABLE, REX_VARIABLE, Scratch, resolve_program};
    use crate::sshd::ScratchSshd;

    let Some(choice) = target.backend else {
        return Err(usage(
            "choose --backend herdr or rex (a scratch instance is started), or --herdr/--rex with --allow-attach",
        ));
    };
    let mut scratch = match choice {
        BackendChoice::Herdr => {
            let program = resolve_program(target.hc.as_deref(), HC_VARIABLE, "hc")?;
            Scratch::start_herdr(&program)?
        }
        BackendChoice::Rex => {
            let program = resolve_program(target.rex_program.as_deref(), REX_VARIABLE, "rex")?;
            Scratch::start_rex(&program)?
        }
    };
    // What was on the machine before the instance started, so that a reading of memory can tell the instance's own
    // processes from other people's (`scale`).
    let mut plan = plan.clone();
    plan.baseline = Some(scratch.baseline());
    plan.source = Some(scratch.source().clone());
    // A scratch `ssh` server is started when the run's own connection is a forward, or when the scenario forwards
    // by itself. It is declared after the backend and stopped before it: the forwards live on the backend's socket.
    let over_ssh = target.transport == TransportChoice::Ssh;
    let mut sshd = if over_ssh || plan.scenario == Scenario::Transport {
        match ScratchSshd::start() {
            Ok(sshd) => Some(sshd),
            Err(error) => {
                let _ = scratch.shutdown();
                return Err(error);
            }
        }
    } else {
        None
    };
    plan.forward = sshd.as_ref().map(ScratchSshd::forward);
    plan.over_ssh = over_ssh;
    let result = match &plan.forward {
        Some(forward) if over_ssh => live::open_forwarded(scratch.source(), forward),
        _ => live::open(scratch.source(), &SshFlags::default()),
    }
    .and_then(|live| {
        let result = scenarios::run(live.as_ref(), &plan, out, notes);
        live.close();
        result
    });
    let mut leftover = sshd.as_mut().map(ScratchSshd::shutdown).unwrap_or_default();
    leftover.extend(scratch.shutdown());
    result?;
    if leftover.is_empty() {
        Ok(())
    } else {
        Err(Error::new(
            ErrorKind::Transport,
            format!(
                "{} process(es) of the scratch instance are still running (pids: {})",
                leftover.len(),
                leftover
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ))
    }
}

/// A scratch instance needs Unix sockets and processes.
#[cfg(not(unix))]
fn run_on_scratch(
    _target: &Target,
    _plan: &Plan,
    _out: &mut dyn Write,
    _notes: &mut dyn Write,
) -> Result<(), Error> {
    Err(Error::new(
        ErrorKind::Unsupported,
        "scratch instances need a Unix system",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A grid is two positive numbers around an `x`.
    // TEST:bench_scenarios[a_grid_is_two_positive_numbers]
    #[test]
    fn a_grid_is_two_positive_numbers() {
        assert_eq!(
            parse_grid("100x30").unwrap(),
            Size {
                cols: 100,
                rows: 30
            }
        );
        for bad in [
            "100", "x30", "0x30", "100x0", "axb", "100x30x2", "-1x3", "5000x30",
        ] {
            assert!(parse_grid(bad).is_err(), "{bad}");
        }
    }
}

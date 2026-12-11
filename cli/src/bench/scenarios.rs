//! The scenarios (design section 12) and the loop that runs them over a list of history sizes.
//!
//! | Scenario | What is measured |
//! |---|---|
//! | `first_byte` | From calling attach to the first non-empty item (a snapshot or output). |
//! | `live_ready` | From calling attach to the reply of a request typed as soon as attach returns. |
//! | `ready_offset` | Rex only: how many bytes of the restore snapshot come before the screen can be drawn. |
//! | `echo_latency` | From typing a request to its reply, on one steady attachment. |
//! | `resize_settle` | From asking for a new size to the `Resize` item, and to the probe's size line. |
//! | `world_latency` | From starting or ending a terminal to a world of a steady watch that shows the change (module `world_latency`). |
//! | `input_integrity` | Whether bytes sent as input reach the program unchanged, one series per kind of input (module `input_integrity`). |
//! | `flood` | How much of a burst of output arrives and how fast, with a fast and a stalled caller (module `flood`). |
//! | `scale` | Time and memory with 1, 8 and 32 attached terminals (module `scale`). |
//! | `reconnect` | What a cut connection costs the caller and loses, through a relay that cuts it on purpose (module `reconnect`). |
//! | `transport` | What the system `ssh` adds: opening the forward, the first use through it, and rebuilding it after its login is killed (module `transport`). |
//!
//! A sample that waits longer than [`SAMPLE_TIMEOUT`] is written as censored at the time
//! it waited, so a slow backend cannot look faster by timing out.

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::ValueEnum;
use dogr_shell::rex::snapshot_shape;
use dogr_shell::{
    Attachment, BackendKind, Capability, Error, ErrorKind, ResizeOutcome, RestoreFormat, Size,
    SizeClaim, StreamItem,
};
use serde_json::json;

use super::flood;
use super::harness::{
    Attached, Case, End, Flow, SAMPLE_TIMEOUT, SETTLE, Scanner, pump, send_request, settle, usage,
};
use super::input_integrity;
#[cfg(unix)]
use super::reconnect;
use super::record::{Header, Loss, Outcome, Recorder, Sample, Series, new_run_id};
use super::scale;
#[cfg(unix)]
use super::transport;
use super::world_latency;
use crate::live::{self, Live, Route};
use crate::probe;
use crate::source::Source;

/// How long the other half of a measurement may take after the first half arrived.
const GRACE: Duration = Duration::from_secs(2);

/// The scenarios. On the command line they are written as in the records (`echo_latency`); the kebab-case form
/// (`echo-latency`) is accepted too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Scenario {
    /// Attach until the first byte.
    #[value(name = "first_byte", alias = "first-byte")]
    FirstByte,
    /// Attach until a typed request is answered.
    #[value(name = "live_ready", alias = "live-ready")]
    LiveReady,
    /// The size of the restore snapshot's drawable part (Rex).
    #[value(name = "ready_offset", alias = "ready-offset")]
    ReadyOffset,
    /// The round trip of one typed request on a steady attachment.
    #[value(name = "echo_latency", alias = "echo-latency")]
    EchoLatency,
    /// The time a size change takes to arrive.
    #[value(name = "resize_settle", alias = "resize-settle")]
    ResizeSettle,
    /// The time a started or ended terminal takes to show in the world of a steady watch.
    #[value(name = "world_latency", alias = "world-latency")]
    WorldLatency,
    /// Whether input reaches the program unchanged.
    #[value(name = "input_integrity", alias = "input-integrity")]
    InputIntegrity,
    /// How much of a burst of output reaches the caller, and how fast.
    #[value(name = "flood")]
    Flood,
    /// Time and memory with many terminals attached at once.
    #[value(name = "scale")]
    Scale,
    /// What a cut connection costs the caller and loses.
    #[value(name = "reconnect")]
    Reconnect,
    /// What the system `ssh` adds to opening, using and rebuilding a connection.
    #[value(name = "transport")]
    Transport,
}

impl Scenario {
    /// The name written in records.
    pub fn name(self) -> &'static str {
        match self {
            Scenario::FirstByte => "first_byte",
            Scenario::LiveReady => "live_ready",
            Scenario::ReadyOffset => "ready_offset",
            Scenario::EchoLatency => "echo_latency",
            Scenario::ResizeSettle => "resize_settle",
            Scenario::WorldLatency => world_latency::NAME,
            Scenario::InputIntegrity => input_integrity::NAME,
            Scenario::Flood => flood::NAME,
            Scenario::Scale => scale::NAME,
            // The scenario needs a relay on a Unix socket, so its module exists on Unix only; the name does not.
            Scenario::Reconnect => "reconnect",
            Scenario::Transport => "transport",
        }
    }

    /// How many samples count when the person does not say.
    pub fn default_samples(self) -> usize {
        match self {
            Scenario::EchoLatency => 200,
            // Eight cases, each in a terminal of its own: ten samples show whether a result is steady.
            Scenario::InputIntegrity => 10,
            // Four cases that move up to 16 MiB each, in a terminal of their own every time.
            Scenario::Flood => 5,
            // Every count of terminals opens and attaches them again for every sample.
            Scenario::Scale => 5,
            // Four cases, each cut in a terminal of its own; a cut with an outage takes a second or more.
            Scenario::Reconnect => 5,
            // Three series, one of them kills a login and builds the forward again for every sample.
            Scenario::Transport => 5,
            _ => 30,
        }
    }

    /// How many samples are thrown away first when the person does not say.
    pub fn default_warmup(self) -> usize {
        match self {
            Scenario::EchoLatency => 20,
            Scenario::InputIntegrity => 1,
            Scenario::Flood => 1,
            Scenario::Scale => 1,
            Scenario::Reconnect => 1,
            Scenario::Transport => 1,
            _ => 3,
        }
    }

    /// The history sizes measured when the person does not say.
    pub fn default_histories(self) -> Vec<usize> {
        match self {
            Scenario::FirstByte => vec![0, 10_000],
            Scenario::LiveReady | Scenario::ReadyOffset => vec![0, 10_000, 100_000],
            // The link cases attach again after the cut: once with no history asked for, once with a screenful and
            // more of it (the probe's records fill the terminal's scrollback while it ticks).
            Scenario::Reconnect | Scenario::Transport => vec![0, 2_000],
            // The history does not matter to the rest: they need a probe's screen or no screen, never its history.
            Scenario::EchoLatency
            | Scenario::ResizeSettle
            | Scenario::WorldLatency
            | Scenario::InputIntegrity
            | Scenario::Flood
            | Scenario::Scale => vec![0],
        }
    }
}

/// What to run.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The scenario.
    pub scenario: Scenario,
    /// How many samples count.
    pub samples: usize,
    /// How many samples are thrown away first.
    pub warmup: usize,
    /// The history sizes, one fresh terminal each.
    pub histories: Vec<usize>,
    /// The size of the terminal and of the attachments.
    pub grid: Size,
    /// The program that answers `probe` inside the terminal.
    pub probe_exe: PathBuf,
    /// How many terminals `scale` has attached at once, one run for each number.
    pub panes: Vec<usize>,
    /// The backend processes that were on the machine before the scratch instance started, so that `scale` can read
    /// the instance's own memory; `None` on a backend that was already running (no reading of its memory then).
    pub baseline: Option<Vec<u32>>,
    /// Where the backend is, so that `reconnect` can put a relay in front of its socket; `None` when the caller does
    /// not know (the scenario then writes its cases as skipped).
    pub source: Option<Source>,
    /// The scratch `ssh` server that `transport` forwards through, and, when the run's own connection is such a
    /// forward, that one too; `None` when the caller has none (the scenario then writes its series as skipped).
    #[cfg(unix)]
    pub forward: Option<crate::sshd::Forward>,
    /// Whether the run's own connection is a forward made by the system `ssh` (`--transport ssh`): the relay of
    /// `reconnect` cannot stand in front of it.
    pub over_ssh: bool,
}

impl Plan {
    /// A plan with the scenario's own defaults.
    ///
    /// * `scenario` - the scenario.
    /// * `grid` - the terminal size.
    /// * `probe_exe` - the program that answers `probe`.
    // TEST:bench_scenarios[a_plan_has_the_defaults_of_its_scenario]
    pub fn new(scenario: Scenario, grid: Size, probe_exe: PathBuf) -> Plan {
        Plan {
            scenario,
            samples: scenario.default_samples(),
            warmup: scenario.default_warmup(),
            histories: scenario.default_histories(),
            grid,
            probe_exe,
            panes: scale::default_panes(),
            baseline: None,
            source: None,
            #[cfg(unix)]
            forward: None,
            over_ssh: false,
        }
    }

    /// Checks every part of the plan that can be validated without a backend: sample count, history list, `scale`
    /// pane counts and probe path syntax.
    ///
    /// Returns `Ok` when the plan is valid, or an invalid-input error (exit status 2).
    // TEST:cli_preflight[bench_run_validates_plan_arguments_before_connecting]
    pub fn check(&self) -> Result<(), Error> {
        if self.samples == 0 || self.histories.is_empty() {
            return Err(usage(
                "a run needs at least one sample and one history size",
            ));
        }
        if self.scenario == Scenario::Scale {
            scale::check_panes(&self.panes)?;
        }
        let exe = self.probe_exe.to_string_lossy();
        if exe.contains('\'') || exe.contains('\n') || exe.contains('\r') {
            return Err(usage(
                "the probe program's path must not contain a quote or a line break",
            ));
        }
        Ok(())
    }
}

/// Runs a plan against a live backend and writes the records.
///
/// * `live` - the connection.
/// * `plan` - what to run.
/// * `out` - where the JSON Lines go.
/// * `notes` - where the short human summary goes (standard error in the tool).
///
/// Returns `Ok` when the run finished, also when some samples timed out or were refused (the records say so); an
/// error when the backend could not be used at all. What was measured before an error is still written.
// TEST:live_bench[first_byte_and_echo_run_on_both_backends]
pub fn run(
    live: &dyn Live,
    plan: &Plan,
    out: &mut dyn Write,
    notes: &mut dyn Write,
) -> Result<(), Error> {
    plan.check()?;
    let backend = live::snapshot(live)?.backend;
    // `transport` makes its own forwards, so its records say so whatever the direct connection is.
    let route = if plan.scenario == Scenario::Transport {
        Route::SSH_FORWARD
    } else {
        live.route()
    };
    let header = Header {
        run_id: new_run_id(),
        backend,
        transport: route.transport,
        hops: route.hops,
        grid: plan.grid,
        settle_ms: SETTLE.as_millis() as u64,
        probe: probe::VERSION,
    };
    let mut recorder = Recorder::new(header, out);
    let io_err = |e: std::io::Error| {
        Error::new(
            ErrorKind::Transport,
            format!("cannot write output: {}", e.kind()),
        )
    };
    // Four scenarios do not run once per history size: `world_latency` starts no probe terminal at all,
    // `input_integrity` and `flood` start their own, with the probe in `bytes` or `burst` mode, for every case, and
    // `scale` starts as many as its counts ask for, and `reconnect` one for every sample.
    if plan.scenario == Scenario::WorldLatency {
        let mut series = Vec::new();
        let result = world_latency::run(live, plan, SAMPLE_TIMEOUT, &mut series);
        flush(&mut recorder, &series, notes)?;
        return result;
    }
    if plan.scenario == Scenario::InputIntegrity {
        let mut series = Vec::new();
        let result = input_integrity::run(live, plan, input_integrity::LIMIT, &mut series);
        flush(&mut recorder, &series, notes)?;
        return result;
    }
    if plan.scenario == Scenario::Flood {
        let mut series = Vec::new();
        let result = flood::run(live, plan, flood::LIMIT, &mut series);
        flush(&mut recorder, &series, notes)?;
        return result;
    }
    if plan.scenario == Scenario::Scale {
        let mut series = Vec::new();
        let result = scale::run(live, plan, scale::LIMIT, &mut series);
        flush(&mut recorder, &series, notes)?;
        return result;
    }
    if plan.scenario == Scenario::Reconnect {
        #[cfg(unix)]
        {
            let mut series = Vec::new();
            let result = reconnect::run(live, plan, reconnect::LIMIT, &mut series);
            flush(&mut recorder, &series, notes)?;
            return result;
        }
        #[cfg(not(unix))]
        return Err(Error::new(
            ErrorKind::Unsupported,
            "reconnect puts a relay in front of a Unix socket; this system has none",
        ));
    }
    if plan.scenario == Scenario::Transport {
        #[cfg(unix)]
        {
            let mut series = Vec::new();
            let result = transport::run(live, plan, transport::LIMIT, &mut series);
            flush(&mut recorder, &series, notes)?;
            return result;
        }
        #[cfg(not(unix))]
        return Err(Error::new(
            ErrorKind::Unsupported,
            "transport forwards a Unix socket through ssh; this system has none",
        ));
    }
    for &history in &plan.histories {
        if plan.scenario == Scenario::ReadyOffset && live.kind() == BackendKind::Herdr {
            let skipped = Series::new("ready_offset", "ready_offset", "bytes", history);
            recorder
                .write_skipped(&skipped, "herdr-core sends no restore snapshot")
                .map_err(io_err)?;
            let _ = writeln!(
                notes,
                "ready_offset history={history}: skipped (herdr-core sends no restore snapshot)"
            );
            continue;
        }
        let mut series = Vec::new();
        let result = Case::open(live, plan.grid, history, &plan.probe_exe)
            .and_then(|mut case| run_case(&mut case, plan, &mut series));
        // What was measured is kept even when the case failed half way.
        flush(&mut recorder, &series, notes)?;
        result?;
    }
    Ok(())
}

/// Writes the finished series of a run and a short line for a person about each.
///
/// A series that is skipped is written with its reason, and a series with no samples is left out.
///
/// * `recorder` - where the records go.
/// * `series` - the finished series.
/// * `notes` - where the short human summary goes.
///
/// Returns an error when the output cannot be written.
fn flush(
    recorder: &mut Recorder<'_>,
    series: &[Series],
    notes: &mut dyn Write,
) -> Result<(), Error> {
    let io_err = |e: std::io::Error| {
        Error::new(
            ErrorKind::Transport,
            format!("cannot write output: {}", e.kind()),
        )
    };
    for finished in series {
        if let Some(reason) = &finished.skipped {
            recorder.write_skipped(finished, reason).map_err(io_err)?;
            let _ = writeln!(notes, "{}: skipped ({reason})", series_name(finished));
            continue;
        }
        if finished.samples.is_empty() {
            continue;
        }
        recorder.write_series(finished).map_err(io_err)?;
        let _ = writeln!(notes, "{}", human_line(finished));
    }
    Ok(())
}

/// Runs one scenario in one terminal.
///
/// * `case` - the terminal with the probe in it.
/// * `plan` - what to run.
/// * `series` - where the finished series go.
fn run_case(case: &mut Case<'_>, plan: &Plan, series: &mut Vec<Series>) -> Result<(), Error> {
    match plan.scenario {
        Scenario::FirstByte => first_byte(case, plan, series),
        Scenario::LiveReady => live_ready(case, plan, series),
        Scenario::ReadyOffset => ready_offset(case, plan, series),
        Scenario::EchoLatency => echo_latency(case, plan, series),
        Scenario::ResizeSettle => resize_settle(case, plan, series),
        // Run by `run` itself: it starts no probe terminal to attach to.
        Scenario::WorldLatency => Err(usage("world_latency runs without a terminal to attach to")),
        // Run by `run` itself: its terminals have the probe in another mode.
        Scenario::InputIntegrity => Err(usage(
            "input_integrity starts a terminal of its own for every case",
        )),
        // Run by `run` itself: its terminals have the probe in burst mode.
        Scenario::Flood => Err(usage("flood starts a terminal of its own for every sample")),
        // Run by `run` itself: it opens as many terminals as the count asks for.
        Scenario::Scale => Err(usage("scale opens its own terminals for every count")),
        // Run by `run` itself: its terminals have the probe in tick mode and are reached through a relay.
        Scenario::Reconnect => Err(usage(
            "reconnect starts a terminal of its own for every sample",
        )),
        // Run by `run` itself: its terminals have the probe in tick mode and are reached through forwards it makes.
        Scenario::Transport => Err(usage(
            "transport starts a terminal of its own for every sample",
        )),
    }
}

/// How many samples to take in all, and whether sample `index` is a warm-up.
///
/// * `plan` - the plan.
fn total(plan: &Plan) -> usize {
    plan.warmup + plan.samples
}

/// Microseconds of a duration, never zero (a zero would read as missing).
///
/// * `d` - the duration.
pub(super) fn micros(d: Duration) -> u64 {
    (d.as_micros() as u64).max(1)
}

/// The sample for a wait that ended without the thing it waited for.
///
/// * `end` - why the wait ended.
/// * `waited` - how long it waited.
/// * `warmup` - whether it is a warm-up sample.
/// * `loss` - what was lost meanwhile.
pub(super) fn unfinished(end: &End, waited: Duration, warmup: bool, mut loss: Loss) -> Sample {
    let mut sample = match end {
        End::Ended(_) => {
            loss.ended_early += 1;
            Sample::failed(None, Outcome::Ended, warmup)
        }
        _ => Sample::failed(Some(micros(waited)), Outcome::Timeout, warmup),
    };
    sample.loss = loss;
    sample
}

/// `first_byte`: attach and wait for the first non-empty item.
///
/// * `case` - the terminal.
/// * `plan` - what to run.
/// * `series` - where the finished series go.
// TEST:live_bench[first_byte_and_echo_run_on_both_backends]
fn first_byte(case: &mut Case<'_>, plan: &Plan, series: &mut Vec<Series>) -> Result<(), Error> {
    let mut result = Series::new("first_byte", "first_byte", "us", case.history);
    for index in 0..total(plan) {
        let warmup = index < plan.warmup;
        let Attached {
            mut attachment,
            start,
            conflicts,
        } = match case.attach_timed() {
            Ok(attached) => attached,
            Err(error) => {
                // What was measured before the failure is still written.
                series.push(result);
                return Err(error);
            }
        };
        let mut first: Option<(Duration, &'static str, usize, Option<u16>)> = None;
        let pumped = pump(
            &mut attachment,
            start + SAMPLE_TIMEOUT,
            |item, at| match first_content(item) {
                Some((kind, len, version)) => {
                    first = Some((at - start, kind, len, version));
                    Flow::Stop
                }
                None => Flow::Continue,
            },
        );
        let mut sample = match first {
            Some((elapsed, kind, len, version)) => {
                let mut sample = Sample::measured(micros(elapsed), warmup);
                sample.extra.insert("first_item".into(), json!(kind));
                sample.extra.insert("first_item_bytes".into(), json!(len));
                if version.is_some() {
                    result.snapshot_version = version;
                }
                sample
            }
            None => unfinished(&pumped.end, SAMPLE_TIMEOUT, warmup, Loss::default()),
        };
        sample.loss.input_failed += pumped.input_failed;
        conflicts.note(&mut sample);
        result.samples.push(sample);
        let open = settle(&mut attachment);
        attachment.handle().detach();
        if !open {
            break;
        }
    }
    series.push(result);
    Ok(())
}

/// What an item is when it is the first content of a stream.
///
/// * `item` - the item.
///
/// Returns the kind of item, its byte count and the snapshot version, or `None` for an item with no content.
pub(super) fn first_content(item: &StreamItem) -> Option<(&'static str, usize, Option<u16>)> {
    match item {
        StreamItem::Restore(restore) if !restore.bytes.is_empty() => {
            let RestoreFormat::GhosttySnapshot { version } = restore.format else {
                return Some(("restore", restore.bytes.len(), None));
            };
            Some(("restore", restore.bytes.len(), Some(version)))
        }
        StreamItem::Output(bytes) if !bytes.is_empty() => Some(("output", bytes.len(), None)),
        _ => None,
    }
}

/// `live_ready`: attach, type a request at once, wait for its reply.
///
/// * `case` - the terminal.
/// * `plan` - what to run.
/// * `series` - where the finished series go.
// TEST:live_bench[live_ready_runs_on_both_backends]
fn live_ready(case: &mut Case<'_>, plan: &Plan, series: &mut Vec<Series>) -> Result<(), Error> {
    let mut result = Series::new("live_ready", "live_ready", "us", case.history);
    for index in 0..total(plan) {
        let warmup = index < plan.warmup;
        let (bytes, marker) = case.next_request();
        let Attached {
            mut attachment,
            start,
            conflicts,
        } = match case.attach_timed() {
            Ok(attached) => attached,
            Err(error) => {
                // What was measured before the failure is still written.
                series.push(result);
                return Err(error);
            }
        };
        let mut loss = Loss::default();
        if !send_request(&attachment, bytes, &mut loss) {
            result.samples.push(Sample::failed(
                None,
                Outcome::Refused("input_rejected".into()),
                warmup,
            ));
            let refused = result.samples.last_mut().unwrap();
            refused.loss = loss;
            conflicts.note(refused);
            attachment.handle().detach();
            continue;
        }
        let mut scanner = Scanner::new(&marker);
        let mut first: Option<(Duration, usize, Option<u16>)> = None;
        let mut reply: Option<Instant> = None;
        let pumped = pump(&mut attachment, start + SAMPLE_TIMEOUT, |item, at| {
            if first.is_none()
                && let Some((_, len, version)) = first_content(item)
            {
                first = Some((at - start, len, version));
            }
            match item {
                StreamItem::Output(bytes) if scanner.feed(bytes) => {
                    reply = Some(at);
                    Flow::Stop
                }
                _ => Flow::Continue,
            }
        });
        loss.input_failed += pumped.input_failed;
        let mut sample = match reply {
            Some(at) => {
                loss.received += 1;
                let mut sample = Sample::measured(micros(at - start), warmup);
                sample.loss = loss;
                sample
            }
            None => unfinished(&pumped.end, SAMPLE_TIMEOUT, warmup, loss),
        };
        if let Some((elapsed, len, version)) = first {
            sample
                .extra
                .insert("first_byte_us".into(), json!(micros(elapsed)));
            sample.extra.insert("first_item_bytes".into(), json!(len));
            if version.is_some() {
                result.snapshot_version = version;
            }
        }
        conflicts.note(&mut sample);
        result.samples.push(sample);
        let open = settle(&mut attachment);
        attachment.handle().detach();
        if !open {
            break;
        }
    }
    series.push(result);
    Ok(())
}

/// `ready_offset` (Rex): how many bytes of the restore snapshot come before the screen can be drawn.
///
/// * `case` - the terminal.
/// * `plan` - what to run.
/// * `series` - where the finished series go.
// TEST:live_bench[ready_offset_runs_on_rex]
fn ready_offset(case: &mut Case<'_>, plan: &Plan, series: &mut Vec<Series>) -> Result<(), Error> {
    let mut result = Series::new("ready_offset", "ready_offset", "bytes", case.history);
    for index in 0..total(plan) {
        let warmup = index < plan.warmup;
        let Attached {
            mut attachment,
            start,
            conflicts,
        } = match case.attach_timed() {
            Ok(attached) => attached,
            Err(error) => {
                // What was measured before the failure is still written.
                series.push(result);
                return Err(error);
            }
        };
        let mut snapshot: Option<Vec<u8>> = None;
        let mut version = None;
        let pumped = pump(&mut attachment, start + SAMPLE_TIMEOUT, |item, _| {
            if let StreamItem::Restore(restore) = item {
                if let RestoreFormat::GhosttySnapshot { version: v } = restore.format {
                    version = Some(v);
                }
                snapshot = Some(restore.bytes.clone());
                return Flow::Stop;
            }
            Flow::Continue
        });
        let mut sample = match snapshot {
            Some(bytes) => {
                let walk = Instant::now();
                let shape = snapshot_shape(&bytes);
                let walk_us = micros(walk.elapsed());
                let mut sample = match shape.as_ref().and_then(|s| s.ready_end) {
                    Some(ready_end) => Sample::measured(ready_end as u64, warmup),
                    None => Sample::failed(
                        None,
                        Outcome::Missing(
                            if shape.is_some() {
                                "no_ready_offset"
                            } else {
                                "snapshot_not_whole"
                            }
                            .into(),
                        ),
                        warmup,
                    ),
                };
                sample
                    .extra
                    .insert("total_bytes".into(), json!(bytes.len()));
                sample.extra.insert("walk_us".into(), json!(walk_us));
                if let Some(shape) = shape {
                    sample.extra.insert("records".into(), json!(shape.records));
                }
                sample
            }
            None => unfinished(&pumped.end, SAMPLE_TIMEOUT, warmup, Loss::default()),
        };
        if version.is_some() {
            result.snapshot_version = version;
        }
        conflicts.note(&mut sample);
        result.samples.push(sample);
        let open = settle(&mut attachment);
        attachment.handle().detach();
        if !open {
            break;
        }
    }
    series.push(result);
    Ok(())
}

/// `echo_latency`: one steady attachment, one request at a time.
///
/// * `case` - the terminal.
/// * `plan` - what to run.
/// * `series` - where the finished series go.
// TEST:live_bench[first_byte_and_echo_run_on_both_backends]
fn echo_latency(case: &mut Case<'_>, plan: &Plan, series: &mut Vec<Series>) -> Result<(), Error> {
    let mut result = Series::new("echo_latency", "echo", "us", case.history);
    // The one attachment is not timed, but the setup attachment of the case may still be closing (see `attach_timed`).
    let mut attachment = case.attach_timed()?.attachment;
    // The first paint is over before the first request, so it cannot delay a reply.
    settle(&mut attachment);
    for index in 0..total(plan) {
        let (sample, ended) = echo_round(case, &mut attachment, index < plan.warmup);
        result.samples.push(sample);
        if ended {
            break;
        }
    }
    attachment.handle().detach();
    series.push(result);
    Ok(())
}

/// One typed request answered on a steady attachment: the sample of `echo_latency`, also used by `scale`.
///
/// * `case` - the terminal (its next request is used).
/// * `attachment` - a steady attachment to it, past its first paint.
/// * `warmup` - whether it is a warm-up sample.
///
/// Returns the sample, and whether the attachment ended (so that the caller stops).
// TEST:live_bench[first_byte_and_echo_run_on_both_backends, scale_runs_on_both_backends]
pub(super) fn echo_round(
    case: &mut Case<'_>,
    attachment: &mut Attachment,
    warmup: bool,
) -> (Sample, bool) {
    let (bytes, marker) = case.next_request();
    let mut loss = Loss::default();
    let start = Instant::now();
    if !send_request(attachment, bytes, &mut loss) {
        let mut sample = Sample::failed(None, Outcome::Refused("input_rejected".into()), warmup);
        sample.loss = loss;
        return (sample, false);
    }
    let mut scanner = Scanner::new(&marker);
    let mut reply: Option<Instant> = None;
    let pumped = pump(attachment, start + SAMPLE_TIMEOUT, |item, at| match item {
        StreamItem::Output(bytes) if scanner.feed(bytes) => {
            reply = Some(at);
            Flow::Stop
        }
        _ => Flow::Continue,
    });
    loss.input_failed += pumped.input_failed;
    match reply {
        Some(at) => {
            loss.received += 1;
            let mut sample = Sample::measured(micros(at - start), warmup);
            sample.loss = loss;
            (sample, false)
        }
        None => (
            unfinished(&pumped.end, SAMPLE_TIMEOUT, warmup, loss),
            matches!(pumped.end, End::Ended(_)),
        ),
    }
}

/// `resize_settle`: alternate two sizes; time the `Resize` item and the probe's own size line.
///
/// * `case` - the terminal.
/// * `plan` - what to run.
/// * `series` - where the finished series go.
// TEST:live_bench[resize_settle_runs_on_both_backends]
fn resize_settle(case: &mut Case<'_>, plan: &Plan, series: &mut Vec<Series>) -> Result<(), Error> {
    let mut item_series = Series::new("resize_settle", "resize_item", "us", case.history);
    let mut output_series = Series::new("resize_settle", "size_output", "us", case.history);
    // The one attachment is not timed, but the setup attachment of the case may still be closing (see `attach_timed`).
    let mut attachment = case.attach_timed()?.attachment;
    // A `Resize` item reaches only an attachment that has the capability (herdr-core sends it to an observer that
    // asked for it, never to the controlling attachment the benchmark uses): without it that half is not measured.
    let item_expected = attachment
        .capabilities()
        .contains(&Capability::ResizeNotifications);
    if !item_expected {
        item_series.skipped =
            Some("the attachment does not have the ResizeNotifications capability".to_owned());
    }
    // A backend with an owner of the size lets only the owner resize; herdr-core has none to claim.
    let _ = attachment.handle().claim_size(SizeClaim::Take);
    settle(&mut attachment);
    let small = case.grid;
    let large = Size {
        cols: small.cols.saturating_add(20),
        rows: small.rows.saturating_add(10),
    };
    for index in 0..total(plan) {
        let warmup = index < plan.warmup;
        // Alternate, starting with the other size, so every step really changes the size.
        let target = if index % 2 == 0 { large } else { small };
        let mut loss = Loss::default();
        let start = Instant::now();
        let refusal = match attachment.handle().resize(target.cols, target.rows) {
            Ok(ResizeOutcome::Accepted) => None,
            Ok(ResizeOutcome::NotOwner) => Some("not_owner"),
            Ok(ResizeOutcome::Unsupported) => Some("unsupported"),
            // An answer the library adds later: the sample is refused with a word of its own, never counted as a
            // measurement.
            Ok(_) => Some("other_outcome"),
            Err(_) => {
                loss.inputs_rejected += 1;
                Some("input_rejected")
            }
        };
        if let Some(why) = refusal {
            for target_series in [&mut item_series, &mut output_series] {
                if target_series.skipped.is_some() {
                    continue;
                }
                let mut sample = Sample::failed(None, Outcome::Refused(why.into()), warmup);
                sample.loss = loss;
                target_series.samples.push(sample);
            }
            continue;
        }
        let mut scanner = Scanner::new(&probe::size_marker(target.cols, target.rows));
        let (mut item_at, mut output_at): (Option<Instant>, Option<Instant>) = (None, None);
        let mut grace_end: Option<Instant> = None;
        let mut pumped_end;
        loop {
            // After the first half arrived the other half gets a short grace, not the whole timeout.
            let in_grace = grace_end.is_some();
            let deadline = grace_end.unwrap_or(start + SAMPLE_TIMEOUT);
            let pumped = pump(&mut attachment, deadline, |item, at| {
                match item {
                    StreamItem::Resize { cols, rows, .. }
                        if (*cols, *rows) == (target.cols, target.rows) && item_at.is_none() =>
                    {
                        item_at = Some(at);
                    }
                    StreamItem::Output(bytes) if output_at.is_none() && scanner.feed(bytes) => {
                        output_at = Some(at);
                    }
                    _ => {}
                }
                let both = (item_at.is_some() || !item_expected) && output_at.is_some();
                let one = item_at.is_some() || output_at.is_some();
                // Stop when both are in, or when the first half is in and the grace has not started yet.
                if both || (one && !in_grace) {
                    Flow::Stop
                } else {
                    Flow::Continue
                }
            });
            loss.input_failed += pumped.input_failed;
            pumped_end = pumped.end;
            let both = (item_at.is_some() || !item_expected) && output_at.is_some();
            if pumped_end == End::Stopped && !both && !in_grace {
                grace_end = Some(Instant::now() + GRACE);
                continue;
            }
            break;
        }
        for (target_series, found) in [(&mut item_series, item_at), (&mut output_series, output_at)]
        {
            if target_series.skipped.is_some() {
                continue;
            }
            let mut sample = match found {
                Some(at) => Sample::measured(micros(at - start), warmup),
                None => unfinished(&pumped_end, Instant::now() - start, warmup, Loss::default()),
            };
            sample.loss = loss;
            target_series.samples.push(sample);
        }
        if matches!(pumped_end, End::Ended(_)) {
            break;
        }
        // Drain, so a late size line of this step is not taken for the next one.
        settle(&mut attachment);
    }
    attachment.handle().detach();
    series.push(item_series);
    series.push(output_series);
    Ok(())
}

/// A short line for a person about a finished series.
///
/// * `series` - the finished series.
// TEST:bench_scenarios[a_human_line_names_the_series_and_its_numbers]
pub fn human_line(series: &Series) -> String {
    let head = series_name(series);
    // What did not end in a value, so that a series with nothing in it says why.
    let mut unmeasured = Vec::new();
    for (word, count) in [
        (
            "refused",
            series
                .samples
                .iter()
                .filter(|x| !x.warmup && matches!(x.outcome, Outcome::Refused(_)))
                .count(),
        ),
        (
            "wrong",
            series
                .samples
                .iter()
                .filter(|x| !x.warmup && matches!(x.outcome, Outcome::Wrong(_)))
                .count(),
        ),
        (
            "failed",
            series
                .samples
                .iter()
                .filter(|x| !x.warmup && matches!(x.outcome, Outcome::Ended | Outcome::Missing(_)))
                .count(),
        ),
    ] {
        if count > 0 {
            unmeasured.push(format!("{word}={count}"));
        }
    }
    let unmeasured = unmeasured.join(" ");
    let Some(s) = series.summary() else {
        return if unmeasured.is_empty() {
            format!("{head}: no values")
        } else {
            format!("{head}: no values ({unmeasured})")
        };
    };
    let censored = series
        .samples
        .iter()
        .filter(|x| !x.warmup && x.censored())
        .count();
    let unit = |v: u64| format_value(series.unit, v);
    let line = format!(
        "{head}: n={} p50={} p95={} p99={} max={} censored={censored}",
        s.count,
        unit(s.p50),
        unit(s.p95),
        unit(s.p99),
        unit(s.max)
    );
    if unmeasured.is_empty() {
        line
    } else {
        format!("{line} {unmeasured}")
    }
}

/// The name of a series for a person: scenario, metric and history.
///
/// * `series` - the series.
fn series_name(series: &Series) -> String {
    format!(
        "{} {} history={}",
        series.scenario, series.metric, series.history_lines
    )
}

/// Formats a value of a series for a person, in the series' unit.
///
/// * `unit` - `us` (microseconds) or `bytes`; another word is written after the number as it is.
/// * `value` - the value.
// TEST:bench_scenarios[a_value_is_shown_in_a_unit_that_fits]
pub fn format_value(unit: &str, value: u64) -> String {
    match unit {
        "us" => format_micros(value),
        "bytes" if value >= 1 << 20 => format!("{:.1} MiB", value as f64 / (1u64 << 20) as f64),
        "bytes" if value >= 1 << 10 => format!("{:.1} KiB", value as f64 / (1u64 << 10) as f64),
        _ => format!("{value} {unit}"),
    }
}

/// Formats microseconds for a person.
///
/// * `us` - microseconds.
// TEST:bench_scenarios[a_human_line_names_the_series_and_its_numbers]
pub fn format_micros(us: u64) -> String {
    if us >= 1_000_000 {
        format!("{:.2} s", us as f64 / 1e6)
    } else if us >= 1_000 {
        format!("{:.1} ms", us as f64 / 1e3)
    } else {
        format!("{us} us")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plan starts from the scenario's own numbers.
    // TEST:bench_scenarios[a_plan_has_the_defaults_of_its_scenario]
    #[test]
    fn a_plan_has_the_defaults_of_its_scenario() {
        let size = Size {
            cols: 100,
            rows: 30,
        };
        let echo = Plan::new(Scenario::EchoLatency, size, PathBuf::from("/x"));
        assert_eq!(
            (echo.samples, echo.warmup, echo.histories),
            (200, 20, vec![0])
        );
        let ready = Plan::new(Scenario::LiveReady, size, PathBuf::from("/x"));
        assert_eq!(
            (ready.samples, ready.warmup, ready.histories),
            (30, 3, vec![0, 10_000, 100_000])
        );
        assert_eq!(Scenario::ResizeSettle.name(), "resize_settle");
        let scale = Plan::new(Scenario::Scale, size, PathBuf::from("/x"));
        assert_eq!(
            (scale.samples, scale.warmup, scale.panes.clone()),
            (5, 1, vec![1, 8, 32])
        );
        assert_eq!(scale.baseline, None);
        assert_eq!(Scenario::Scale.name(), "scale");
    }

    /// A value is shown in the unit that fits its size.
    // TEST:bench_scenarios[a_value_is_shown_in_a_unit_that_fits]
    #[test]
    fn a_value_is_shown_in_a_unit_that_fits() {
        assert_eq!(format_value("us", 1_500), "1.5 ms");
        assert_eq!(format_value("bytes", 900), "900 bytes");
        assert_eq!(format_value("bytes", 2048), "2.0 KiB");
        assert_eq!(format_value("bytes", 5 << 20), "5.0 MiB");
        assert_eq!(format_value("lines", 7), "7 lines");
    }

    /// The human line shows the percentiles with a unit that fits, and says when nothing was measured.
    // TEST:bench_scenarios[a_human_line_names_the_series_and_its_numbers]
    #[test]
    fn a_human_line_names_the_series_and_its_numbers() {
        let mut series = Series::new("echo_latency", "echo", "us", 0);
        series.samples.push(Sample::measured(500, false));
        series.samples.push(Sample::measured(2_500, false));
        series
            .samples
            .push(Sample::failed(Some(10_000_000), Outcome::Timeout, false));
        let line = human_line(&series);
        assert!(
            line.starts_with("echo_latency echo history=0: n=3 "),
            "{line}"
        );
        assert!(line.contains("p50=2.5 ms"), "{line}");
        assert!(line.contains("max=10.00 s"), "{line}");
        assert!(line.ends_with("censored=1"), "{line}");
        let empty = Series::new("echo_latency", "echo", "us", 0);
        assert!(human_line(&empty).ends_with("no values"));
        assert_eq!(format_micros(999), "999 us");
        // A series with no value says why; one with values says what else happened.
        let mut refused = Series::new("input_integrity", "high_bytes", "us", 0);
        refused.samples.push(Sample::failed(
            None,
            Outcome::Refused("unsupported".into()),
            true,
        ));
        for _ in 0..3 {
            refused.samples.push(Sample::failed(
                None,
                Outcome::Refused("unsupported".into()),
                false,
            ));
        }
        assert!(
            human_line(&refused).ends_with("no values (refused=3)"),
            "{}",
            human_line(&refused)
        );
        series.samples.push(Sample::failed(
            None,
            Outcome::Wrong("altered".into()),
            false,
        ));
        assert!(
            human_line(&series).ends_with("censored=1 wrong=1"),
            "{}",
            human_line(&series)
        );
    }
}

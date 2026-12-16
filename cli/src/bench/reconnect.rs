//! The `reconnect` scenario (design section 12.2, D47): what a cut connection costs the caller, and what it loses.
//!
//! The scenario reaches the backend through a relay ([`crate::cut::Relay`]) that it can cut on purpose. The probe runs
//! in `tick` mode: it prints one numbered 64-byte record every 10 ms, so what a caller received can be told from what
//! the program printed, and a gap in the numbers is a loss. Every case cuts the connection while the records flow,
//! types a request as soon as the case's rule allows, and waits for the reply to it.
//!
//! | Case | Backends | What is cut | The caller |
//! |---|---|---|---|
//! | `link_cut` | both | every connection | notices that the connection ended, opens another (a try every 50 ms), attaches again, types a request |
//! | `link_cut_1s` | both | every connection, and new ones are refused for 1 s | the same |
//! | `data_cut` | Rex | only the data connections | types a request at once on the attachment it has and does nothing else: the library resumes by itself |
//! | `data_cut_1s` | Rex | only the data connections, and new ones are refused for 1 s | the same |
//!
//! herdr-core has one connection for everything, so its data cases are skipped. The relay closes both ends at once, so
//! both sides are told and no time is spent waiting for a silent link to be given up: this measures what a client's
//! code does after the news, not how long a network takes to deliver it.
//!
//! The value of a sample is the time from the cut to the reply of the first request typed after it (in microseconds).
//! The link cases keep their parts in `extra`: `detect_us` (until the caller sees the connection is over) and
//! `reopen_us` (from then until a new connection has read its first world). `first_item_us` is the time to the
//! first item of the new attachment.
//!
//! What was lost is counted in the records themselves. `loss.sent` is the number of records the program printed after
//! the last one the caller had seen before the cut (in a data case, all of them: the attachment is the same), and
//! `loss.received` the number of those that the stream carried on with delivered, each counted once. Records that
//! came twice are counted apart in `repeats`. A new attachment starts the caller's picture afresh, so only what it
//! delivered counts: its first paint (a restore snapshot or a repaint of the screen and its history) and then live
//! output. `first_record` and `last_record` show how far back a first paint reached.
//!
//! The probe's records are found in the bytes by their own shape ([`RecordScan`]), so the terminal must be at least
//! 64 columns wide (a record wrapped by the terminal would not be found).

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::json;

use dogr_shell::watch::{WatchState, WorldWatch};
use dogr_shell::{Attachment, BackendKind, Error, ErrorKind, StreamItem};

use super::harness::{
    Attached, Case, EXTRA_CREDIT, End, Flow, SAMPLE_TIMEOUT, Scanner, pump, send_input,
    send_request, settle, usage,
};
use super::record::{Outcome, Sample, Series};
use super::scenarios::{Plan, micros};
use crate::cut::{Relay, Which};
use crate::live::{self, Live, SshFlags, Terminals};
use crate::probe::{FLOOD_RECORD, FloodCounter, RecordScan, tick_bytes};
use crate::source::{RexAddress, Source};

/// The scenario's name in records.
pub const NAME: &str = "reconnect";

/// The longest a sample waits for the reply after the cut.
pub const LIMIT: Duration = Duration::from_secs(30);

/// The probe's interval between records, in milliseconds.
pub const TICK_MS: u64 = 10;

/// How many records the caller has seen before the cut is made, so that the cut meets a stream in flow.
pub(super) const WARM_RECORDS: usize = 20;

/// How long the caller waits between two tries to open a connection again.
pub(super) const REOPEN_PAUSE: Duration = Duration::from_millis(50);

/// How long a new connection may take to deliver its first world before the try counts as failed.
pub(super) const REOPEN_WORLD: Duration = Duration::from_secs(1);

/// How often the caller looks at whether its connection is over while the old attachment is read.
pub(super) const DETECT_SLICE: Duration = Duration::from_millis(1);

/// The narrowest terminal in which a record is not wrapped (a record and its line end).
pub const MIN_COLS: u16 = (FLOOD_RECORD + 2) as u16;

/// Whether the caller reconnects itself or leaves it to the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// Every connection is cut and the caller opens a new one and attaches again.
    Link,
    /// Only the data connections are cut (Rex) and the caller waits on the attachment it has.
    Data,
}

/// One case of the scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    /// The case's name, which is its metric.
    pub name: &'static str,
    /// What is cut and what the caller does about it.
    pub shape: Shape,
    /// How long new connections are refused after the cut (zero: none).
    pub outage: Duration,
}

impl Spec {
    /// The connections the cut closes.
    fn which(&self) -> Which {
        match self.shape {
            Shape::Link => Which::All,
            Shape::Data => Which::Data,
        }
    }
}

/// The cases, in the order they run.
// TEST:bench_scenarios[the_reconnect_cases_are_what_the_design_says]
pub fn specs() -> Vec<Spec> {
    vec![
        Spec {
            name: "link_cut",
            shape: Shape::Link,
            outage: Duration::ZERO,
        },
        Spec {
            name: "link_cut_1s",
            shape: Shape::Link,
            outage: Duration::from_secs(1),
        },
        Spec {
            name: "data_cut",
            shape: Shape::Data,
            outage: Duration::ZERO,
        },
        Spec {
            name: "data_cut_1s",
            shape: Shape::Data,
            outage: Duration::from_secs(1),
        },
    ]
}

/// What the records of one stream say about what was lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tally {
    /// Records the program printed after the cut point.
    pub sent: u64,
    /// Distinct records among them that the stream delivered.
    pub received: u64,
    /// Deliveries beyond the first of a record in that range.
    pub repeats: u64,
    /// Records delivered that were printed at or before the cut point (the first paint's history).
    pub older: u64,
    /// The first record delivered, whatever its number.
    pub first: Option<u64>,
    /// The last record delivered, whatever its number.
    pub last: Option<u64>,
}

/// Counts what a stream delivered against what the program printed.
///
/// * `after` - the number of the last record the caller had before the cut; `None` counts from the first record.
/// * `generated` - how many records the program printed in all (numbers `0..generated`).
/// * `found` - the numbers delivered, in the order they came; one that came twice is listed twice.
// TEST:bench_scenarios[a_tally_counts_each_record_once_and_repeats_apart]
pub fn tally(after: Option<u64>, generated: u64, found: &[u64]) -> Tally {
    let start = after.map_or(0, |last| last + 1);
    let mut seen = std::collections::BTreeSet::new();
    let mut tally = Tally {
        sent: generated.saturating_sub(start),
        first: found.first().copied(),
        last: found.last().copied(),
        ..Tally::default()
    };
    for &number in found {
        if number < start {
            tally.older += 1;
        } else if number < generated {
            if seen.insert(number) {
                tally.received += 1;
            } else {
                tally.repeats += 1;
            }
        }
    }
    tally
}

/// How one wait for the reply ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    /// The reply came this long after the cut.
    Usable(Duration),
    /// The limit passed after this long.
    TimedOut(Duration),
    /// The attachment ended after this long.
    Ended(Duration),
    /// A step could not be made: the word says which.
    Refused(String),
}

/// What a sample learned on the way.
#[derive(Debug, Clone, Default)]
pub struct Counts {
    /// How many connections the cut closed.
    pub cut: usize,
    /// Until the caller saw its connection was over (link cases).
    pub detect: Option<Duration>,
    /// From then until a new connection had read its first world (link cases).
    pub reopen: Option<Duration>,
    /// From the cut to the first item of the attachment that carried on.
    pub first_item: Option<Duration>,
    /// Bytes of the restore snapshot of the new attachment (Rex), when there was one.
    pub restore_bytes: u64,
    /// Whether the caller made a new attachment.
    pub reattached: bool,
    /// The number of the last record the caller had before the cut.
    pub before_cut: Option<u64>,
    /// How many records the program said it printed (the end line); `None` when the line never came.
    pub generated: Option<u64>,
    /// What the records said, when the end line came.
    pub tally: Option<Tally>,
    /// The refused attempts to attach before one worked.
    pub conflicts: u32,
    /// How many failed inputs the stream reported.
    pub input_failed: u32,
    /// How the attachment ended, when it did (the library's name for the reason).
    pub ended: Option<String>,
}

/// Turns the end of one sample into a record.
///
/// * `spec` - the case.
/// * `ending` - how the wait ended.
/// * `counts` - what was learned on the way.
/// * `warmup` - whether it is a warm-up sample.
// TEST:bench_scenarios[a_reconnect_sample_says_what_was_lost]
pub fn sample_of(spec: &Spec, ending: Ending, counts: &Counts, warmup: bool) -> Sample {
    let mut sample = match &ending {
        Ending::Usable(elapsed) => Sample::measured(micros(*elapsed), warmup),
        Ending::TimedOut(waited) => Sample::failed(Some(micros(*waited)), Outcome::Timeout, warmup),
        Ending::Ended(_) => Sample::failed(None, Outcome::Ended, warmup),
        Ending::Refused(word) => Sample::failed(None, Outcome::Refused(word.clone()), warmup),
    };
    sample.loss.ended_early = u32::from(matches!(ending, Ending::Ended(_)));
    sample.loss.input_failed = counts.input_failed;
    let extra = &mut sample.extra;
    extra.insert("outage_ms".into(), json!(spec.outage.as_millis() as u64));
    extra.insert("connections_cut".into(), json!(counts.cut));
    extra.insert("reattached".into(), json!(counts.reattached));
    if let Some(detect) = counts.detect {
        extra.insert("detect_us".into(), json!(micros(detect)));
    }
    if let Some(reopen) = counts.reopen {
        extra.insert("reopen_us".into(), json!(micros(reopen)));
    }
    if let Some(first) = counts.first_item {
        extra.insert("first_item_us".into(), json!(micros(first)));
    }
    if counts.restore_bytes > 0 {
        extra.insert("restore_bytes".into(), json!(counts.restore_bytes));
    }
    if counts.conflicts > 0 {
        extra.insert("attach_conflicts".into(), json!(counts.conflicts));
    }
    if let Some(how) = &counts.ended {
        extra.insert("ended_how".into(), json!(how));
    }
    if let Some(last) = counts.before_cut {
        extra.insert("last_before_cut".into(), json!(last));
    }
    match (&counts.tally, counts.generated) {
        (Some(tally), Some(generated)) => {
            sample.loss.sent = u32::try_from(tally.sent).unwrap_or(u32::MAX);
            sample.loss.received = u32::try_from(tally.received).unwrap_or(u32::MAX);
            let extra = &mut sample.extra;
            extra.insert("records_generated".into(), json!(generated));
            extra.insert("repeats".into(), json!(tally.repeats));
            extra.insert("older_records".into(), json!(tally.older));
            if let (Some(first), Some(last)) = (tally.first, tally.last) {
                extra.insert("first_record".into(), json!(first));
                extra.insert("last_record".into(), json!(last));
            }
        }
        // The reply came but the program's end line did not: the time is good, the count is not known.
        _ => {
            sample.extra.insert("count_missing".into(), json!(true));
        }
    }
    sample
}

/// Feeds one stream item to the counters: records from a restore and from output, the end line from output only.
///
/// * `item` - the item.
/// * `scan` - finds the records anywhere in the bytes.
/// * `counter` - reads the probe's end line.
pub(super) fn take(item: &StreamItem, scan: &mut RecordScan, counter: &mut FloodCounter) {
    match item {
        StreamItem::Restore(restore) => scan.feed(&restore.bytes),
        StreamItem::Output(bytes) => {
            scan.feed(bytes);
            counter.feed(bytes);
        }
        _ => {}
    }
}

/// The socket of a source the relay can stand in front of.
///
/// * `source` - what the run is connected to.
///
/// Returns the socket, or the reason the scenario cannot run there.
fn socket_of(source: &Source) -> Result<&Path, String> {
    match source {
        Source::Socket(path) | Source::Dogr(path) | Source::Rex(RexAddress::Unix(path)) => Ok(path),
        Source::Rex(RexAddress::Ssh(_)) => Err(
            "the relay stands in front of a Unix socket; a Rex server reached over ssh is measured by `transport`"
                .into(),
        ),
        _ => Err("the scenario needs a running backend".into()),
    }
}

/// The source that reaches the backend through the relay.
///
/// * `source` - what the run is connected to (its kind decides what the relay's socket speaks).
/// * `relay` - the relay's socket.
fn through(source: &Source, relay: &Path) -> Source {
    match source {
        Source::Rex(_) => Source::Rex(RexAddress::Unix(relay.to_path_buf())),
        Source::Dogr(_) => Source::Dogr(relay.to_path_buf()),
        _ => Source::Socket(relay.to_path_buf()),
    }
}

/// A connection through the relay (or the forward) and the watch that read its first world.
pub(super) type Link = (Box<dyn Terminals>, Box<dyn WorldWatch>);

/// Opens a connection through the relay and reads its first world.
///
/// * `source` - the source that reaches the relay.
///
/// Returns the connection and its watch, or the error of the step that failed. A connection that opens but is dead
/// at once (the relay accepts and closes during an outage) fails at the world.
fn open_proxy(source: &Source) -> Result<Link, Error> {
    let proxy = live::open(source, &SshFlags::default())?;
    let watch = proxy.watch(1)?;
    if watch.wait_newer(None, REOPEN_WORLD).is_none() {
        proxy.close();
        return Err(Error::new(
            ErrorKind::Timeout,
            "no world arrived through the relay",
        ));
    }
    Ok((proxy, watch))
}

/// The sample of a step that could not be made.
///
/// * `spec` - the case.
/// * `word` - a short word that says which step.
/// * `counts` - what was learned before it.
/// * `warmup` - whether it is a warm-up sample.
pub(super) fn refused(spec: &Spec, word: String, counts: &Counts, warmup: bool) -> Sample {
    sample_of(spec, Ending::Refused(word), counts, warmup)
}

/// The attachment that carries on after the cut, with what it has delivered, and what it needs to stay alive.
// TEST:live_bench[reconnect_runs_on_both_backends, transport_runs_on_both_backends]
pub(super) struct Carry {
    /// The attachment the reply is waited on.
    pub(super) attachment: Attachment,
    /// The connection through the relay (or the forward) that the attachment lives on, and its watch (declared after
    /// the attachment, so the attachment ends first).
    pub(super) _link: Link,
    /// Finds the records in everything the attachment delivered.
    pub(super) scan: RecordScan,
    /// Reads the probe's end line.
    pub(super) counter: FloodCounter,
    /// The number of the last record the caller had before the cut; `None` counts from the first record.
    pub(super) after: Option<u64>,
}

/// Waits for the reply of the request typed after a cut, notes what came first, then stops the probe's ticking and
/// counts what the stream lost. Both `reconnect` and `transport` end a sample this way.
///
/// * `spec` - the case (its shape decides whether the time of the first item is kept).
/// * `carry` - the attachment that carries on and what it has delivered so far.
/// * `marker` - the marker the reply to the request will contain.
/// * `t0` - the instant of the cut, where every time here starts.
/// * `deadline` - when to give up waiting for the reply.
/// * `counts` - what the sample learned before this step; completed here.
/// * `warmup` - whether it is a warm-up sample.
///
/// Returns the sample.
// TEST:live_bench[reconnect_runs_on_both_backends, transport_runs_on_both_backends]
pub(super) fn finish(
    spec: &Spec,
    carry: &mut Carry,
    marker: &str,
    t0: Instant,
    deadline: Instant,
    mut counts: Counts,
    warmup: bool,
) -> Sample {
    // Wait for the reply, and note when the first item came and what a first paint carried.
    let mut scanner = Scanner::new(marker);
    let mut first_item = None;
    let mut reply_at = None;
    let mut restore_bytes = 0u64;
    let read = pump(&mut carry.attachment, deadline, |item, at| {
        first_item.get_or_insert(at);
        take(item, &mut carry.scan, &mut carry.counter);
        match item {
            StreamItem::Restore(restore) => restore_bytes += restore.bytes.len() as u64,
            StreamItem::Output(bytes) if scanner.feed(bytes) => {
                reply_at = Some(at);
                return Flow::Stop;
            }
            _ => {}
        }
        Flow::Continue
    });
    counts.restore_bytes = restore_bytes;
    counts.input_failed = read.input_failed;
    if let End::Ended(how) = &read.end {
        counts.ended = Some(how.clone());
    }
    if spec.shape == Shape::Link {
        counts.first_item = first_item.map(|at| at - t0);
    }
    let ending = match (reply_at, read.end) {
        (Some(at), _) => Ending::Usable(at - t0),
        (None, End::Ended(_)) => Ending::Ended(t0.elapsed()),
        (None, _) => Ending::TimedOut(t0.elapsed()),
    };
    if !matches!(ending, Ending::Usable(_)) {
        return sample_of(spec, ending, &counts, warmup);
    }

    // Stop the ticking and read what the program says it printed, to count what was lost.
    let stopped = send_input(&carry.attachment, tick_bytes(0)).is_ok();
    if stopped {
        pump(
            &mut carry.attachment,
            Instant::now() + SAMPLE_TIMEOUT,
            |item, _| {
                take(item, &mut carry.scan, &mut carry.counter);
                if carry.counter.count().end.is_some() {
                    Flow::Stop
                } else {
                    Flow::Continue
                }
            },
        );
    }
    counts.generated = carry.counter.count().end;
    counts.tally = counts
        .generated
        .map(|n| tally(carry.after, n, carry.scan.numbers()));
    sample_of(spec, ending, &counts, warmup)
}

/// Takes one sample of one case: a fresh terminal, a cut, and a wait for the first reply after it.
///
/// * `live` - the direct connection (the terminal is made and ended through it).
/// * `plan` - the grid and the probe program.
/// * `socket` - the backend's own socket.
/// * `source` - what the run is connected to.
/// * `spec` - the case.
/// * `history` - the history lines a new attachment asks for.
/// * `warmup` - whether it is a warm-up sample.
/// * `limit` - the longest to wait for the reply after the cut.
///
/// Returns the sample, or the error of a setup step that could not be made (a terminal that would not start).
// TEST:live_bench[reconnect_runs_on_both_backends]
#[allow(clippy::too_many_arguments)]
fn measure(
    live: &dyn Live,
    plan: &Plan,
    socket: &Path,
    source: &Source,
    spec: &Spec,
    history: usize,
    warmup: bool,
    limit: Duration,
) -> Result<Sample, Error> {
    // Declared in the order they must end in, backwards: attachments first, then the connections through the
    // relay, then the relay, and the terminal last (it is ended through the direct connection).
    let mut case = Case::open_tick(live, plan.grid, history, &plan.probe_exe)?;
    let relay = Relay::start(socket).map_err(|e| {
        Error::new(
            ErrorKind::Transport,
            format!("cannot start the relay: {}", e.kind()),
        )
    })?;
    let relay_source = through(source, relay.path());
    let (proxy, watch) = open_proxy(&relay_source)?;
    let Attached {
        attachment: mut first,
        ..
    } = case.attach_timed_via(&*proxy, 0, EXTRA_CREDIT)?;
    if !settle(&mut first) {
        return Err(Error::new(
            ErrorKind::Closed,
            "the terminal ended before the cut",
        ));
    }
    send_input(&first, tick_bytes(TICK_MS))?;
    // What the first attachment delivers, to know where the stream was when it was cut.
    let mut scan_first = RecordScan::default();
    let mut counter_first = FloodCounter::default();
    let warm = pump(&mut first, Instant::now() + SAMPLE_TIMEOUT, |item, _| {
        take(item, &mut scan_first, &mut counter_first);
        if scan_first.numbers().len() >= WARM_RECORDS {
            Flow::Stop
        } else {
            Flow::Continue
        }
    });
    if warm.end != End::Stopped {
        return Err(Error::new(
            ErrorKind::Timeout,
            "the probe printed no records before the cut",
        ));
    }
    // The request is made before the cut so that making it costs no time after it.
    let (request, marker) = case.next_request();

    // The cut. Its instant is read before the first connection is closed.
    let (t0, cut) = relay.cut(spec.which(), spec.outage);
    let mut counts = Counts {
        cut,
        ..Counts::default()
    };
    if cut == 0 {
        // A cut that closed nothing would measure nothing.
        return Ok(refused(spec, "nothing_cut".into(), &counts, warmup));
    }
    let deadline = t0 + limit;
    let mut sent = super::record::Loss::default();

    let mut carry = match spec.shape {
        Shape::Data => {
            // The caller does nothing but type: the attachment it has resumes by itself.
            if !send_request(&first, request, &mut sent) {
                return Ok(refused(spec, "input_refused".into(), &counts, warmup));
            }
            Carry {
                attachment: first,
                _link: (proxy, watch),
                scan: scan_first,
                counter: counter_first,
                after: None,
            }
        }
        Shape::Link => {
            // Read the old attachment until the connection is seen to be over.
            let noticed = loop {
                let read = pump(&mut first, Instant::now() + DETECT_SLICE, |item, _| {
                    take(item, &mut scan_first, &mut counter_first);
                    Flow::Continue
                });
                if matches!(read.end, End::Ended(_))
                    || matches!(watch.state(), WatchState::Ended(_))
                {
                    break Instant::now();
                }
                if Instant::now() >= deadline {
                    return Ok(sample_of(
                        spec,
                        Ending::TimedOut(t0.elapsed()),
                        &counts,
                        warmup,
                    ));
                }
            };
            counts.detect = Some(noticed - t0);
            counts.before_cut = scan_first.numbers().last().copied();
            first.handle().detach();
            drop(first);
            proxy.close();
            // A new connection, tried every 50 ms, that has read its first world.
            let (proxy_new, watch_new) = loop {
                match open_proxy(&relay_source) {
                    Ok(pair) => break pair,
                    Err(_) if Instant::now() < deadline => std::thread::sleep(REOPEN_PAUSE),
                    Err(_) => {
                        return Ok(sample_of(
                            spec,
                            Ending::TimedOut(t0.elapsed()),
                            &counts,
                            warmup,
                        ));
                    }
                }
            };
            counts.reopen = Some(Instant::now() - noticed);
            let attached = match case.attach_timed_via(&*proxy_new, history, EXTRA_CREDIT) {
                Ok(attached) => attached,
                Err(error) => {
                    let word = format!("attach_{:?}", error.kind).to_lowercase();
                    return Ok(refused(spec, word, &counts, warmup));
                }
            };
            counts.conflicts = attached.conflicts.count;
            counts.reattached = true;
            if !send_request(&attached.attachment, request, &mut sent) {
                return Ok(refused(spec, "input_refused".into(), &counts, warmup));
            }
            Carry {
                attachment: attached.attachment,
                _link: (proxy_new, watch_new),
                scan: RecordScan::default(),
                counter: FloodCounter::default(),
                after: counts.before_cut,
            }
        }
    };

    Ok(finish(
        spec, &mut carry, &marker, t0, deadline, counts, warmup,
    ))
}

/// Why a case cannot run on this run's backend, when it cannot.
///
/// * `plan` - what to run (its source says where the backend is).
/// * `kind` - the backend.
/// * `spec` - the case.
// TEST:bench_scenarios[the_reconnect_cases_are_skipped_where_they_cannot_run]
pub fn skip_reason(plan: &Plan, kind: BackendKind, spec: &Spec) -> Option<String> {
    if spec.shape == Shape::Data && kind.speaks_herdr() {
        return Some(
            "herdr-core carries everything on one connection, so its data cannot be cut alone"
                .into(),
        );
    }
    if plan.over_ssh {
        return Some(
            "the relay stands in front of a Unix socket, and this run is connected over ssh; `transport` measures the forward"
                .into(),
        );
    }
    match &plan.source {
        None => {
            Some("the scenario needs the backend's address to put the relay in front of it".into())
        }
        Some(source) => socket_of(source).err(),
    }
}

/// Runs the scenario: every case, `plan.warmup + plan.samples` times, each time in a fresh terminal.
///
/// Whatever was measured stays in `series` when a step fails half way. A case that cannot run here is written as
/// skipped, with the reason.
///
/// * `live` - the direct connection.
/// * `plan` - how many samples, the history sizes of the link cases, the size of the terminal and the probe program.
/// * `limit` - the longest a sample waits for the reply after the cut.
/// * `series` - where the finished series go.
///
/// Returns `Ok` when every case ran (also with censored and ended samples), or the error of the step that could not
/// be made.
// TEST:live_bench[reconnect_runs_on_both_backends]
pub fn run(
    live: &dyn Live,
    plan: &Plan,
    limit: Duration,
    series: &mut Vec<Series>,
) -> Result<(), Error> {
    if plan.grid.cols < MIN_COLS {
        return Err(usage(&format!(
            "reconnect needs a terminal at least {MIN_COLS} columns wide, so that a record is never wrapped"
        )));
    }
    let kind = live.kind();
    for spec in specs() {
        // A data cut has no first paint to ask for, so it runs once, with none.
        let histories = match spec.shape {
            Shape::Link => plan.histories.clone(),
            Shape::Data => vec![0],
        };
        for history in histories {
            let mut result = Series::new(NAME, spec.name, "us", history);
            if let Some(reason) = skip_reason(plan, kind, &spec) {
                result.skipped = Some(reason);
                series.push(result);
                continue;
            }
            // `skip_reason` has checked that there is a source with a socket.
            let (Some(source), Some(socket)) = (
                plan.source.as_ref(),
                plan.source.as_ref().and_then(|s| socket_of(s).ok()),
            ) else {
                continue;
            };
            let mut outcome = Ok(());
            for index in 0..plan.warmup + plan.samples {
                let warmup = index < plan.warmup;
                match measure(live, plan, socket, source, &spec, history, warmup, limit) {
                    Ok(sample) => result.samples.push(sample),
                    Err(error) => {
                        outcome = Err(error);
                        break;
                    }
                }
            }
            // What was measured is kept even when the case could not go on.
            series.push(result);
            outcome?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cases are the ones the design lists; the link cases come first and only the two data cases are Rex's.
    // TEST:bench_scenarios[the_reconnect_cases_are_what_the_design_says]
    #[test]
    fn the_reconnect_cases_are_what_the_design_says() {
        let all = specs();
        let names: Vec<_> = all.iter().map(|s| s.name).collect();
        assert_eq!(
            names,
            ["link_cut", "link_cut_1s", "data_cut", "data_cut_1s"]
        );
        let shapes: Vec<_> = all.iter().map(|s| s.shape).collect();
        assert_eq!(shapes, [Shape::Link, Shape::Link, Shape::Data, Shape::Data]);
        let outages: Vec<_> = all.iter().map(|s| s.outage).collect();
        assert_eq!(
            outages,
            [
                Duration::ZERO,
                Duration::from_secs(1),
                Duration::ZERO,
                Duration::from_secs(1)
            ]
        );
        assert_eq!(all[0].which(), Which::All);
        assert_eq!(all[2].which(), Which::Data);
        // A record and its line end must fit a row.
        assert_eq!(usize::from(MIN_COLS), FLOOD_RECORD + 2);
    }

    /// Each record counts once; a second delivery is a repeat; what is at or before the cut point is history.
    // TEST:bench_scenarios[a_tally_counts_each_record_once_and_repeats_apart]
    #[test]
    fn a_tally_counts_each_record_once_and_repeats_apart() {
        // Printed 0..=19, the caller had up to 9; the stream delivered 5..=8 (history), then 12, 13, 12, 14, 19.
        let found = [5, 6, 7, 8, 12, 13, 12, 14, 19];
        let t = tally(Some(9), 20, &found);
        assert_eq!(t.sent, 10);
        assert_eq!(t.received, 4);
        assert_eq!(t.repeats, 1);
        assert_eq!(t.older, 4);
        assert_eq!((t.first, t.last), (Some(5), Some(19)));
        // From the first record: everything counts.
        let t = tally(None, 5, &[0, 1, 2, 3, 4]);
        assert_eq!((t.sent, t.received, t.repeats, t.older), (5, 5, 0, 0));
        // Nothing delivered.
        let t = tally(Some(3), 10, &[]);
        assert_eq!((t.sent, t.received, t.first, t.last), (6, 0, None, None));
        // A number the program never printed is not counted.
        let t = tally(None, 3, &[0, 1, 2, 3]);
        assert_eq!((t.sent, t.received), (3, 3));
    }

    /// A sample carries the loss, the parts of the wait and the facts that tell a resume from a new attachment.
    // TEST:bench_scenarios[a_reconnect_sample_says_what_was_lost]
    #[test]
    fn a_reconnect_sample_says_what_was_lost() {
        let link = specs()[1];
        let counts = Counts {
            cut: 2,
            detect: Some(Duration::from_micros(300)),
            reopen: Some(Duration::from_millis(5)),
            first_item: Some(Duration::from_millis(1100)),
            restore_bytes: 4096,
            reattached: true,
            before_cut: Some(25),
            generated: Some(200),
            tally: Some(tally(Some(25), 200, &[170, 171, 172])),
            ..Counts::default()
        };
        let sample = sample_of(
            &link,
            Ending::Usable(Duration::from_millis(1200)),
            &counts,
            false,
        );
        assert_eq!(sample.value, Some(1_200_000));
        assert_eq!((sample.loss.sent, sample.loss.received), (174, 3));
        assert_eq!(sample.extra["outage_ms"], 1000);
        assert_eq!(sample.extra["detect_us"], 300);
        assert_eq!(sample.extra["reopen_us"], 5000);
        assert_eq!(sample.extra["first_item_us"], 1_100_000);
        assert_eq!(sample.extra["restore_bytes"], 4096);
        assert_eq!(sample.extra["reattached"], true);
        assert_eq!(sample.extra["last_before_cut"], 25);
        assert_eq!(sample.extra["records_generated"], 200);
        assert_eq!(sample.extra["first_record"], 170);
        assert!(!sample.extra.contains_key("count_missing"));
        // A reply without the end line still has its time, and says the count is missing.
        let unknown = sample_of(
            &link,
            Ending::Usable(Duration::from_millis(5)),
            &Counts::default(),
            true,
        );
        assert!(unknown.warmup && unknown.value.is_some());
        assert_eq!(unknown.extra["count_missing"], true);
        // A wait that ran out is censored at the time waited.
        let late = sample_of(
            &link,
            Ending::TimedOut(Duration::from_secs(30)),
            &counts,
            false,
        );
        assert_eq!(late.outcome, Outcome::Timeout);
        assert_eq!(late.value, Some(30_000_000));
        let ended = sample_of(&link, Ending::Ended(Duration::from_secs(1)), &counts, false);
        assert_eq!((ended.outcome, ended.loss.ended_early), (Outcome::Ended, 1));
    }

    /// A case that cannot run says why: no data cases on herdr-core, no relay before an ssh address, no address.
    // TEST:bench_scenarios[the_reconnect_cases_are_skipped_where_they_cannot_run]
    #[test]
    fn the_reconnect_cases_are_skipped_where_they_cannot_run() {
        use crate::bench::scenarios::Scenario;
        use dogr_shell::Size;
        use std::path::PathBuf;
        let mut plan = Plan::new(
            Scenario::Reconnect,
            Size {
                cols: 100,
                rows: 30,
            },
            PathBuf::from("/x"),
        );
        let all = specs();
        // No address: nothing can run.
        assert!(skip_reason(&plan, BackendKind::Rex, &all[0]).is_some());
        plan.source = Some(Source::Socket(PathBuf::from("/tmp/x.sock")));
        assert_eq!(skip_reason(&plan, BackendKind::Herdr, &all[0]), None);
        assert!(
            skip_reason(&plan, BackendKind::Herdr, &all[2])
                .unwrap()
                .contains("one connection")
        );
        plan.source = Some(Source::Rex(RexAddress::Unix(PathBuf::from("/tmp/r.sock"))));
        assert_eq!(skip_reason(&plan, BackendKind::Rex, &all[2]), None);
        plan.source = Some(Source::Stub(crate::source::Stub::Herdr));
        assert!(skip_reason(&plan, BackendKind::Rex, &all[0]).is_some());
        // A run that is itself connected over ssh has no socket of its own for the relay to stand in front of.
        plan.source = Some(Source::Socket(PathBuf::from("/tmp/x.sock")));
        plan.over_ssh = true;
        assert!(
            skip_reason(&plan, BackendKind::Herdr, &all[0])
                .unwrap()
                .contains("over ssh")
        );
    }

    /// The source through the relay speaks the backend's own protocol.
    // TEST:bench_scenarios[the_reconnect_cases_are_skipped_where_they_cannot_run]
    #[test]
    fn the_source_through_the_relay_keeps_the_backend_kind() {
        use std::path::PathBuf;
        let relay = PathBuf::from("/tmp/relay.sock");
        assert_eq!(
            through(&Source::Socket(PathBuf::from("/a")), &relay),
            Source::Socket(relay.clone())
        );
        assert_eq!(
            through(&Source::Rex(RexAddress::Unix(PathBuf::from("/a"))), &relay),
            Source::Rex(RexAddress::Unix(relay))
        );
    }
}

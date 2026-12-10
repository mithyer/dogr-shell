//! The `scale` scenario (design section 12.2, D46): what many attached terminals cost in time and in memory.
//!
//! For every count in `plan.panes` (1, 8 and 32 by default) the scenario starts that many terminals, attaches to all of
//! them at once and measures, in this order:
//!
//! | Series (`_n<count>`) | Unit | What one sample is |
//! |---|---|---|
//! | `open` | us | the time to start every terminal and have its probe ready (one sample; the setup, not the measurement) |
//! | `attach_all` | us | the sum, over the terminals, of the time from calling attach to the first content; one sample per round, each round attaches to all of them again |
//! | `echo_idle` | us | a typed request answered on the first terminal while the others are quiet |
//! | `echo_busy` | us | the same, typed 10 ms after every other terminal was told to print 1 MiB, with each of them read by a thread of its own |
//! | `rss_client` | bytes | resident memory of this process and what it started, with all terminals attached and read |
//! | `rss_server` | bytes | resident memory of the backend's own processes that the run's instance added (only on a scratch instance) |
//!
//! The first terminal runs the probe in `echo` mode and the others in `burst` mode, so a flood on one never touches
//! the one that is timed. `attach_all` keeps its numbers apart from `first_byte`'s on purpose: it is a sum over a
//! count of attachments made one after the other, and its `extra` says the count, the mean and the slowest. The last
//! round's attachments are kept for the rest of the count; the earlier rounds detach theirs.
//!
//! `echo_busy` is one fresh load per sample: the first sample's floods are over (every end line was read) before the
//! next one starts, and a sample that finds a pane unfinished stops the series, because its leftovers would be read as
//! the next flood's. What the other terminals delivered is in the sample's `extra` (`records_generated`,
//! `records_seen`, `breaks`, `bytes_delivered`, `others_finished`, `busy_us` and, when all finished, `bytes_per_s`),
//! never in `loss`, whose `sent` and `received` stay the count of typed requests.
//!
//! Memory is the resident set size from `ps` (see [`crate::memory`]): a high-water mark, since an allocator keeps what
//! it took. The value of a memory sample is the reading with everything attached and read; the readings before the
//! terminals were started (`before_open`), after they were started (`after_open`) and after the busy samples
//! (`after_busy`) are in `extra`, with the memory per terminal of the two steps (`per_pane_open`, `per_pane_attach`).
//! The counts run in the order given in one backend instance, so a later count starts from what an earlier one left
//! behind: read the per-terminal numbers, and compare a count of one backend with the same count of the other.
//!
//! What is not measured: the cost of the shells and probes (the same on both backends, and not part of the way the
//! terminals are reached), the cost of drawing, and any count above [`MAX_PANES`].

use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use dogr_shell::{Attachment, Error, ErrorKind, Input, StreamItem};

use super::harness::{Attached, Case, End, Flow, SAMPLE_TIMEOUT, pump, settle, usage};
use super::record::{Outcome, Sample, Series};
use super::scenarios::{Plan, echo_round, first_content, micros};
use crate::live::Live;
use crate::memory::{self, Reading};
use crate::probe::{FloodCounter, flood_records};

/// The scenario's name in records.
pub const NAME: &str = "scale";

/// The longest a busy sample waits for the end lines of the other terminals.
pub const LIMIT: Duration = Duration::from_secs(30);

/// How much each of the other terminals prints in a busy sample.
pub const BUSY_BYTES: usize = 1 << 20;

/// How long after the floods are asked for the typed request of a busy sample goes out, so that it meets floods that
/// are under way and not floods that have only been asked for (a flood of this size lasts 30 ms or more).
pub const BUSY_LEAD: Duration = Duration::from_millis(10);

/// The largest count of terminals a run accepts (a run that asks for more is a mistake, not a measurement).
pub const MAX_PANES: usize = 64;

/// The counts a run measures when the person does not say.
// TEST:bench_scenarios[a_plan_has_the_defaults_of_its_scenario]
pub fn default_panes() -> Vec<usize> {
    vec![1, 8, 32]
}

/// Checks the counts of a plan.
///
/// * `panes` - the counts.
///
/// Returns an error for an empty list, a count of zero or above [`MAX_PANES`], or a count named twice (its series
/// would carry one name).
// TEST:bench_scenarios[the_counts_of_a_scale_run_are_checked]
pub fn check_panes(panes: &[usize]) -> Result<(), Error> {
    if panes.is_empty() {
        return Err(usage("scale needs at least one count of terminals"));
    }
    for (index, &count) in panes.iter().enumerate() {
        if count == 0 || count > MAX_PANES {
            return Err(usage(&format!(
                "a count of terminals is between 1 and {MAX_PANES}, not {count}"
            )));
        }
        if panes[..index].contains(&count) {
            return Err(usage(&format!("the count {count} is named twice")));
        }
    }
    Ok(())
}

/// The series of one count.
struct Count {
    /// Starting the terminals.
    open: Series,
    /// Attaching to all of them.
    attach: Series,
    /// A typed request while the others are quiet.
    idle: Series,
    /// A typed request while the others print.
    busy: Series,
    /// Memory of this side.
    client: Series,
    /// Memory of the backend.
    server: Series,
}

impl Count {
    /// Empty series for a count.
    ///
    /// * `panes` - the count.
    fn new(panes: usize) -> Count {
        let make =
            |name: &str, unit: &'static str| Series::new(NAME, format!("{name}_n{panes}"), unit, 0);
        Count {
            open: make("open", "us"),
            attach: make("attach_all", "us"),
            idle: make("echo_idle", "us"),
            busy: make("echo_busy", "us"),
            client: make("rss_client", "bytes"),
            server: make("rss_server", "bytes"),
        }
    }

    /// The series in the order they are written.
    fn into_series(self) -> Vec<Series> {
        vec![
            self.open,
            self.attach,
            self.idle,
            self.busy,
            self.client,
            self.server,
        ]
    }
}

/// What one round of attaching to every terminal saw.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Round {
    /// The sum of the times from calling attach to the first content, over the terminals that delivered one.
    pub total: Duration,
    /// The longest of those times.
    pub slowest: Duration,
    /// The time from the first call to the last first content, including the pauses of refused attempts.
    pub wall: Duration,
    /// Terminals whose first content did not come in time.
    pub unfinished: u32,
    /// Terminals whose attachment ended before any content.
    pub ended: u32,
    /// Attempts a backend refused with `Conflict`, over all terminals.
    pub conflicts: u32,
    /// The time those attempts and their pauses took.
    pub conflict_wait: Duration,
}

/// Turns one round into a sample.
///
/// * `round` - what the round saw.
/// * `panes` - how many terminals it attached to.
/// * `warmup` - whether it is a warm-up sample.
// TEST:bench_scenarios[an_attach_round_says_how_it_went]
pub fn attach_sample(round: &Round, panes: usize, warmup: bool) -> Sample {
    let mut sample = if round.ended > 0 {
        Sample::failed(None, Outcome::Ended, warmup)
    } else if round.unfinished > 0 {
        // A lower bound: every terminal that did not answer waited the whole limit.
        let waited = round.total + SAMPLE_TIMEOUT * round.unfinished;
        Sample::failed(Some(micros(waited)), Outcome::Timeout, warmup)
    } else {
        Sample::measured(micros(round.total), warmup)
    };
    sample.loss.ended_early = round.ended;
    let extra = &mut sample.extra;
    extra.insert("panes".into(), json!(panes));
    extra.insert("wall_us".into(), json!(micros(round.wall)));
    extra.insert(
        "mean_us".into(),
        json!(micros(
            round.total / u32::try_from(panes).unwrap_or(1).max(1)
        )),
    );
    extra.insert("slowest_us".into(), json!(micros(round.slowest)));
    if round.conflicts > 0 {
        extra.insert("attach_conflicts".into(), json!(round.conflicts));
        extra.insert(
            "attach_conflict_wait_us".into(),
            json!(micros(round.conflict_wait)),
        );
    }
    sample
}

/// The sample of the time it took to start every terminal.
///
/// * `panes` - how many were started.
/// * `elapsed` - how long it took, probes ready included.
// TEST:bench_scenarios[an_attach_round_says_how_it_went]
pub fn open_sample(panes: usize, elapsed: Duration) -> Sample {
    let mut sample = Sample::measured(micros(elapsed), false);
    sample.extra.insert("panes".into(), json!(panes));
    sample.extra.insert(
        "per_pane_us".into(),
        json!(micros(elapsed / u32::try_from(panes).unwrap_or(1).max(1))),
    );
    sample
}

/// Attaches to every terminal, one after the other, and waits for the first content of each.
///
/// * `cases` - the terminals.
///
/// Returns the attachments (one per terminal, in order) and what the round saw, or the error of an attach the backend
/// refused for another reason than a conflict. A terminal whose content does not come keeps its attachment, so the
/// caller can end it properly.
// TEST:live_bench[scale_runs_on_both_backends]
fn attach_round(cases: &[Case<'_>]) -> Result<(Vec<Attachment>, Round), Error> {
    let began = Instant::now();
    let mut attachments = Vec::with_capacity(cases.len());
    let mut round = Round::default();
    for case in cases {
        let Attached {
            mut attachment,
            start,
            conflicts,
        } = case.attach_timed()?;
        let mut first = None;
        let pumped = pump(
            &mut attachment,
            start + SAMPLE_TIMEOUT,
            |item, at| match first_content(item) {
                Some(_) => {
                    first = Some(at - start);
                    Flow::Stop
                }
                None => Flow::Continue,
            },
        );
        match first {
            Some(elapsed) => {
                round.total += elapsed;
                round.slowest = round.slowest.max(elapsed);
            }
            None if matches!(pumped.end, End::Ended(_)) => round.ended += 1,
            None => round.unfinished += 1,
        }
        round.conflicts += conflicts.count;
        round.conflict_wait += conflicts.waited;
        attachments.push(attachment);
    }
    round.wall = began.elapsed();
    Ok((attachments, round))
}

/// What one terminal's reader saw while its flood arrived.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Drained {
    /// Distinct records seen.
    pub seen: u64,
    /// Records that did not follow their predecessor.
    pub breaks: u64,
    /// Bytes of output delivered.
    pub bytes: u64,
    /// When the end line was read, counted from the moment the flood was asked for; `None` when it never was.
    pub done: Option<Duration>,
    /// Whether the attachment ended.
    pub ended: bool,
}

/// Reads one attachment until its flood's end line, a deadline or the end of the attachment.
///
/// * `attachment` - the attachment to read.
/// * `kick` - the moment the flood was asked for.
/// * `deadline` - when to give up.
// TEST:live_bench[scale_runs_on_both_backends]
fn drain(attachment: &mut Attachment, kick: Instant, deadline: Instant) -> Drained {
    let mut counter = FloodCounter::default();
    let mut drained = Drained::default();
    let pumped = pump(attachment, deadline, |item, at| match item {
        StreamItem::Output(bytes) => {
            drained.bytes += bytes.len() as u64;
            counter.feed(bytes);
            if counter.count().end.is_some() {
                drained.done = Some(at - kick);
                Flow::Stop
            } else {
                Flow::Continue
            }
        }
        _ => Flow::Continue,
    });
    let seen = counter.count();
    drained.seen = seen.seen;
    drained.breaks = seen.breaks;
    drained.ended = matches!(pumped.end, End::Ended(_));
    drained
}

/// Writes what the other terminals did into the sample of a busy request, and says whether the series must stop.
///
/// * `sample` - the typed request's sample.
/// * `panes` - how many terminals there are in all.
/// * `asked` - how many of the others were told to print.
/// * `drained` - what the readers of those saw (one for each one asked).
///
/// Returns whether a terminal was left unfinished or ended: its leftovers would be read as the next flood's.
// TEST:bench_scenarios[a_busy_sample_counts_what_the_others_did]
pub fn note_busy(sample: &mut Sample, panes: usize, asked: usize, drained: &[Drained]) -> bool {
    let finished = drained.iter().filter(|d| d.done.is_some()).count();
    let ended = drained.iter().filter(|d| d.ended).count();
    let delivered: u64 = drained.iter().map(|d| d.bytes).sum();
    let extra = &mut sample.extra;
    extra.insert("panes".into(), json!(panes));
    extra.insert("others".into(), json!(panes - 1));
    extra.insert("others_asked".into(), json!(asked));
    extra.insert("others_finished".into(), json!(finished));
    extra.insert("others_ended".into(), json!(ended));
    extra.insert("bytes_each".into(), json!(BUSY_BYTES));
    extra.insert("lead_ms".into(), json!(BUSY_LEAD.as_millis() as u64));
    extra.insert(
        "records_generated".into(),
        json!(asked * flood_records(BUSY_BYTES)),
    );
    extra.insert(
        "records_seen".into(),
        json!(drained.iter().map(|d| d.seen).sum::<u64>()),
    );
    extra.insert(
        "breaks".into(),
        json!(drained.iter().map(|d| d.breaks).sum::<u64>()),
    );
    extra.insert("bytes_delivered".into(), json!(delivered));
    // The time until the last end line, and a rate only when there was one from every terminal that was asked.
    if let Some(last) = drained.iter().filter_map(|d| d.done).max() {
        extra.insert("busy_us".into(), json!(micros(last)));
        if finished == asked {
            let rate = u128::from(delivered) * 1_000_000 / u128::from(micros(last));
            extra.insert("bytes_per_s".into(), json!(rate as u64));
        }
    }
    finished != asked
}

/// One busy sample: every other terminal is told to print, each is read by a thread, and a request is typed on the
/// first terminal at once.
///
/// * `cases` - the terminals (the first answers typed requests, there is at least one more).
/// * `attachments` - the attachments to them, in the same order.
/// * `warmup` - whether it is a warm-up sample.
/// * `limit` - the longest to wait for the end lines.
///
/// Returns the sample and whether the series must stop.
// TEST:live_bench[scale_runs_on_both_backends]
fn busy_round(
    cases: &mut [Case<'_>],
    attachments: &mut [Attachment],
    warmup: bool,
    limit: Duration,
) -> (Sample, bool) {
    let panes = cases.len();
    let (first_case, other_cases) = cases
        .split_first_mut()
        .expect("busy_round needs two terminals");
    let (first_attachment, others) = attachments
        .split_first_mut()
        .expect("busy_round needs two attachments");
    let kick = Instant::now();
    // Tell every other terminal to print. One that refuses the request has nothing to wait for.
    let asked: Vec<bool> = other_cases
        .iter()
        .zip(others.iter())
        .map(|(case, attachment)| {
            attachment
                .handle()
                .send(Input::Bytes(case.burst_request(BUSY_BYTES as u64)))
                .is_ok()
        })
        .collect();
    let deadline = kick + limit;
    let (echo, drained) = thread::scope(|scope| {
        let readers: Vec<_> = others
            .iter_mut()
            .zip(&asked)
            .filter(|(_, ok)| **ok)
            .map(|(attachment, _)| scope.spawn(move || drain(attachment, kick, deadline)))
            .collect();
        // The typed request goes out while the floods are under way.
        thread::sleep(BUSY_LEAD);
        let echo = echo_round(first_case, first_attachment, warmup);
        let drained: Vec<Drained> = readers
            .into_iter()
            .map(|reader| reader.join().unwrap_or_default())
            .collect();
        (echo, drained)
    });
    let (mut sample, ended) = echo;
    let asked_count = asked.iter().filter(|ok| **ok).count();
    let unfinished = note_busy(&mut sample, panes, asked_count, &drained);
    sample
        .extra
        .insert("others_refused".into(), json!(asked.len() - asked_count));
    (sample, ended || unfinished)
}

/// The memory readings of one count.
#[derive(Debug, Clone, Copy)]
pub struct Readings {
    /// Before any terminal of the count was started.
    pub before: Reading,
    /// After they were started, before anything attached.
    pub opened: Reading,
    /// With everything attached and read.
    pub attached: Reading,
    /// After the busy samples; `None` when there were none.
    pub busy: Option<Reading>,
}

/// Turns the readings of one side into a sample.
///
/// * `panes` - how many terminals the count has.
/// * `readings` - the readings.
/// * `side` - which number of a reading to use (`None` when that side was not read).
///
/// Returns the sample, or `None` when the side has no reading at the steady point.
// TEST:bench_scenarios[a_memory_sample_has_its_steps_and_the_cost_per_terminal]
pub fn memory_sample(
    panes: usize,
    readings: &Readings,
    side: impl Fn(&Reading) -> Option<u64>,
) -> Option<Sample> {
    let attached = side(&readings.attached)?;
    let mut sample = Sample::measured(attached.max(1), false);
    let extra = &mut sample.extra;
    extra.insert("panes".into(), json!(panes));
    let before = side(&readings.before);
    let opened = side(&readings.opened);
    if let Some(value) = before {
        extra.insert("before_open".into(), json!(value));
    }
    if let Some(value) = opened {
        extra.insert("after_open".into(), json!(value));
    }
    if let Some(value) = readings.busy.as_ref().and_then(&side) {
        extra.insert("after_busy".into(), json!(value));
    }
    // A reading that fell (pages the system took back) is a step of nothing, never a negative number.
    let per_pane = |from: u64, to: u64| to.saturating_sub(from) / panes as u64;
    if let (Some(before), Some(opened)) = (before, opened) {
        extra.insert("per_pane_open".into(), json!(per_pane(before, opened)));
    }
    if let Some(opened) = opened {
        extra.insert("per_pane_attach".into(), json!(per_pane(opened, attached)));
    }
    Some(sample)
}

/// Measures one count of terminals.
///
/// * `live` - the connection.
/// * `plan` - the grid, the probe program, the samples and the memory baseline.
/// * `panes` - how many terminals.
/// * `limit` - the longest a busy sample waits for the end lines.
/// * `out` - where the finished series go (what was measured stays there when a step fails).
// TEST:live_bench[scale_runs_on_both_backends]
fn measure(
    live: &dyn Live,
    plan: &Plan,
    panes: usize,
    limit: Duration,
    out: &mut Count,
) -> Result<(), Error> {
    let kind = live.kind();
    let baseline = plan.baseline.as_deref();
    let rounds = plan.warmup + plan.samples;
    let before = memory::read(kind, baseline);

    // The terminals. The first answers typed requests; the others print a flood when asked. The cases are declared
    // before the attachments, so the attachments are dropped first and the terminals end last.
    let began = Instant::now();
    let mut cases: Vec<Case<'_>> = Vec::with_capacity(panes);
    cases.push(Case::open(live, plan.grid, 0, &plan.probe_exe)?);
    for _ in 1..panes {
        cases.push(Case::open_burst(live, plan.grid, &plan.probe_exe)?);
    }
    out.open.samples.push(open_sample(panes, began.elapsed()));
    let opened = memory::read(kind, baseline);

    // Attach to all of them, `rounds` times; the last round's attachments stay.
    let mut attachments: Vec<Attachment> = Vec::new();
    for index in 0..rounds {
        let (kept, round) = attach_round(&cases)?;
        out.attach
            .samples
            .push(attach_sample(&round, panes, index < plan.warmup));
        if round.ended > 0 || round.unfinished > 0 {
            for attachment in &kept {
                attachment.handle().detach();
            }
            return Err(Error::new(
                ErrorKind::Timeout,
                format!(
                    "{} of {panes} terminals showed nothing in time, {} ended",
                    round.unfinished, round.ended
                ),
            ));
        }
        if index + 1 == rounds {
            attachments = kept;
        } else {
            for attachment in &kept {
                attachment.handle().detach();
            }
        }
    }
    // The first paints are read, so that what is measured next starts from quiet streams.
    for attachment in &mut attachments {
        if !settle(attachment) {
            return Err(Error::new(
                ErrorKind::Closed,
                "an attachment ended while the first paints were read",
            ));
        }
    }
    let attached = memory::read(kind, baseline);

    let mut alive = true;
    for index in 0..rounds {
        let (sample, ended) = echo_round(&mut cases[0], &mut attachments[0], index < plan.warmup);
        out.idle.samples.push(sample);
        if ended {
            alive = false;
            break;
        }
    }
    let mut busy = None;
    if panes > 1 && alive {
        for index in 0..rounds {
            let (sample, stop) =
                busy_round(&mut cases, &mut attachments, index < plan.warmup, limit);
            out.busy.samples.push(sample);
            if stop {
                break;
            }
        }
        busy = Some(memory::read(kind, baseline));
    }

    let readings = Readings {
        before,
        opened,
        attached,
        busy,
    };
    if let Some(sample) = memory_sample(panes, &readings, |r| Some(r.client)) {
        out.client.samples.push(sample);
    }
    if let Some(sample) = memory_sample(panes, &readings, |r| r.server) {
        out.server.samples.push(sample);
    }
    for attachment in &attachments {
        attachment.handle().detach();
    }
    Ok(())
}

/// Runs the scenario: every count, in the order given.
///
/// Whatever was measured stays in `series` when a step fails half way.
///
/// * `live` - the connection.
/// * `plan` - the counts, the samples, the grid, the probe program and the memory baseline.
/// * `limit` - the longest a busy sample waits for the end lines.
/// * `series` - where the finished series go.
///
/// Returns `Ok` when every count ran, or the error of the step that could not be made (a terminal that would not
/// start, an attach that showed nothing).
// TEST:live_bench[scale_runs_on_both_backends]
pub fn run(
    live: &dyn Live,
    plan: &Plan,
    limit: Duration,
    series: &mut Vec<Series>,
) -> Result<(), Error> {
    check_panes(&plan.panes)?;
    if plan.samples == 0 {
        return Err(usage("a run needs at least one sample"));
    }
    for &panes in &plan.panes {
        let mut count = Count::new(panes);
        let result = measure(live, plan, panes, limit, &mut count);
        series.extend(count.into_series());
        result?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A round that went well.
    fn good() -> Round {
        Round {
            total: Duration::from_millis(80),
            slowest: Duration::from_millis(20),
            wall: Duration::from_millis(90),
            ..Round::default()
        }
    }

    /// The counts are between one and the largest, and each is named once.
    // TEST:bench_scenarios[the_counts_of_a_scale_run_are_checked]
    #[test]
    fn the_counts_of_a_scale_run_are_checked() {
        assert!(check_panes(&default_panes()).is_ok());
        assert!(check_panes(&[1, MAX_PANES]).is_ok());
        for bad in [vec![], vec![0], vec![MAX_PANES + 1], vec![8, 8]] {
            assert!(check_panes(&bad).is_err(), "{bad:?}");
        }
    }

    /// A round is a number of microseconds with its mean and slowest, or says why it is not one.
    // TEST:bench_scenarios[an_attach_round_says_how_it_went]
    #[test]
    fn an_attach_round_says_how_it_went() {
        let ok = attach_sample(&good(), 8, false);
        assert_eq!(ok.value, Some(80_000));
        assert_eq!(ok.outcome, Outcome::Ok);
        assert_eq!(ok.extra["panes"], json!(8));
        assert_eq!(ok.extra["mean_us"], json!(10_000));
        assert_eq!(ok.extra["slowest_us"], json!(20_000));
        assert!(!ok.extra.contains_key("attach_conflicts"));
        // A conflict is written, so that a reader sees the attach was not immediate.
        let mut conflicted = good();
        conflicted.conflicts = 3;
        conflicted.conflict_wait = Duration::from_millis(4);
        let sample = attach_sample(&conflicted, 8, true);
        assert!(sample.warmup);
        assert_eq!(sample.extra["attach_conflicts"], json!(3));
        // A terminal that showed nothing makes the round a lower bound, and an ended one has no value.
        let mut slow = good();
        slow.unfinished = 1;
        let sample = attach_sample(&slow, 8, false);
        assert_eq!(sample.outcome, Outcome::Timeout);
        assert_eq!(
            sample.value,
            Some(micros(Duration::from_millis(80) + SAMPLE_TIMEOUT))
        );
        let mut gone = good();
        gone.ended = 2;
        let sample = attach_sample(&gone, 8, false);
        assert_eq!(sample.outcome, Outcome::Ended);
        assert_eq!(sample.value, None);
        assert_eq!(sample.loss.ended_early, 2);
        let open = open_sample(4, Duration::from_secs(2));
        assert_eq!(open.value, Some(2_000_000));
        assert_eq!(open.extra["per_pane_us"], json!(500_000));
    }

    /// What the others did is counted, and the series stops when one of them did not finish.
    // TEST:bench_scenarios[a_busy_sample_counts_what_the_others_did]
    #[test]
    fn a_busy_sample_counts_what_the_others_did() {
        let records = flood_records(BUSY_BYTES) as u64;
        let done = |ms: u64| Drained {
            seen: records,
            breaks: 0,
            bytes: BUSY_BYTES as u64,
            done: Some(Duration::from_millis(ms)),
            ended: false,
        };
        let mut sample = Sample::measured(500, false);
        assert!(!note_busy(&mut sample, 3, 2, &[done(100), done(200)]));
        assert_eq!(sample.extra["others"], json!(2));
        assert_eq!(sample.extra["others_finished"], json!(2));
        assert_eq!(sample.extra["records_generated"], json!(2 * records));
        assert_eq!(sample.extra["records_seen"], json!(2 * records));
        assert_eq!(sample.extra["busy_us"], json!(200_000));
        assert_eq!(
            sample.extra["bytes_per_s"],
            json!(2 * BUSY_BYTES as u64 * 5)
        );
        // One that never finished stops the series and leaves out the rate, which would be the rate of a part.
        let mut stuck = Sample::measured(500, false);
        let mut late = done(100);
        late.done = None;
        late.seen = 10;
        assert!(note_busy(&mut stuck, 3, 2, &[done(100), late]));
        assert_eq!(stuck.extra["others_finished"], json!(1));
        assert_eq!(stuck.extra["records_seen"], json!(records + 10));
        assert!(!stuck.extra.contains_key("bytes_per_s"));
    }

    /// A memory sample is the steady reading with the steps before and after it, and no number goes negative.
    // TEST:bench_scenarios[a_memory_sample_has_its_steps_and_the_cost_per_terminal]
    #[test]
    fn a_memory_sample_has_its_steps_and_the_cost_per_terminal() {
        let at = |client: u64, server: Option<u64>| Reading { client, server };
        let readings = Readings {
            before: at(100, Some(1_000)),
            opened: at(120, Some(1_800)),
            attached: at(200, Some(1_700)),
            busy: Some(at(260, Some(2_500))),
        };
        let client = memory_sample(4, &readings, |r| Some(r.client)).unwrap();
        assert_eq!(client.value, Some(200));
        assert_eq!(client.extra["before_open"], json!(100));
        assert_eq!(client.extra["after_open"], json!(120));
        assert_eq!(client.extra["after_busy"], json!(260));
        assert_eq!(client.extra["per_pane_open"], json!(5));
        assert_eq!(client.extra["per_pane_attach"], json!(20));
        // The server's reading fell between the steps: that is a step of nothing.
        let server = memory_sample(4, &readings, |r| r.server).unwrap();
        assert_eq!(server.value, Some(1_700));
        assert_eq!(server.extra["per_pane_open"], json!(200));
        assert_eq!(server.extra["per_pane_attach"], json!(0));
        // A run with no list of the backend's processes has no server side, and no busy step is no `after_busy`.
        let none = Readings {
            before: at(1, None),
            opened: at(1, None),
            attached: at(1, None),
            busy: None,
        };
        assert!(memory_sample(2, &none, |r| r.server).is_none());
        let client = memory_sample(2, &none, |r| Some(r.client)).unwrap();
        assert!(!client.extra.contains_key("after_busy"));
    }
}

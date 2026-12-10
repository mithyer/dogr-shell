//! The `flood` scenario (design section 12.2, D45): how much of a burst of output reaches the caller, and how fast.
//!
//! The probe runs in `burst` mode: it prints nothing until a request names a size, and then prints that many bytes of
//! numbered 64-byte records and a line that says how many records there were (`dgr-probe/1 FLOOD-END <count>`). The
//! scenario attaches first and starts the flood afterwards, so what is measured is live output, not the restore of
//! history. Every record carries its number, so what arrived can be told from what was generated: a record that never
//! came shows as a break in the numbers, and a backend that replaces a burst with a fresh paint of the screen shows as
//! far fewer records than were printed. Counting delivered records says nothing about the screen the records made.
//!
//! | Case | Flood | Credit | The caller |
//! |---|---|---|---|
//! | `fast_1mib` | 1 MiB | the benchmark's usual extra 32 MiB | reads at once |
//! | `fast_16mib` | 16 MiB | the same | reads at once; above the size at which herdr-core may paint afresh instead (design section 6) |
//! | `stalled_16mib` | 16 MiB | none beyond the backend's own window | reads nothing for 2 s after asking, then reads on |
//! | `stalled_16mib_credit` | 16 MiB | the benchmark's usual extra 32 MiB | the same stall: what the desktop's profile gives a caller that falls behind |
//!
//! Each case has its own series (the metric is the case's name; the unit is microseconds). A sample is the time from
//! just before the request to the moment the item that holds the end line was taken from the stream, so the stalled
//! case includes its 2 s of waiting. It is a fresh terminal each time: a flood of this size fills a scrollback, and a
//! second flood in the same terminal would meet the first one's leftovers.
//!
//! | Outcome | Meaning | Value |
//! |---|---|---|
//! | `ok` | the end line arrived (also when records were missing: the counts say how many) | the time |
//! | `timeout` | no end line within the limit | the time waited (a lower bound) |
//! | `refused:<word>` | the library refused the request | none |
//! | `ended` | the attachment ended before the end line | none |
//!
//! `loss.sent` is the number of records the flood had and `loss.received` the number of distinct records counted at
//! the boundary, so a summary that adds them up says at once whether anything was lost. The rest is in `extra`:
//! `records_generated`, `records_seen`, `breaks`, `bytes_generated`, `bytes_delivered`, `items` (the stream items
//! that carried output), `stall_ms`, `end_reported` (what the probe's end line said, when it arrived) and, when the
//! caller did not stall, `bytes_per_s`. The shape of a loss is in `first_record`, `last_record`, `first_break` and
//! `last_break` (the record before a jump and the record after it).
//!
//! The counting is done by the benchmark, in the loop that takes items from the stream, and takes a little of the
//! time it measures: about 7 ms for 16 MiB in a release build (measured 2026-12-10, whatever the size of the items),
//! which is under 10% of the fastest case. A counter in a real client costs something too, but not necessarily this
//! much; compare the backends with each other, not with a number of another program.

use std::time::{Duration, Instant};

use serde_json::json;

use dogr_shell::{Error, ErrorKind, Input, InputError, StreamItem};

use super::harness::{Attached, Case, EXTRA_CREDIT, End, Flow, pump, settle};
use super::input_integrity::refusal_word;
use super::record::{Outcome, Sample, Series};
use super::scenarios::{Plan, micros};
use crate::live::Live;
use crate::probe::{FLOOD_RECORD, FloodCounter, flood_records};

/// The scenario's name in records.
pub const NAME: &str = "flood";

/// The longest a sample waits for the end line, counted from the end of the stall.
pub const LIMIT: Duration = Duration::from_secs(30);

/// How much credit a case gives on top of the backend's own window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Credit {
    /// What the desktop and the other scenarios use: a burst waits in the client's queue.
    Desktop,
    /// None: only the backend's own flow control stands between the program and a caller that does not read.
    Backend,
}

impl Credit {
    /// The bytes of extra credit to ask for.
    pub fn extra(self) -> usize {
        match self {
            Credit::Desktop => EXTRA_CREDIT,
            Credit::Backend => 0,
        }
    }
}

/// One case of the scenario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    /// The case's name, which is its metric.
    pub name: &'static str,
    /// The size of the flood in bytes.
    pub bytes: usize,
    /// The credit the attachment asks for.
    pub credit: Credit,
    /// How long the caller reads nothing after asking for the flood.
    pub stall: Duration,
}

/// The cases, in the order they run.
// TEST:bench_scenarios[the_flood_cases_are_what_the_design_says]
pub fn specs() -> Vec<Spec> {
    vec![
        Spec {
            name: "fast_1mib",
            bytes: 1 << 20,
            credit: Credit::Desktop,
            stall: Duration::ZERO,
        },
        Spec {
            name: "fast_16mib",
            bytes: 16 << 20,
            credit: Credit::Desktop,
            stall: Duration::ZERO,
        },
        Spec {
            name: "stalled_16mib",
            bytes: 16 << 20,
            credit: Credit::Backend,
            stall: Duration::from_secs(2),
        },
        Spec {
            name: "stalled_16mib_credit",
            bytes: 16 << 20,
            credit: Credit::Desktop,
            stall: Duration::from_secs(2),
        },
    ]
}

/// How a wait for the end line ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// The end line was read after this long.
    Seen(Duration),
    /// The limit passed after this long.
    TimedOut(Duration),
    /// The attachment ended after this long.
    Ended(Duration),
}

/// What the boundary counted during one sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    /// Bytes of output delivered.
    pub delivered: u64,
    /// Stream items that carried output.
    pub items: u64,
    /// Distinct records seen.
    pub seen: u64,
    /// Records that did not follow their predecessor.
    pub breaks: u64,
    /// What the end line said, when it arrived whole.
    pub end: Option<u64>,
    /// The number of the first record seen.
    pub first: Option<u64>,
    /// The number of the last record seen.
    pub last: Option<u64>,
    /// The first break, as the record before it and the record after it.
    pub first_break: Option<(u64, u64)>,
    /// The latest break, in the same form.
    pub last_break: Option<(u64, u64)>,
}

/// Turns the end of one wait into a sample.
///
/// * `spec` - the case.
/// * `ending` - how the wait ended.
/// * `counts` - what was counted.
/// * `warmup` - whether it is a warm-up sample.
// TEST:bench_scenarios[a_flood_sample_says_what_arrived]
pub fn sample_of(spec: &Spec, ending: Ending, counts: &Counts, warmup: bool) -> Sample {
    let records = flood_records(spec.bytes);
    let mut sample = match ending {
        Ending::Seen(elapsed) => Sample::measured(micros(elapsed), warmup),
        Ending::TimedOut(waited) => Sample::failed(Some(micros(waited)), Outcome::Timeout, warmup),
        Ending::Ended(_) => Sample::failed(None, Outcome::Ended, warmup),
    };
    sample.loss.sent = u32::try_from(records).unwrap_or(u32::MAX);
    sample.loss.received = u32::try_from(counts.seen).unwrap_or(u32::MAX);
    sample.loss.ended_early = u32::from(matches!(ending, Ending::Ended(_)));
    let extra = &mut sample.extra;
    extra.insert("records_generated".into(), json!(records));
    extra.insert("records_seen".into(), json!(counts.seen));
    extra.insert("breaks".into(), json!(counts.breaks));
    extra.insert(
        "bytes_generated".into(),
        json!(records * (FLOOD_RECORD + 2)),
    );
    extra.insert("bytes_delivered".into(), json!(counts.delivered));
    extra.insert("items".into(), json!(counts.items));
    extra.insert("stall_ms".into(), json!(spec.stall.as_millis() as u64));
    if let Some(end) = counts.end {
        extra.insert("end_reported".into(), json!(end));
    }
    // Where the records that did come start and stop, and where the numbers jump: the shape of a loss, so that a
    // run that lost 75% in one piece is told from one that lost a few records here and there.
    if let (Some(first), Some(last)) = (counts.first, counts.last) {
        extra.insert("first_record".into(), json!(first));
        extra.insert("last_record".into(), json!(last));
    }
    if let Some((before, after)) = counts.first_break {
        extra.insert("first_break".into(), json!([before, after]));
    }
    if let Some((before, after)) = counts.last_break {
        extra.insert("last_break".into(), json!([before, after]));
    }
    // A rate over a wait that includes a stall would only measure the stall.
    if let Ending::Seen(elapsed) = ending
        && spec.stall.is_zero()
    {
        let rate = counts.delivered as u128 * 1_000_000 / u128::from(micros(elapsed));
        extra.insert("bytes_per_s".into(), json!(rate as u64));
    }
    sample
}

/// Takes one sample of one case: a fresh terminal, a flood, and a count of what arrives.
///
/// * `live` - the connection.
/// * `plan` - the grid and the probe program.
/// * `spec` - the case.
/// * `warmup` - whether it is a warm-up sample.
/// * `limit` - the longest to wait for the end line.
///
/// Returns the sample, or the error of the step that could not be made (a terminal that would not start).
// TEST:live_bench[flood_runs_on_both_backends]
fn measure(
    live: &dyn Live,
    plan: &Plan,
    spec: &Spec,
    warmup: bool,
    limit: Duration,
) -> Result<Sample, Error> {
    // The case is declared before the attachment, so the attachment is dropped first and the terminal ends last.
    let case = Case::open_burst(live, plan.grid, &plan.probe_exe)?;
    let Attached {
        mut attachment,
        conflicts,
        ..
    } = case.attach_timed_with_credit(spec.credit.extra())?;
    // The first paint is over before the flood is asked for.
    if !settle(&mut attachment) {
        return Err(Error::new(
            ErrorKind::Closed,
            "the terminal ended before the flood was asked for",
        ));
    }
    let request = case.burst_request(spec.bytes as u64);
    let start = Instant::now();
    if let Err(error) = attachment.handle().send(Input::Bytes(request)) {
        // Nothing was sent, so there is no flood to wait for.
        let mut sample = match &error {
            InputError::Ended(_) => Sample::failed(None, Outcome::Ended, warmup),
            other => Sample::failed(None, Outcome::Refused(refusal_word(other).into()), warmup),
        };
        sample.loss.inputs_rejected = 1;
        sample.loss.ended_early = u32::from(matches!(error, InputError::Ended(_)));
        return Ok(sample);
    }
    // A caller that does not read: the stream is simply not looked at for a while.
    if !spec.stall.is_zero() {
        std::thread::sleep(spec.stall);
    }
    let mut counter = FloodCounter::default();
    let mut counts = Counts::default();
    let mut done_at = start;
    let pumped = pump(
        &mut attachment,
        start + spec.stall + limit,
        |item, at| match item {
            StreamItem::Output(bytes) => {
                counts.delivered += bytes.len() as u64;
                counts.items += 1;
                counter.feed(bytes);
                done_at = at;
                if counter.count().end.is_some() {
                    Flow::Stop
                } else {
                    Flow::Continue
                }
            }
            _ => Flow::Continue,
        },
    );
    let seen = counter.count();
    counts.seen = seen.seen;
    counts.breaks = seen.breaks;
    counts.end = seen.end;
    counts.first = seen.first;
    counts.last = seen.last;
    counts.first_break = seen.first_break;
    counts.last_break = seen.last_break;
    let ending = match pumped.end {
        End::Stopped => Ending::Seen(done_at - start),
        End::Timeout => Ending::TimedOut(start.elapsed()),
        End::Ended(_) => Ending::Ended(start.elapsed()),
    };
    attachment.handle().detach();
    let mut sample = sample_of(spec, ending, &counts, warmup);
    sample.loss.input_failed = pumped.input_failed;
    conflicts.note(&mut sample);
    Ok(sample)
}

/// Runs the scenario: every case, `plan.warmup + plan.samples` times, each time in a fresh terminal.
///
/// Whatever was measured stays in `series` when a step fails half way.
///
/// * `live` - the connection.
/// * `plan` - how many samples, the size of the terminal and the probe program.
/// * `limit` - the longest a sample waits for the end line.
/// * `series` - where the finished series go, one per case.
///
/// Returns `Ok` when every case ran (also with censored and ended samples), or the error of the step that could not
/// be made.
// TEST:live_bench[flood_runs_on_both_backends]
pub fn run(
    live: &dyn Live,
    plan: &Plan,
    limit: Duration,
    series: &mut Vec<Series>,
) -> Result<(), Error> {
    for spec in specs() {
        let mut result = Series::new(NAME, spec.name, "us", 0);
        let mut outcome = Ok(());
        for index in 0..plan.warmup + plan.samples {
            match measure(live, plan, &spec, index < plan.warmup, limit) {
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cases are the ones the design lists, and only the stalled one stalls and goes without extra credit.
    // TEST:bench_scenarios[the_flood_cases_are_what_the_design_says]
    #[test]
    fn the_flood_cases_are_what_the_design_says() {
        let all = specs();
        let names: Vec<_> = all.iter().map(|s| s.name).collect();
        assert_eq!(
            names,
            [
                "fast_1mib",
                "fast_16mib",
                "stalled_16mib",
                "stalled_16mib_credit"
            ]
        );
        assert!(all.iter().all(|s| s.bytes % (FLOOD_RECORD + 2) == 0));
        assert_eq!(all[1].bytes, 16 << 20);
        assert_eq!(flood_records(all[1].bytes), 262_144);
        // Two cases stall, with and without the extra credit, so the one change that matters is the credit.
        let stalled: Vec<_> = all.iter().filter(|s| !s.stall.is_zero()).collect();
        assert_eq!(stalled.len(), 2);
        assert_eq!(stalled[0].credit, Credit::Backend);
        assert_eq!(stalled[0].credit.extra(), 0);
        assert_eq!(stalled[1].credit, Credit::Desktop);
        assert_eq!(
            (stalled[0].bytes, stalled[0].stall),
            (stalled[1].bytes, stalled[1].stall)
        );
        assert_eq!(all[0].credit.extra(), EXTRA_CREDIT);
    }

    /// A sample carries the counts of what arrived whatever its outcome is, adds up loss as records, and gives a rate
    /// only when the caller did not stall.
    // TEST:bench_scenarios[a_flood_sample_says_what_arrived]
    #[test]
    fn a_flood_sample_says_what_arrived() {
        let fast = &specs()[0];
        let whole = Counts {
            delivered: 1 << 20,
            items: 40,
            seen: 16_384,
            breaks: 0,
            end: Some(16_384),
            first: Some(0),
            last: Some(16_383),
            first_break: None,
            last_break: None,
        };
        let ok = sample_of(fast, Ending::Seen(Duration::from_millis(10)), &whole, false);
        assert_eq!(ok.outcome, Outcome::Ok);
        assert_eq!(ok.value, Some(10_000));
        assert_eq!(ok.loss.sent, 16_384);
        assert_eq!(ok.loss.received, 16_384);
        assert_eq!(ok.extra["bytes_per_s"], json!((1u64 << 20) * 100));
        assert_eq!(ok.extra["end_reported"], json!(16_384));
        assert_eq!(ok.extra["bytes_generated"], json!(1u64 << 20));
        // Records that never came are written, and the sample stays `ok`: the end line did arrive.
        let short = Counts {
            seen: 30,
            breaks: 1,
            first_break: Some((9, 16_000)),
            last_break: Some((9, 16_000)),
            ..whole
        };
        let lossy = sample_of(fast, Ending::Seen(Duration::from_millis(2)), &short, false);
        assert_eq!(lossy.outcome, Outcome::Ok);
        assert_eq!((lossy.loss.sent, lossy.loss.received), (16_384, 30));
        assert_eq!(lossy.extra["breaks"], json!(1));
        assert_eq!(lossy.extra["first_break"], json!([9, 16_000]));
        assert_eq!(lossy.extra["last_record"], json!(16_383));
        // A burst without a break writes no break.
        assert!(!ok.extra.contains_key("first_break"));
        // A wait that ran out is a lower bound, an ended one has no value, and neither has a rate.
        let timeout = sample_of(fast, Ending::TimedOut(LIMIT), &short, true);
        assert_eq!(timeout.outcome, Outcome::Timeout);
        assert_eq!(timeout.value, Some(30_000_000));
        assert!(timeout.warmup && !timeout.extra.contains_key("bytes_per_s"));
        let ended = sample_of(fast, Ending::Ended(Duration::from_secs(1)), &short, false);
        assert_eq!(ended.outcome, Outcome::Ended);
        assert_eq!(ended.value, None);
        assert_eq!(ended.loss.ended_early, 1);
        assert!(!ended.extra.contains_key("end_reported") || short.end.is_some());
        // The stalled case waits on purpose, so its time is not turned into a rate.
        let stalled = &specs()[2];
        let late = sample_of(stalled, Ending::Seen(Duration::from_secs(3)), &whole, false);
        assert!(!late.extra.contains_key("bytes_per_s"));
        assert_eq!(late.extra["stall_ms"], json!(2000));
    }
}

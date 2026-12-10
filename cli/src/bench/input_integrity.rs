//! The `input_integrity` scenario (design section 12.2, D44): does what a client sends reach the program unchanged?
//!
//! The probe runs in `bytes` mode and reports every read of its input as hex (`dgr-probe/1 B <total> <hex>`). Each
//! case sends one fixed byte sequence the way a client would (one or more input calls) and compares what the probe
//! read with what was sent. A backend may refuse an input at the library (Rex types UTF-8 text only), may change it
//! (a control byte, a paste), or may lose or add bytes; each of those is a different outcome in the record.
//!
//! | Case | What is sent | What it checks |
//! |---|---|---|
//! | `ascii` | printable ASCII, one call | the plain path |
//! | `utf8` | accented letters, a check mark, CJK and an emoji, one call | multi-byte text |
//! | `split_utf8` | a character cut between two calls | a backend that needs whole characters per call |
//! | `controls` | arrow, tab, delete, NUL, CR, LF, F1, Ctrl-C, Ctrl-Z, Ctrl-D | control bytes reach the program as bytes |
//! | `mouse_x10` | two X10 mouse reports with coordinates above 127 | bytes that are not UTF-8 in a real protocol |
//! | `high_bytes` | the bytes 128 to 255 | arbitrary binary input (`Capability::BinaryInput`) |
//! | `large_ascii` | 32 KiB of printable ASCII, one call | a large input in order and complete |
//! | `paste_line` | one line of text through `Input::Paste` | the paste path, which the backend may wrap |
//!
//! Each case has its own series (the metric is the case's name; the unit is microseconds). A sample is the time from
//! just before the first call to the report that completes the bytes, so the number says what delivery costs and the
//! outcome says whether it was right:
//!
//! | Outcome | Meaning | Value |
//! |---|---|---|
//! | `ok` | every byte arrived, in order, and nothing more followed within 100 ms | the time |
//! | `refused:unsupported` or `refused:full` | the library refused a call (nothing was sent) | none |
//! | `refused:input_failed` | the backend reported an accepted call as failed | none |
//! | `timeout` | what arrived was right but did not complete in 3 s | the time waited (a lower bound) |
//! | `wrong:altered` | a byte differs from the one sent (`extra.first_diff` says where) | none |
//! | `wrong:extra` | everything arrived and more bytes followed (`extra.extra_bytes`) | none |
//! | `missing:unreadable_report` | the probe's own reports were damaged on the way back, so nothing can be said | none |
//! | `ended` | the attachment ended | none |
//!
//! `loss.sent` counts the input calls the library accepted and `loss.received` the calls whose bytes all arrived
//! intact (a call counts when every byte up to its end is right). `extra.bytes_sent` and `extra.bytes_received` are
//! byte counts.
//!
//! A case keeps one terminal and one attachment for all its samples (the probe's running total says where each sample
//! starts); the terminal is replaced after any sample that did not end `ok`, because bytes may still be on the way, and
//! each case starts in a terminal of its own.

use std::time::{Duration, Instant};

use serde_json::json;

use dogr_shell::{Attachment, Error, ErrorKind, Input, InputError, StreamItem};

use super::harness::{Case, End, Flow, pump, settle};
use super::record::{Loss, Outcome, Sample, Series};
use super::scenarios::{Plan, micros};
use crate::live::Live;
use crate::probe::{ByteReports, Verdict, judge};

/// The scenario's name in records.
pub const NAME: &str = "input_integrity";

/// The longest a sample waits for the probe to report all the bytes it was sent.
pub const LIMIT: Duration = Duration::from_secs(3);

/// How long a sample whose bytes all arrived keeps listening for bytes that should not be there.
const GRACE: Duration = Duration::from_millis(100);

/// One call a client makes to send input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// `Input::Bytes`: what a keyboard or a mouse would send.
    Bytes(Vec<u8>),
    /// `Input::Paste` with no bracketed-paste hint: the backend decides whether to wrap the text.
    Paste(String),
}

impl Piece {
    /// The bytes the program should read from this call.
    fn expected(&self) -> &[u8] {
        match self {
            Piece::Bytes(bytes) => bytes,
            Piece::Paste(text) => text.as_bytes(),
        }
    }

    /// The library input for this call.
    fn input(&self) -> Input {
        match self {
            Piece::Bytes(bytes) => Input::Bytes(bytes.clone()),
            Piece::Paste(text) => Input::Paste {
                text: text.clone(),
                bracketed_hint: false,
            },
        }
    }
}

/// One case: a name and the calls that send its bytes, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    /// The case's name, which is also its metric.
    pub name: &'static str,
    /// The calls, sent one right after the other.
    pub pieces: Vec<Piece>,
}

impl Spec {
    /// A case with one call.
    fn one(name: &'static str, piece: Piece) -> Spec {
        Spec {
            name,
            pieces: vec![piece],
        }
    }

    /// Every byte the program should read, in order.
    pub fn expected(&self) -> Vec<u8> {
        self.pieces
            .iter()
            .flat_map(|piece| piece.expected().iter().copied())
            .collect()
    }

    /// Where each call ends in [`expected`](Spec::expected), as byte offsets.
    pub fn ends(&self) -> Vec<usize> {
        let mut at = 0;
        self.pieces
            .iter()
            .map(|piece| {
                at += piece.expected().len();
                at
            })
            .collect()
    }
}

/// Printable ASCII with no space in it, in an order that makes a swapped, repeated or dropped stretch show.
///
/// * `len` - how many bytes.
fn printable(len: usize) -> Vec<u8> {
    (0..len)
        .map(|n| b'!' + ((n * 31 + n / 94) % 94) as u8)
        .collect()
}

/// The cases, in the order they run.
// TEST:bench_scenarios[the_cases_are_what_the_design_says]
pub fn specs() -> Vec<Spec> {
    vec![
        Spec::one(
            "ascii",
            Piece::Bytes(
                b"The quick brown fox 0123456789 !\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~".to_vec(),
            ),
        ),
        Spec::one(
            "utf8",
            Piece::Bytes(
                "h\u{e9}llo w\u{f6}rld \u{2713} \u{65e5}\u{672c}\u{8a9e} \u{1f415} \u{f1}"
                    .as_bytes()
                    .to_vec(),
            ),
        ),
        Spec {
            name: "split_utf8",
            // The first call ends in the middle of a two-byte character.
            pieces: vec![
                Piece::Bytes(b"caf\xc3".to_vec()),
                Piece::Bytes(b"\xa9 au lait".to_vec()),
            ],
        },
        Spec::one(
            "controls",
            Piece::Bytes(b"\x1b[A\t\x7f\x00\r\n\x1bOP\x03\x1a\x04".to_vec()),
        ),
        Spec::one(
            "mouse_x10",
            Piece::Bytes(b"\x1b[M \xa1\xa1\x1b[M!\xe8\xfc".to_vec()),
        ),
        Spec::one("high_bytes", Piece::Bytes((0x80..=0xff).collect())),
        Spec::one("large_ascii", Piece::Bytes(printable(32 * 1024))),
        Spec::one(
            "paste_line",
            Piece::Paste("pasted line 0123456789 - the quick brown fox".to_owned()),
        ),
    ]
}

/// How waiting for one sample's bytes ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// The probe's reports gave a verdict that is not "still short".
    Judged {
        /// What the reports say.
        verdict: Verdict,
        /// From just before the first call to the report that gave the verdict.
        elapsed: Duration,
        /// How many bytes had been reported when it was given.
        got: usize,
    },
    /// The limit passed with everything received so far right.
    TimedOut {
        /// How many bytes had arrived.
        received: usize,
        /// How long the wait lasted: the limit.
        waited: Duration,
    },
    /// The backend said an accepted call failed.
    InputFailed,
    /// A report of the probe was damaged, so the bytes cannot be judged.
    Unreadable,
    /// The attachment ended.
    Ended,
}

/// What one piece of output did to the sample being observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Still short of the bytes that were sent.
    Waiting,
    /// A verdict (also "intact", which a later piece of output may still turn into "extra").
    Judged(Verdict),
    /// A report was damaged.
    Unreadable,
}

/// Takes in output and says where the sample stands.
///
/// * `expected` - every byte that was sent.
/// * `reports` - the reader of the probe's reports, for this sample.
/// * `output` - the next output of the terminal.
// TEST:bench_scenarios[a_sample_is_judged_from_the_reports]
fn step(expected: &[u8], reports: &mut ByteReports, output: &[u8]) -> Step {
    reports.feed(output);
    if reports.malformed() > 0 {
        return Step::Unreadable;
    }
    match judge(expected, reports.got()) {
        Verdict::Short { .. } => Step::Waiting,
        verdict => Step::Judged(verdict),
    }
}

/// The word that says why the library refused a call.
///
/// * `error` - the library's error.
// TEST:bench_scenarios[a_refusal_has_a_word]
pub(super) fn refusal_word(error: &InputError) -> &'static str {
    match error {
        InputError::Full => "full",
        InputError::Unsupported(_) => "unsupported",
        InputError::OutcomeUnknown => "outcome_unknown",
        // Not a refusal: the caller turns it into the `ended` outcome before asking for a word.
        InputError::Ended(_) => "ended",
        // A kind the library adds later: the sample is still refused, and the word says so.
        _ => "other",
    }
}

/// How many calls had all their bytes arrive intact.
///
/// * `ends` - where each call ends in the bytes that were sent.
/// * `intact` - how many bytes from the start are known to be right.
fn calls_intact(ends: &[usize], intact: usize) -> u32 {
    ends.iter().filter(|end| **end <= intact).count() as u32
}

/// Turns how a wait ended into the sample, and says whether the terminal can be used for the next sample.
///
/// * `spec` - the case.
/// * `ending` - how the wait ended.
/// * `accepted` - how many calls the library accepted (all of them, or the sample would have been a refusal).
/// * `input_failed` - how many `InputFailed` items arrived.
/// * `warmup` - whether it is a warm-up sample.
///
/// Returns the sample and whether the terminal stays (only after an `ok` sample, because bytes may still be coming
/// after any other).
// TEST:bench_scenarios[every_ending_is_one_outcome]
fn sample_of(
    spec: &Spec,
    ending: Ending,
    accepted: u32,
    input_failed: u32,
    warmup: bool,
) -> (Sample, bool) {
    let ends = spec.ends();
    let sent = ends.last().copied().unwrap_or(0);
    let mut sample = match ending {
        Ending::Judged {
            verdict: Verdict::Intact,
            elapsed,
            ..
        } => Sample::measured(micros(elapsed), warmup),
        Ending::Judged {
            verdict: Verdict::Altered { first_diff },
            ..
        } => {
            let mut sample = Sample::failed(None, Outcome::Wrong("altered".into()), warmup);
            sample.extra.insert("first_diff".into(), json!(first_diff));
            sample
        }
        Ending::Judged {
            verdict: Verdict::Extra { extra },
            ..
        } => {
            let mut sample = Sample::failed(None, Outcome::Wrong("extra".into()), warmup);
            sample.extra.insert("extra_bytes".into(), json!(extra));
            sample
        }
        // `Short` is "still waiting" and never ends a wait; if it did, the bytes are short, which is a timeout.
        Ending::Judged {
            verdict: Verdict::Short { .. },
            elapsed,
            ..
        } => Sample::failed(Some(micros(elapsed)), Outcome::Timeout, warmup),
        Ending::TimedOut { waited, .. } => {
            Sample::failed(Some(micros(waited)), Outcome::Timeout, warmup)
        }
        Ending::InputFailed => {
            Sample::failed(None, Outcome::Refused("input_failed".into()), warmup)
        }
        Ending::Unreadable => {
            Sample::failed(None, Outcome::Missing("unreadable_report".into()), warmup)
        }
        Ending::Ended => Sample::failed(None, Outcome::Ended, warmup),
    };
    let intact = match ending {
        Ending::Judged {
            verdict: Verdict::Altered { first_diff },
            ..
        } => first_diff,
        Ending::Judged {
            verdict: Verdict::Short { received },
            ..
        }
        | Ending::TimedOut { received, .. } => received,
        Ending::Judged { .. } => sent,
        _ => 0,
    };
    let got = match ending {
        Ending::Judged { got, .. } => got,
        Ending::TimedOut { received, .. } => received,
        _ => 0,
    };
    sample.loss = Loss {
        sent: accepted,
        received: calls_intact(&ends, intact),
        input_failed,
        ended_early: u32::from(ending == Ending::Ended),
        ..Loss::default()
    };
    sample.extra.insert("bytes_sent".into(), json!(sent));
    sample.extra.insert("bytes_received".into(), json!(got));
    let keep = sample.outcome == Outcome::Ok;
    (sample, keep)
}

/// A terminal with the probe in `bytes` mode and one attachment to it.
struct Rig<'a> {
    /// The attachment all samples of a case type into and read from. Declared first so that it is dropped before the
    /// terminal is ended.
    attachment: Attachment,
    /// The reader of the probe's reports.
    reports: ByteReports,
    /// The terminal with the probe in it; ends the terminal when dropped.
    _case: Case<'a>,
}

impl<'a> Rig<'a> {
    /// Starts a terminal with the probe in `bytes` mode and attaches to it.
    ///
    /// * `live` - the connection.
    /// * `plan` - the grid and the probe program.
    ///
    /// Returns the rig, or the error of the step that failed.
    fn open(live: &'a dyn Live, plan: &Plan) -> Result<Rig<'a>, Error> {
        let case = Case::open_bytes(live, plan.grid, &plan.probe_exe)?;
        let mut attachment = case.attach_timed()?.attachment;
        // The first paint (and the ready line in it) is over before the first byte is sent.
        if !settle(&mut attachment) {
            return Err(Error::new(
                ErrorKind::Closed,
                "the terminal ended before the first sample",
            ));
        }
        Ok(Rig {
            attachment,
            reports: ByteReports::default(),
            _case: case,
        })
    }

    /// Lets go of the attachment; the terminal ends when the rig is dropped.
    fn close(self) {
        self.attachment.handle().detach();
    }
}

/// Waits until the probe has reported all the bytes that were sent, or something shows they will not arrive right.
///
/// * `rig` - the terminal and its attachment.
/// * `expected` - every byte that was sent.
/// * `start` - the moment just before the first call.
/// * `limit` - the longest to wait.
///
/// Returns how the wait ended and how many `InputFailed` items arrived.
// TEST:live_bench[input_integrity_runs_on_both_backends]
fn observe(rig: &mut Rig<'_>, expected: &[u8], start: Instant, limit: Duration) -> (Ending, u32) {
    let Rig {
        attachment,
        reports,
        ..
    } = rig;
    let mut stepped = Step::Waiting;
    let mut done_at = start;
    let first = pump(attachment, start + limit, |item, at| match item {
        StreamItem::Output(bytes) => {
            stepped = step(expected, reports, bytes);
            done_at = at;
            if stepped == Step::Waiting {
                Flow::Continue
            } else {
                Flow::Stop
            }
        }
        // The backend gave up on an accepted call: the bytes will not come, so waiting longer helps nobody.
        StreamItem::InputFailed { .. } => Flow::Stop,
        _ => Flow::Continue,
    });
    let mut input_failed = first.input_failed;
    let ending = match stepped {
        Step::Unreadable => Ending::Unreadable,
        Step::Judged(Verdict::Intact) => {
            // All the bytes are here. Listen a little longer: a backend that adds bytes (a wrapped paste, a doubled
            // write) shows it only afterwards.
            let elapsed = done_at - start;
            let mut late = stepped;
            let grace = pump(attachment, done_at + GRACE, |item, _| match item {
                StreamItem::Output(bytes) => {
                    late = step(expected, reports, bytes);
                    if late == Step::Judged(Verdict::Intact) {
                        Flow::Continue
                    } else {
                        Flow::Stop
                    }
                }
                _ => Flow::Continue,
            });
            input_failed += grace.input_failed;
            match late {
                Step::Unreadable => Ending::Unreadable,
                Step::Judged(verdict) => Ending::Judged {
                    verdict,
                    elapsed,
                    got: reports.got().len(),
                },
                // The bytes only grow, so a sample that was whole cannot become short.
                Step::Waiting => Ending::Judged {
                    verdict: Verdict::Intact,
                    elapsed,
                    got: reports.got().len(),
                },
            }
        }
        Step::Judged(verdict) => Ending::Judged {
            verdict,
            elapsed: done_at - start,
            got: reports.got().len(),
        },
        Step::Waiting => match first.end {
            End::Ended(_) => Ending::Ended,
            _ if input_failed > 0 => Ending::InputFailed,
            _ => Ending::TimedOut {
                received: reports.got().len(),
                waited: limit,
            },
        },
    };
    (ending, input_failed)
}

/// Takes one sample of one case.
///
/// * `rig` - the terminal and its attachment.
/// * `spec` - the case.
/// * `warmup` - whether it is a warm-up sample.
/// * `limit` - the longest to wait for the bytes.
///
/// Returns the sample and whether the terminal can be used for the next one.
// TEST:live_bench[input_integrity_runs_on_both_backends]
fn measure(rig: &mut Rig<'_>, spec: &Spec, warmup: bool, limit: Duration) -> (Sample, bool) {
    // Everything that costs time and has nothing to do with delivery is done before the clock starts.
    let inputs: Vec<Input> = spec.pieces.iter().map(Piece::input).collect();
    let expected = spec.expected();
    rig.reports.clear();
    let start = Instant::now();
    let mut accepted = 0u32;
    for input in inputs {
        if let Err(error) = rig.attachment.handle().send(input) {
            // Nothing of the refused call was sent. When no call was accepted before it, nothing is on its way and
            // the terminal can go on; otherwise the accepted ones are still arriving and it cannot.
            let mut sample = match &error {
                InputError::Ended(_) => Sample::failed(None, Outcome::Ended, warmup),
                other => Sample::failed(None, Outcome::Refused(refusal_word(other).into()), warmup),
            };
            sample.loss.sent = accepted;
            sample.loss.inputs_rejected = 1;
            sample.loss.ended_early = u32::from(matches!(error, InputError::Ended(_)));
            let keep = accepted == 0 && !matches!(error, InputError::Ended(_));
            return (sample, keep);
        }
        accepted += 1;
    }
    let (ending, input_failed) = observe(rig, &expected, start, limit);
    sample_of(spec, ending, accepted, input_failed, warmup)
}

/// Runs the scenario: every case, `plan.warmup + plan.samples` times.
///
/// Whatever was measured stays in `series` when a step fails half way.
///
/// * `live` - the connection.
/// * `plan` - how many samples, the size of the terminal and the probe program.
/// * `limit` - the longest a sample waits for its bytes.
/// * `series` - where the finished series go, one per case.
///
/// Returns `Ok` when every case ran (also with refused, wrong and censored samples), or the error of the step that
/// could not be made (no terminal could be started, for one).
// TEST:live_bench[input_integrity_runs_on_both_backends]
pub fn run(
    live: &dyn Live,
    plan: &Plan,
    limit: Duration,
    series: &mut Vec<Series>,
) -> Result<(), Error> {
    for spec in specs() {
        let mut result = Series::new(NAME, spec.name, "us", 0);
        let mut rig: Option<Rig<'_>> = None;
        let mut outcome = Ok(());
        for index in 0..plan.warmup + plan.samples {
            let warmup = index < plan.warmup;
            if rig.is_none() {
                match Rig::open(live, plan) {
                    Ok(opened) => rig = Some(opened),
                    Err(error) => {
                        outcome = Err(error);
                        break;
                    }
                }
            }
            let Some(current) = rig.as_mut() else { break };
            let (sample, keep) = measure(current, &spec, warmup, limit);
            result.samples.push(sample);
            if !keep && let Some(old) = rig.take() {
                old.close();
            }
        }
        if let Some(old) = rig.take() {
            old.close();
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
    use crate::probe::bytes_line;

    /// The cases are the ones the design lists, each with bytes to send, and the calls add up to the bytes.
    // TEST:bench_scenarios[the_cases_are_what_the_design_says]
    #[test]
    fn the_cases_are_what_the_design_says() {
        let specs = specs();
        let names: Vec<&str> = specs.iter().map(|s| s.name).collect();
        assert_eq!(
            names,
            [
                "ascii",
                "utf8",
                "split_utf8",
                "controls",
                "mouse_x10",
                "high_bytes",
                "large_ascii",
                "paste_line"
            ]
        );
        for spec in &specs {
            assert!(!spec.expected().is_empty(), "{}", spec.name);
            assert_eq!(spec.ends().last(), Some(&spec.expected().len()));
        }
        // The split case cuts a character: its first call is not valid UTF-8 by itself, its whole is.
        let split = &specs[2];
        assert_eq!(split.pieces.len(), 2);
        assert!(std::str::from_utf8(split.pieces[0].expected()).is_err());
        assert!(std::str::from_utf8(&split.expected()).is_ok());
        assert_eq!(split.ends(), [4, 4 + 9]);
        // The binary cases are not text, the large one is 32 KiB in one call, the paste goes through the paste call.
        assert!(std::str::from_utf8(specs[4].pieces[0].expected()).is_err());
        assert_eq!(specs[5].expected().len(), 128);
        assert_eq!(specs[6].pieces.len(), 1);
        assert_eq!(specs[6].expected().len(), 32 * 1024);
        assert!(matches!(specs[7].pieces[0], Piece::Paste(_)));
        assert!(matches!(specs[7].pieces[0].input(), Input::Paste { .. }));
    }

    /// The large input is printable, has no space, and does not repeat in short cycles.
    // TEST:bench_scenarios[the_cases_are_what_the_design_says]
    #[test]
    fn the_large_input_shows_a_swapped_or_dropped_stretch() {
        let data = printable(32 * 1024);
        assert!(data.iter().all(|b| (b'!'..=b'~').contains(b)));
        // Neighbouring blocks of 94 bytes differ, so a dropped or repeated block cannot go unseen.
        assert_ne!(data[0..94], data[94..188]);
        assert_ne!(data[1000..1094], data[1094..1188]);
    }

    /// A refusal has a word of its own.
    // TEST:bench_scenarios[a_refusal_has_a_word]
    #[test]
    fn a_refusal_has_a_word() {
        assert_eq!(refusal_word(&InputError::Full), "full");
        assert_eq!(
            refusal_word(&InputError::Unsupported("x".into())),
            "unsupported"
        );
        assert_eq!(refusal_word(&InputError::OutcomeUnknown), "outcome_unknown");
    }

    /// Reports of what the probe read, cut into pieces of any size, lead to a verdict only when they say enough.
    // TEST:bench_scenarios[a_sample_is_judged_from_the_reports]
    #[test]
    fn a_sample_is_judged_from_the_reports() {
        let expected = b"hello world";
        let mut reports = ByteReports::default();
        // The probe read the input in two pieces.
        let first = bytes_line(5, b"hello");
        let second = bytes_line(11, b" world");
        assert_eq!(step(expected, &mut reports, b"\x1b[2J"), Step::Waiting);
        assert_eq!(
            step(expected, &mut reports, &first.as_bytes()[..10]),
            Step::Waiting
        );
        assert_eq!(
            step(expected, &mut reports, &first.as_bytes()[10..]),
            Step::Waiting
        );
        assert_eq!(
            step(expected, &mut reports, second.as_bytes()),
            Step::Judged(Verdict::Intact)
        );
        // More output that is not a report changes nothing; more bytes make it extra.
        assert_eq!(
            step(expected, &mut reports, b"dgr-probe/1 SIZE 80 24\r\n"),
            Step::Judged(Verdict::Intact)
        );
        assert_eq!(
            step(expected, &mut reports, bytes_line(12, b"!").as_bytes()),
            Step::Judged(Verdict::Extra { extra: 1 })
        );
        // A changed byte is seen at once, before the rest has arrived.
        let mut reports = ByteReports::default();
        assert_eq!(
            step(expected, &mut reports, bytes_line(3, b"hex").as_bytes()),
            Step::Judged(Verdict::Altered { first_diff: 2 })
        );
        // A damaged report cannot be judged.
        let mut reports = ByteReports::default();
        assert_eq!(
            step(expected, &mut reports, b"dgr-probe/1 B 5 zz\r\n"),
            Step::Unreadable
        );
    }

    /// The case with two calls, ending after both.
    fn two_calls() -> Spec {
        Spec {
            name: "two",
            pieces: vec![
                Piece::Bytes(b"abcd".to_vec()),
                Piece::Bytes(b"efgh".to_vec()),
            ],
        }
    }

    /// Every way a wait can end is exactly one outcome, with the loss counted in calls and the bytes in bytes.
    // TEST:bench_scenarios[every_ending_is_one_outcome]
    #[test]
    fn every_ending_is_one_outcome() {
        let spec = two_calls();
        let judged = |verdict, got| Ending::Judged {
            verdict,
            elapsed: Duration::from_micros(250),
            got,
        };
        let (ok, keep) = sample_of(&spec, judged(Verdict::Intact, 8), 2, 0, false);
        assert_eq!(
            (ok.outcome.clone(), ok.value, keep),
            (Outcome::Ok, Some(250), true)
        );
        assert_eq!((ok.loss.sent, ok.loss.received), (2, 2));
        assert_eq!(ok.extra["bytes_sent"], 8);
        assert_eq!(ok.extra["bytes_received"], 8);

        // A byte changed in the second call: the first call counts as received, the second does not.
        let (altered, keep) = sample_of(
            &spec,
            judged(Verdict::Altered { first_diff: 5 }, 8),
            2,
            0,
            false,
        );
        assert_eq!(altered.outcome, Outcome::Wrong("altered".into()));
        assert_eq!((altered.value, keep), (None, false));
        assert_eq!((altered.loss.sent, altered.loss.received), (2, 1));
        assert_eq!(altered.extra["first_diff"], 5);

        let (extra, keep) = sample_of(&spec, judged(Verdict::Extra { extra: 3 }, 11), 2, 0, false);
        assert_eq!(extra.outcome, Outcome::Wrong("extra".into()));
        assert_eq!((extra.loss.received, keep), (2, false));
        assert_eq!(extra.extra["extra_bytes"], 3);
        assert_eq!(extra.extra["bytes_received"], 11);

        // Short at the limit: censored at the limit, with the calls that arrived whole counted.
        let timed_out = Ending::TimedOut {
            received: 6,
            waited: LIMIT,
        };
        let (short, keep) = sample_of(&spec, timed_out, 2, 0, true);
        assert_eq!(short.outcome, Outcome::Timeout);
        assert_eq!(short.value, Some(LIMIT.as_micros() as u64));
        assert!(short.censored() && short.warmup && !keep);
        assert_eq!((short.loss.sent, short.loss.received), (2, 1));
        assert_eq!(short.extra["bytes_received"], 6);

        let (failed, _) = sample_of(&spec, Ending::InputFailed, 2, 1, false);
        assert_eq!(failed.outcome, Outcome::Refused("input_failed".into()));
        assert_eq!(failed.loss.input_failed, 1);
        let (unreadable, _) = sample_of(&spec, Ending::Unreadable, 2, 0, false);
        assert_eq!(
            unreadable.outcome,
            Outcome::Missing("unreadable_report".into())
        );
        let (ended, keep) = sample_of(&spec, Ending::Ended, 2, 0, false);
        assert_eq!(
            (ended.outcome.clone(), ended.loss.ended_early, keep),
            (Outcome::Ended, 1, false)
        );
    }
}

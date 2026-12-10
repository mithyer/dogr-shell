//! The `world_latency` scenario (design section 12.2, D43): how long a change of the arrangement takes to show in the
//! world that a steady watch delivers.
//!
//! Each round starts a terminal, waits for a world that shows it, ends it again and waits for a world that does not
//! show it any more. The watch is opened once and kept, so what is measured is the backend's own way of telling
//! (herdr-core events, Rex events), not the cost of opening a watch. No terminal is attached to, so this scenario needs
//! no probe program and no history.
//!
//! | Series | From | To |
//! |---|---|---|
//! | `start_call` | the call to start a terminal | the call returned |
//! | `create_visible` | the call to start a terminal | the first world that shows the terminal |
//! | `stop_call` | the call to end the terminal | the call returned |
//! | `close_visible` | the call to end the terminal | the first world that does not show it |
//!
//! A wait that outlasts its limit is written as censored at the time it waited, as in every scenario.
//!
//! The two `_visible` series cannot be smaller than their call: the wait starts when the call has returned. When the
//! backend tells of the change before it answers the call (herdr-core does), the world already shows it at that
//! moment and the series repeats the call's time. Every `_visible` sample therefore carries `extra.at_return`: `true`
//! when the world already showed the change when the call returned (the number is then the call's time, an upper
//! bound of the time to show), `false` when the wait had to wait (the number is the time to show).

use std::time::{Duration, Instant};

use serde_json::Value;

use dogr_shell::watch::{WatchState, WorldWatch};
use dogr_shell::{Error, ErrorKind, World};

use super::record::{Outcome, Sample, Series};
use super::scenarios::{Plan, micros};
use crate::live::{self, Live, Terminal};

/// The scenario's name in records.
pub const NAME: &str = "world_latency";

/// How a wait for a world ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waited {
    /// A world of the wanted kind arrived after this long.
    Found(Duration),
    /// The limit passed after this long, with no such world.
    TimedOut(Duration),
    /// The watch ended after this long.
    Ended(Duration),
}

/// The backend's own text of a terminal's id, which is what a world's pane carries as its native id.
///
/// * `terminal` - a terminal a connection started.
///
/// Returns the text, or an `Unsupported` error for a kind of terminal this tool does not know.
// TEST:bench_scenarios[a_terminal_is_found_in_a_world_by_its_native_id]
pub fn native_of(terminal: &Terminal) -> Result<&str, Error> {
    match terminal {
        Terminal::Herdr(pane) => Ok(pane.0.native.as_str()),
        Terminal::Rex { block, .. } => Ok(block.as_str()),
        _ => Err(Error::new(
            ErrorKind::Unsupported,
            "world_latency does not know this kind of terminal",
        )),
    }
}

/// Whether a world shows a pane, placed in a tab or not.
///
/// * `world` - the world.
/// * `native` - the pane's native id.
// TEST:bench_scenarios[a_terminal_is_found_in_a_world_by_its_native_id]
pub fn shows(world: &World, native: &str) -> bool {
    world.panes().any(|pane| pane.id.0.native == native)
}

/// Waits for a world that shows (or does not show) a pane.
///
/// A world that is not newer than the last one looked at is never looked at again, so the answer always comes from a
/// world that arrived after the call being timed.
///
/// * `watch` - the steady watch.
/// * `seen` - `(epoch, seq)` of the newest world looked at; updated with every world looked at.
/// * `native` - the pane's native id.
/// * `present` - whether the wanted world shows the pane (`true`) or not (`false`).
/// * `since` - the moment the timed call started.
/// * `limit` - the longest wait, counted from `since`.
// TEST:bench_scenarios[a_change_is_measured_until_the_world_shows_it]
fn wait_for_world(
    watch: &dyn WorldWatch,
    seen: &mut Option<(u64, u64)>,
    native: &str,
    present: bool,
    since: Instant,
    limit: Duration,
) -> Waited {
    loop {
        let waited = since.elapsed();
        if waited >= limit {
            return Waited::TimedOut(waited);
        }
        match watch.wait_newer(*seen, limit - waited) {
            Some(world) => {
                *seen = Some((world.epoch, world.seq));
                if shows(&world, native) == present {
                    return Waited::Found(since.elapsed());
                }
            }
            None => {
                // Nothing newer: either the limit passed or the watch is over. A watch that is still live goes
                // round again, and the check at the top says whether the limit has passed.
                if matches!(watch.state(), WatchState::Ended(_)) {
                    return Waited::Ended(since.elapsed());
                }
            }
        }
    }
}

/// The sample a wait gives.
///
/// * `waited` - how the wait ended.
/// * `warmup` - whether it is a warm-up sample.
/// * `at_return` - whether the world already showed the change when the call returned.
fn sample_of(waited: Waited, warmup: bool, at_return: bool) -> Sample {
    let mut sample = match waited {
        Waited::Found(at) => Sample::measured(micros(at), warmup),
        Waited::TimedOut(at) => Sample::failed(Some(micros(at)), Outcome::Timeout, warmup),
        Waited::Ended(_) => Sample::failed(None, Outcome::Ended, warmup),
    };
    sample
        .extra
        .insert("at_return".to_owned(), Value::Bool(at_return));
    sample
}

/// Runs the scenario: `plan.warmup + plan.samples` rounds of starting a terminal and ending it again.
///
/// Whatever was measured stays in `series` when a call fails half way; a terminal that was started is ended before
/// the function returns, also after a timeout.
///
/// * `live` - the connection.
/// * `plan` - how many rounds, and the size of the terminal.
/// * `limit` - the longest a world may take to show a change before the sample is censored.
/// * `series` - where the four series go.
///
/// Returns `Ok` when every round ran (also with censored samples), or the error of a call that failed.
// TEST:bench_scenarios[a_change_is_measured_until_the_world_shows_it, a_world_that_never_shows_a_terminal_is_censored]
// TEST:live_bench[world_latency_runs_on_both_backends]
pub fn run(
    live: &dyn Live,
    plan: &Plan,
    limit: Duration,
    series: &mut Vec<Series>,
) -> Result<(), Error> {
    let watch = live.watch(1)?;
    // The first world is the starting point: a pane that is already there is not what is being measured.
    let first = watch
        .wait_newer(None, live::STEP)
        .ok_or_else(|| match watch.state() {
            WatchState::Ended(error) => error,
            WatchState::Live => Error::new(ErrorKind::Timeout, "no world arrived in time"),
        })?;
    let mut seen = Some((first.epoch, first.seq));
    let mut start_call = Series::new(NAME, "start_call", "us", 0);
    let mut create_visible = Series::new(NAME, "create_visible", "us", 0);
    let mut stop_call = Series::new(NAME, "stop_call", "us", 0);
    let mut close_visible = Series::new(NAME, "close_visible", "us", 0);
    let result: Result<(), Error> = (|| {
        for round in 0..plan.warmup + plan.samples {
            let warmup = round < plan.warmup;
            // The start.
            let began = Instant::now();
            let terminal = live::start_shell(live, plan.grid)?;
            start_call
                .samples
                .push(Sample::measured(micros(began.elapsed()), warmup));
            let native = native_of(&terminal)?.to_owned();
            // Looked at before the wait, so the sample can say whether the world was ahead of the call's answer.
            let early = shows(&watch.world(), &native);
            let created = wait_for_world(&*watch, &mut seen, &native, true, began, limit);
            create_visible
                .samples
                .push(sample_of(created, warmup, early));
            // The end: also after a timeout, so that no terminal is left behind.
            let began = Instant::now();
            let stopped = live.stop(&terminal, live::call());
            stop_call
                .samples
                .push(Sample::measured(micros(began.elapsed()), warmup));
            stopped?;
            let early = !shows(&watch.world(), &native);
            let closed = match created {
                Waited::Found(_) => {
                    wait_for_world(&*watch, &mut seen, &native, false, began, limit)
                }
                // A terminal that never showed cannot be seen to go; the sample says so and is not waited for.
                _ => {
                    close_visible.samples.push(Sample::failed(
                        None,
                        Outcome::Missing("the terminal was never shown".to_owned()),
                        warmup,
                    ));
                    if matches!(created, Waited::Ended(_)) {
                        return Ok(());
                    }
                    continue;
                }
            };
            close_visible.samples.push(sample_of(closed, warmup, early));
            if matches!(closed, Waited::Ended(_)) {
                return Ok(());
            }
        }
        Ok(())
    })();
    series.extend([start_call, create_visible, stop_call, close_visible]);
    result
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread;

    use dogr_shell::fixture::samples;
    use dogr_shell::live::{Route, StartOptions};
    use dogr_shell::{
        ActivityState, AttachOptions, Attachment, BackendKind, CallOptions, PaneId, Size,
    };

    use super::super::scenarios::Scenario;
    use super::*;

    /// What a fake connection does with the terminals it is asked to start and end.
    #[derive(Clone, Copy)]
    struct Behavior {
        /// How long after the call a started terminal shows in the world; `None` never shows.
        shows_after: Option<Duration>,
        /// How long after the call an ended terminal leaves the world; `None` never leaves.
        leaves_after: Option<Duration>,
        /// Whether the world changes before the call returns, as herdr-core's event does (the delays then do not apply).
        before_answer: bool,
    }

    /// The world a fake connection serves, and the signal that it changed.
    struct Shared {
        /// The newest world.
        world: Mutex<World>,
        /// Signalled whenever the world changed or the watch ended.
        changed: Condvar,
        /// Whether the watch is over.
        ended: Mutex<bool>,
        /// How many terminals were started.
        started: AtomicU32,
        /// How many terminals were ended.
        stopped: AtomicU32,
    }

    /// A connection whose world changes a set time after a start or an end.
    struct FakeLive {
        shared: Arc<Shared>,
        behavior: Behavior,
    }

    /// The steady watch of a [`FakeLive`].
    struct FakeWatch {
        shared: Arc<Shared>,
    }

    impl FakeLive {
        /// Makes a connection serving the sample world of herdr-core.
        fn new(behavior: Behavior) -> FakeLive {
            let shared = Shared {
                world: Mutex::new(samples::herdr_like()),
                changed: Condvar::new(),
                ended: Mutex::new(false),
                started: AtomicU32::new(0),
                stopped: AtomicU32::new(0),
            };
            FakeLive {
                shared: Arc::new(shared),
                behavior,
            }
        }

        /// Changes the world after a delay, on another thread, as a backend's event would.
        fn change_later(
            &self,
            after: Option<Duration>,
            change: impl FnOnce(&mut World) + Send + 'static,
        ) {
            if self.behavior.before_answer {
                let mut world = self.shared.world.lock().unwrap();
                change(&mut world);
                world.seq += 1;
                self.shared.changed.notify_all();
                return;
            }
            let Some(after) = after else { return };
            let shared = self.shared.clone();
            thread::spawn(move || {
                thread::sleep(after);
                let mut world = shared.world.lock().unwrap();
                change(&mut world);
                world.seq += 1;
                shared.changed.notify_all();
            });
        }
    }

    impl WorldWatch for FakeWatch {
        fn world(&self) -> World {
            self.shared.world.lock().unwrap().clone()
        }

        fn wait_newer(&self, seen: Option<(u64, u64)>, timeout: Duration) -> Option<World> {
            let deadline = Instant::now() + timeout;
            let mut world = self.shared.world.lock().unwrap();
            loop {
                if seen.is_none_or(|s| (world.epoch, world.seq) > s) {
                    return Some(world.clone());
                }
                if *self.shared.ended.lock().unwrap() {
                    return None;
                }
                let left = deadline.checked_duration_since(Instant::now())?;
                // A short slice, so that an end of the watch is noticed without a signal.
                let slice = left.min(Duration::from_millis(5));
                world = self.shared.changed.wait_timeout(world, slice).unwrap().0;
            }
        }

        fn state(&self) -> WatchState {
            if *self.shared.ended.lock().unwrap() {
                WatchState::Ended(Error::new(ErrorKind::Closed, "the fake watch ended"))
            } else {
                WatchState::Live
            }
        }

        fn refresh(&self) {}
    }

    impl Live for FakeLive {
        fn kind(&self) -> BackendKind {
            BackendKind::Herdr
        }

        fn route(&self) -> Route {
            Route::UNIX_SOCKET
        }

        fn watch(&self, _epoch: u64) -> Result<Box<dyn WorldWatch>, Error> {
            Ok(Box::new(FakeWatch {
                shared: self.shared.clone(),
            }))
        }

        fn start_support(&self) -> dogr_shell::live::StartSupport {
            dogr_shell::live::StartSupport::ALL
        }

        fn start(&self, _options: &StartOptions, _call: CallOptions) -> Result<Terminal, Error> {
            let n = self.shared.started.fetch_add(1, Ordering::SeqCst);
            let native = format!("t-new-{n}");
            let machine = self.shared.world.lock().unwrap().machines[0].id.clone();
            let pane = samples::pane(&machine, &native, ActivityState::Idle);
            self.change_later(self.behavior.shows_after, move |world| {
                world.machines[0].unplaced.push(pane)
            });
            Ok(Terminal::Herdr(PaneId::new(machine, native)))
        }

        fn attach(
            &self,
            _terminal: &Terminal,
            _size: Size,
            _options: &AttachOptions,
            _call: CallOptions,
        ) -> Result<Attachment, Error> {
            Err(Error::new(ErrorKind::Unsupported, "the fake has no screen"))
        }

        fn stop(&self, terminal: &Terminal, _call: CallOptions) -> Result<(), Error> {
            self.shared.stopped.fetch_add(1, Ordering::SeqCst);
            let native = native_of(terminal)?.to_owned();
            self.change_later(self.behavior.leaves_after, move |world| {
                world.machines[0]
                    .unplaced
                    .retain(|p| p.id.0.native != native)
            });
            Ok(())
        }

        fn close(&self) {}
    }

    /// A plan of `samples` rounds after `warmup` rounds.
    fn plan(samples: usize, warmup: usize) -> Plan {
        let mut plan = Plan::new(
            Scenario::WorldLatency,
            Size {
                cols: 100,
                rows: 30,
            },
            PathBuf::from("/x"),
        );
        plan.samples = samples;
        plan.warmup = warmup;
        plan
    }

    /// The series of a run by its metric.
    fn of<'a>(series: &'a [Series], metric: &str) -> &'a Series {
        series.iter().find(|s| s.metric == metric).unwrap()
    }

    /// A terminal is found in a world by the id the backend gave it, wherever the world puts it.
    // TEST:bench_scenarios[a_terminal_is_found_in_a_world_by_its_native_id]
    #[test]
    fn a_terminal_is_found_in_a_world_by_its_native_id() {
        let world = samples::herdr_like();
        let native = world.panes().next().unwrap().id.0.native.clone();
        assert!(shows(&world, &native));
        assert!(!shows(&world, "t-not-there"));
        let machine = world.machines[0].id.clone();
        let herdr = Terminal::Herdr(PaneId::new(machine, "t9"));
        assert_eq!(native_of(&herdr).unwrap(), "t9");
        let rex = Terminal::Rex {
            session: "s1".into(),
            block: "b2".into(),
        };
        assert_eq!(native_of(&rex).unwrap(), "b2");
    }

    /// Every round gives one sample to each of the four series, and a change that shows after a delay is measured at
    /// least as long as the delay.
    // TEST:bench_scenarios[a_change_is_measured_until_the_world_shows_it]
    #[test]
    fn a_change_is_measured_until_the_world_shows_it() {
        let live = FakeLive::new(Behavior {
            shows_after: Some(Duration::from_millis(30)),
            leaves_after: Some(Duration::from_millis(20)),
            before_answer: false,
        });
        let mut series = Vec::new();
        run(&live, &plan(3, 1), Duration::from_secs(5), &mut series).unwrap();
        assert_eq!(series.len(), 4);
        for s in &series {
            assert_eq!(s.samples.len(), 4, "{}", s.metric);
            assert_eq!(
                s.samples.iter().map(|x| x.warmup).collect::<Vec<_>>(),
                [true, false, false, false],
                "{}",
                s.metric
            );
            assert!(
                s.samples.iter().all(|x| x.outcome == Outcome::Ok),
                "{}",
                s.metric
            );
        }
        // The delay is a lower bound of what is measured; the call itself returns at once.
        assert!(
            of(&series, "create_visible")
                .samples
                .iter()
                .all(|x| x.value.unwrap() >= 30_000)
        );
        assert!(
            of(&series, "close_visible")
                .samples
                .iter()
                .all(|x| x.value.unwrap() >= 20_000)
        );
        assert!(
            of(&series, "start_call")
                .samples
                .iter()
                .all(|x| x.value.unwrap() < 30_000)
        );
        // The change came after the call returned, so no sample claims the world was ahead of the call.
        for metric in ["create_visible", "close_visible"] {
            assert!(
                of(&series, metric)
                    .samples
                    .iter()
                    .all(|x| x.extra["at_return"] == Value::Bool(false)),
                "{metric}"
            );
        }
        // Every terminal that was started was ended.
        assert_eq!(live.shared.started.load(Ordering::SeqCst), 4);
        assert_eq!(live.shared.stopped.load(Ordering::SeqCst), 4);
    }

    /// A world that is ahead of the call's answer is said so in the sample, and the number is then about the call's time.
    // TEST:bench_scenarios[a_world_ahead_of_the_answer_is_marked_at_return]
    #[test]
    fn a_world_ahead_of_the_answer_is_marked_at_return() {
        let live = FakeLive::new(Behavior {
            shows_after: None,
            leaves_after: None,
            before_answer: true,
        });
        let mut series = Vec::new();
        run(&live, &plan(3, 0), Duration::from_secs(5), &mut series).unwrap();
        for metric in ["create_visible", "close_visible"] {
            let samples = &of(&series, metric).samples;
            assert_eq!(samples.len(), 3, "{metric}");
            assert!(
                samples
                    .iter()
                    .all(|x| x.outcome == Outcome::Ok && x.extra["at_return"] == Value::Bool(true)),
                "{metric}"
            );
        }
    }

    /// A world that never shows the terminal gives a censored sample at the time waited, no close time is waited for,
    /// and the terminal is ended all the same.
    // TEST:bench_scenarios[a_world_that_never_shows_a_terminal_is_censored]
    #[test]
    fn a_world_that_never_shows_a_terminal_is_censored() {
        let live = FakeLive::new(Behavior {
            shows_after: None,
            leaves_after: None,
            before_answer: false,
        });
        let mut series = Vec::new();
        run(&live, &plan(2, 0), Duration::from_millis(100), &mut series).unwrap();
        let created = of(&series, "create_visible");
        assert_eq!(created.samples.len(), 2);
        for sample in &created.samples {
            assert_eq!(sample.outcome, Outcome::Timeout);
            assert!(sample.censored() && sample.value.unwrap() >= 100_000);
        }
        for sample in &of(&series, "close_visible").samples {
            assert!(
                matches!(sample.outcome, Outcome::Missing(_)),
                "{:?}",
                sample.outcome
            );
            assert_eq!(sample.value, None);
        }
        assert_eq!(live.shared.stopped.load(Ordering::SeqCst), 2);
    }

    /// A terminal that stays in the world after it was ended is a censored close time, not a missing one.
    // TEST:bench_scenarios[a_world_that_never_shows_a_terminal_is_censored]
    #[test]
    fn a_terminal_that_stays_in_the_world_is_a_censored_close() {
        let live = FakeLive::new(Behavior {
            shows_after: Some(Duration::from_millis(1)),
            leaves_after: None,
            before_answer: false,
        });
        let mut series = Vec::new();
        run(&live, &plan(1, 0), Duration::from_millis(100), &mut series).unwrap();
        let closed = &of(&series, "close_visible").samples[0];
        assert_eq!(closed.outcome, Outcome::Timeout);
        assert!(closed.value.unwrap() >= 100_000);
    }

    /// A watch that ends stops the run without a value for the round it ended in, and the run is not an error.
    // TEST:bench_scenarios[a_watch_that_ends_stops_the_scenario_without_a_value]
    #[test]
    fn a_watch_that_ends_stops_the_scenario_without_a_value() {
        let live = FakeLive::new(Behavior {
            shows_after: None,
            leaves_after: None,
            before_answer: false,
        });
        *live.shared.ended.lock().unwrap() = true;
        // The first world is still readable after the end, so the run starts and meets the end at the first wait.
        let mut series = Vec::new();
        run(&live, &plan(3, 0), Duration::from_secs(5), &mut series).unwrap();
        let created = of(&series, "create_visible");
        assert_eq!(created.samples.len(), 1);
        assert_eq!(created.samples[0].outcome, Outcome::Ended);
        assert_eq!(created.samples[0].value, None);
    }
}

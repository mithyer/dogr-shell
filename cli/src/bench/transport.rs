//! The `transport` scenario (design section 12.2, D48): what the system `ssh` adds when a backend is reached the way a
//! person's machine on another computer is, instead of straight on a socket.
//!
//! The scenario makes its own forwards: one `ssh` login to a scratch server on this computer, which forwards the
//! backend's socket ([`crate::sshd::Forward`]). Its records say `ssh-forward` with two hops, whatever the run's own
//! connection is. The terminal and its probe live on the direct connection; only what is measured goes through a
//! forward.
//!
//! | Series | History | What is measured (microseconds) |
//! |---|---|---|
//! | `tunnel_open` | 0 | Opening one forward until its local socket exists, then closing it. |
//! | `open_ready` | 0 | A new forward, a connection on it, its first world, an attachment and the reply to a request typed as soon as it returned. Parts in `extra`: `tunnel_us`, `connect_us`, `attach_us`. |
//! | `rebuild` | each | The login is killed while records flow; the time from the kill to the reply of the first request typed on a new forward and attachment. The `reconnect` link case with the forward as the part that is built again: its `extra` has the same keys, plus `tunnel_us`, `connect_us` and `attach_us` of the new forward. |
//!
//! `rebuild` kills what the scratch server's login is made of (the remote end of the forward), not the local `ssh`: the
//! local `ssh` sees the link end, exactly as it does when a network goes away. A Rex attachment on a dead forward does
//! not report an end by itself (it keeps trying to resume), so the caller here also reads whether the forward is still
//! up; that is how a client that owns the forward learns of it, and `detect_us` says how long it took.
//!
//! What was lost is counted in the probe's own records, with the same rules as `reconnect`.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use dogr_shell::rex::SshTunnel;
use dogr_shell::watch::WatchState;
use dogr_shell::{Error, ErrorKind, StreamItem};

use super::harness::{
    Attached, Case, EXTRA_CREDIT, End, Flow, SAMPLE_TIMEOUT, Scanner, pump, send_input,
    send_request, settle, usage,
};
use super::reconnect::{
    Carry, Counts, DETECT_SLICE, Ending, Link, MIN_COLS, REOPEN_PAUSE, Shape, Spec, TICK_MS,
    WARM_RECORDS, finish, refused, sample_of, take,
};
use super::record::{Loss, Outcome, Sample, Series};
use super::scenarios::{Plan, micros};
use crate::live::{self, Live};
use crate::probe::{FloodCounter, RecordScan, tick_bytes};
use crate::source::Source;
use crate::sshd::Forward;

/// The scenario's name in records.
pub const NAME: &str = "transport";

/// The longest a sample waits for the reply after it starts.
pub const LIMIT: Duration = Duration::from_secs(30);

/// How long a connection on a new forward may take to deliver its first world before the try counts as failed. A
/// forward adds a login's worth of latency to what `reconnect` waits for, so this is longer than there.
const WORLD_LIMIT: Duration = Duration::from_secs(5);

/// The `rebuild` series as a `reconnect` case, so that the two share what a sample says and how it is finished.
fn rebuild_spec() -> Spec {
    Spec {
        name: "rebuild",
        shape: Shape::Link,
        outage: Duration::ZERO,
    }
}

/// A forward, a connection on it and the watch that read its first world, with how long each part took.
struct Built {
    /// The forward. The connection holds a share of it and ends it when it closes; this one is kept so that the
    /// caller can ask whether it is still up and end it itself.
    tunnel: Arc<SshTunnel>,
    /// The connection and its watch.
    link: Link,
    /// From the start until the forward's local socket existed.
    tunnel_time: Duration,
    /// From then until the connection had read its first world.
    connect_time: Duration,
}

/// Opens a forward and a connection on it, and waits for the connection's first world.
///
/// * `source` - the backend's source; it says which backend this is.
/// * `forward` - the scratch `ssh` server.
/// * `socket` - the backend's own socket, which the forward reaches.
///
/// Returns what was built, or the error of the step that failed (everything opened before it is closed again).
// TEST:live_bench[transport_runs_on_both_backends]
fn build(source: &Source, forward: &Forward, socket: &Path) -> Result<Built, Error> {
    let began = Instant::now();
    let tunnel = forward.open_tunnel(socket)?;
    let tunnel_time = began.elapsed();
    let connected = Instant::now();
    let connection = match live::open_on_tunnel(source, tunnel.clone()) {
        Ok(connection) => connection,
        Err(error) => {
            tunnel.close();
            return Err(error);
        }
    };
    let watch = match connection.watch(1) {
        Ok(watch) => watch,
        Err(error) => {
            connection.close();
            tunnel.close();
            return Err(error);
        }
    };
    if watch.wait_newer(None, WORLD_LIMIT).is_none() {
        connection.close();
        tunnel.close();
        return Err(Error::new(
            ErrorKind::Timeout,
            "no world arrived through the forward",
        ));
    }
    Ok(Built {
        tunnel,
        link: (connection, watch),
        tunnel_time,
        connect_time: connected.elapsed(),
    })
}

/// The sample of a step that failed with an error.
///
/// * `stage` - a short word that says which step.
/// * `error` - what went wrong; only its kind is kept (never its words, which may name a path).
/// * `warmup` - whether it is a warm-up sample.
// TEST:bench_scenarios[a_failed_step_is_named_by_its_stage_and_kind]
fn failed(stage: &str, error: &Error, warmup: bool) -> Sample {
    let word = format!("{stage}_{:?}", error.kind).to_lowercase();
    Sample::failed(None, Outcome::Refused(word), warmup)
}

/// Why the scenario cannot run here, when it cannot.
///
/// * `plan` - what to run: its source says where the backend is, and its forward is the scratch `ssh` server.
// TEST:bench_scenarios[the_transport_scenario_is_skipped_where_it_cannot_run]
pub fn skip_reason(plan: &Plan) -> Option<String> {
    let Some(source) = &plan.source else {
        return Some("the scenario needs the backend's address to forward its socket".into());
    };
    if live::backend_socket(source).is_err() {
        return Some(
            "only a backend on a socket of this computer can be forwarded through the scratch ssh server"
                .into(),
        );
    }
    if plan.forward.is_none() {
        return Some(
            "the scenario needs a scratch ssh server; run it on a scratch instance (--backend)"
                .into(),
        );
    }
    None
}

/// Takes the `tunnel_open` series: only the forward, opened and closed again.
///
/// * `plan` - how many samples.
/// * `forward` - the scratch `ssh` server.
/// * `socket` - the backend's socket.
// TEST:live_bench[transport_runs_on_both_backends]
fn tunnel_open(plan: &Plan, forward: &Forward, socket: &Path) -> Series {
    let mut series = Series::new(NAME, "tunnel_open", "us", 0);
    for index in 0..plan.warmup + plan.samples {
        let warmup = index < plan.warmup;
        let began = Instant::now();
        match forward.open_tunnel(socket) {
            Ok(tunnel) => {
                let elapsed = began.elapsed();
                tunnel.close();
                series
                    .samples
                    .push(Sample::measured(micros(elapsed), warmup));
            }
            Err(error) => series.samples.push(failed("tunnel", &error, warmup)),
        }
    }
    series
}

/// Takes one sample of `open_ready`: everything from nothing to a reply, through a new forward.
///
/// * `case` - the terminal (echo probe) on the direct connection.
/// * `source` - the backend's source.
/// * `forward` - the scratch `ssh` server.
/// * `socket` - the backend's socket.
/// * `warmup` - whether it is a warm-up sample.
/// * `limit` - the longest to wait for the reply.
// TEST:live_bench[transport_runs_on_both_backends]
fn open_ready(
    case: &mut Case<'_>,
    source: &Source,
    forward: &Forward,
    socket: &Path,
    warmup: bool,
    limit: Duration,
) -> Sample {
    // The request is made before the clock starts, so that making it costs nothing of the measured time.
    let (request, marker) = case.next_request();
    let t0 = Instant::now();
    let built = match build(source, forward, socket) {
        Ok(built) => built,
        Err(error) => return failed("open", &error, warmup),
    };
    let attached = match case.attach_timed_via(&*built.link.0, 0, EXTRA_CREDIT) {
        Ok(attached) => attached,
        Err(error) => return failed("attach", &error, warmup),
    };
    let attach_time = attached.start.elapsed();
    let Attached {
        mut attachment,
        conflicts,
        ..
    } = attached;
    let mut sent = Loss::default();
    if !send_request(&attachment, request, &mut sent) {
        return Sample::failed(None, Outcome::Refused("input_refused".into()), warmup);
    }
    let mut scanner = Scanner::new(&marker);
    let mut reply_at = None;
    let read = pump(&mut attachment, t0 + limit, |item, at| match item {
        StreamItem::Output(bytes) if scanner.feed(bytes) => {
            reply_at = Some(at);
            Flow::Stop
        }
        _ => Flow::Continue,
    });
    let mut sample = match (reply_at, &read.end) {
        // A refused attach (Rex: one data connection for each client and terminal) is waited out by the harness; its
        // wait is not part of the time, as in every other scenario, and it is written into the sample.
        (Some(at), _) => {
            let value = (at - t0).saturating_sub(conflicts.waited);
            Sample::measured(micros(value), warmup)
        }
        (None, End::Ended(_)) => {
            let mut ended = Sample::failed(None, Outcome::Ended, warmup);
            ended.loss.ended_early = 1;
            ended
        }
        (None, _) => Sample::failed(Some(micros(t0.elapsed())), Outcome::Timeout, warmup),
    };
    sample.loss.input_failed = read.input_failed;
    sample
        .extra
        .insert("tunnel_us".into(), json!(micros(built.tunnel_time)));
    sample
        .extra
        .insert("connect_us".into(), json!(micros(built.connect_time)));
    sample
        .extra
        .insert("attach_us".into(), json!(micros(attach_time)));
    conflicts.note(&mut sample);
    // The attachment goes first, then the connection, then the forward.
    attachment.handle().detach();
    drop(attachment);
    built.link.0.close();
    built.tunnel.close();
    sample
}

/// Takes one sample of `rebuild`: a terminal that ticks, a kill of the login, and a wait for the first reply after a
/// new forward, a new connection and a new attachment.
///
/// * `live` - the direct connection (the terminal is made and ended through it).
/// * `plan` - the grid and the probe program.
/// * `source` - the backend's source.
/// * `forward` - the scratch `ssh` server.
/// * `socket` - the backend's socket.
/// * `history` - the history lines the new attachment asks for.
/// * `warmup` - whether it is a warm-up sample.
/// * `limit` - the longest to wait for the reply after the kill.
///
/// Returns the sample, or the error of a setup step that could not be made (a terminal that would not start).
// TEST:live_bench[transport_runs_on_both_backends]
#[allow(clippy::too_many_arguments)]
fn rebuild(
    live: &dyn Live,
    plan: &Plan,
    source: &Source,
    forward: &Forward,
    socket: &Path,
    history: usize,
    warmup: bool,
    limit: Duration,
) -> Result<Sample, Error> {
    let spec = rebuild_spec();
    // Declared in the order they must end in, backwards: the attachment first, then the connection and its forward,
    // and the terminal last (it is ended through the direct connection).
    let mut case = Case::open_tick(live, plan.grid, history, &plan.probe_exe)?;
    let first = build(source, forward, socket)?;
    let Attached {
        attachment: mut old,
        ..
    } = case.attach_timed_via(&*first.link.0, 0, EXTRA_CREDIT)?;
    if !settle(&mut old) {
        return Err(Error::new(
            ErrorKind::Closed,
            "the terminal ended before the kill",
        ));
    }
    send_input(&old, tick_bytes(TICK_MS))?;
    // What the first attachment delivers, to know where the stream was when the login was killed.
    let mut scan_old = RecordScan::default();
    let mut counter_old = FloodCounter::default();
    let warm = pump(&mut old, Instant::now() + SAMPLE_TIMEOUT, |item, _| {
        take(item, &mut scan_old, &mut counter_old);
        if scan_old.numbers().len() >= WARM_RECORDS {
            Flow::Stop
        } else {
            Flow::Continue
        }
    });
    if warm.end != End::Stopped {
        return Err(Error::new(
            ErrorKind::Timeout,
            "the probe printed no records before the kill",
        ));
    }
    // The request is made before the kill, and the logins are looked up before the clock starts: neither costs time.
    let (request, marker) = case.next_request();
    let victims = forward.logins();

    let t0 = Instant::now();
    let cut = forward.cut(&victims);
    let mut counts = Counts {
        cut,
        ..Counts::default()
    };
    if cut == 0 {
        // A kill that ended nothing would measure nothing.
        return Ok(refused(&spec, "nothing_cut".into(), &counts, warmup));
    }
    let deadline = t0 + limit;

    // Read the old attachment until the connection or the forward is seen to be over.
    let noticed = loop {
        let read = pump(&mut old, Instant::now() + DETECT_SLICE, |item, _| {
            take(item, &mut scan_old, &mut counter_old);
            Flow::Continue
        });
        if matches!(read.end, End::Ended(_))
            || matches!(first.link.1.state(), WatchState::Ended(_))
            || !first.tunnel.is_up()
        {
            break Instant::now();
        }
        if Instant::now() >= deadline {
            return Ok(sample_of(
                &spec,
                Ending::TimedOut(t0.elapsed()),
                &counts,
                warmup,
            ));
        }
    };
    counts.detect = Some(noticed - t0);
    counts.before_cut = scan_old.numbers().last().copied();
    old.handle().detach();
    drop(old);
    first.link.0.close();
    first.tunnel.close();

    // A new forward and connection, tried every 50 ms, that has read its first world.
    let second = loop {
        match build(source, forward, socket) {
            Ok(built) => break built,
            Err(_) if Instant::now() < deadline => std::thread::sleep(REOPEN_PAUSE),
            Err(_) => {
                return Ok(sample_of(
                    &spec,
                    Ending::TimedOut(t0.elapsed()),
                    &counts,
                    warmup,
                ));
            }
        }
    };
    counts.reopen = Some(Instant::now() - noticed);
    let attached = match case.attach_timed_via(&*second.link.0, history, EXTRA_CREDIT) {
        Ok(attached) => attached,
        Err(error) => {
            let word = format!("attach_{:?}", error.kind).to_lowercase();
            return Ok(refused(&spec, word, &counts, warmup));
        }
    };
    let attach_time = attached.start.elapsed();
    counts.conflicts = attached.conflicts.count;
    counts.reattached = true;
    let mut sent = Loss::default();
    if !send_request(&attached.attachment, request, &mut sent) {
        return Ok(refused(&spec, "input_refused".into(), &counts, warmup));
    }
    let mut carry = Carry {
        attachment: attached.attachment,
        _link: second.link,
        scan: RecordScan::default(),
        counter: FloodCounter::default(),
        after: counts.before_cut,
    };
    let mut sample = finish(&spec, &mut carry, &marker, t0, deadline, counts, warmup);
    let extra = &mut sample.extra;
    extra.insert("tunnel_us".into(), json!(micros(second.tunnel_time)));
    extra.insert("connect_us".into(), json!(micros(second.connect_time)));
    extra.insert("attach_us".into(), json!(micros(attach_time)));
    // `carry` ends first (the attachment, then its connection), then `second.tunnel`, the last share of the forward.
    Ok(sample)
}

/// Runs the scenario: the three series, each in terminals of its own, over forwards it makes itself.
///
/// Whatever was measured stays in `series` when a step fails half way. When the scenario cannot run here, every series
/// is written as skipped, with the reason.
///
/// * `live` - the direct connection.
/// * `plan` - how many samples, the history sizes of `rebuild`, the size of the terminal, the probe program, the
///   backend's source and the scratch `ssh` server.
/// * `limit` - the longest a sample waits for the reply.
/// * `series` - where the finished series go.
///
/// Returns `Ok` when every series ran (also with censored and refused samples), or the error of the step that could
/// not be made.
// TEST:live_bench[transport_runs_on_both_backends]
pub fn run(
    live: &dyn Live,
    plan: &Plan,
    limit: Duration,
    series: &mut Vec<Series>,
) -> Result<(), Error> {
    if plan.grid.cols < MIN_COLS {
        return Err(usage(&format!(
            "transport needs a terminal at least {MIN_COLS} columns wide, so that a record is never wrapped"
        )));
    }
    if let Some(reason) = skip_reason(plan) {
        let mut every = vec![("tunnel_open", 0), ("open_ready", 0)];
        every.extend(plan.histories.iter().map(|&history| ("rebuild", history)));
        for (metric, history) in every {
            let mut skipped = Series::new(NAME, metric, "us", history);
            skipped.skipped = Some(reason.clone());
            series.push(skipped);
        }
        return Ok(());
    }
    // `skip_reason` has checked that there is a source with a socket and a scratch server.
    let (Some(source), Some(forward)) = (plan.source.as_ref(), plan.forward.as_ref()) else {
        return Ok(());
    };
    let socket = live::backend_socket(source)?;

    series.push(tunnel_open(plan, forward, socket));

    let mut result = Series::new(NAME, "open_ready", "us", 0);
    let case = Case::open(live, plan.grid, 0, &plan.probe_exe);
    let outcome = case.map(|mut case| {
        for index in 0..plan.warmup + plan.samples {
            let warmup = index < plan.warmup;
            let sample = open_ready(&mut case, source, forward, socket, warmup, limit);
            result.samples.push(sample);
        }
    });
    // What was measured is kept even when the terminal would not start.
    series.push(result);
    outcome?;

    for &history in &plan.histories {
        let mut result = Series::new(NAME, "rebuild", "us", history);
        let mut outcome = Ok(());
        for index in 0..plan.warmup + plan.samples {
            let warmup = index < plan.warmup;
            match rebuild(live, plan, source, forward, socket, history, warmup, limit) {
                Ok(sample) => result.samples.push(sample),
                Err(error) => {
                    outcome = Err(error);
                    break;
                }
            }
        }
        series.push(result);
        outcome?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dogr_shell::Size;
    use std::path::PathBuf;

    /// A plan on a 100x30 terminal.
    fn plan() -> Plan {
        Plan::new(
            super::super::scenarios::Scenario::Transport,
            Size {
                cols: 100,
                rows: 30,
            },
            PathBuf::from("/bin/dgrs"),
        )
    }

    /// With no address, with an address that has no socket on this computer, or with no scratch server, the scenario
    /// says why it cannot run.
    // TEST:bench_scenarios[the_transport_scenario_is_skipped_where_it_cannot_run]
    #[test]
    fn the_transport_scenario_is_skipped_where_it_cannot_run() {
        let mut plan = plan();
        assert!(skip_reason(&plan).unwrap().contains("address"));
        plan.source = Some(Source::Stub(crate::source::Stub::Herdr));
        assert!(skip_reason(&plan).unwrap().contains("socket"));
        plan.source = Some(Source::Socket(PathBuf::from("/tmp/x.sock")));
        assert!(skip_reason(&plan).unwrap().contains("scratch ssh server"));
    }

    /// A failed step is written as a refusal named by the step and the kind of error, never by the error's words.
    // TEST:bench_scenarios[a_failed_step_is_named_by_its_stage_and_kind]
    #[test]
    fn a_failed_step_is_named_by_its_stage_and_kind() {
        let error = Error::new(ErrorKind::Timeout, "waiting for /tmp/secret-path");
        let sample = failed("tunnel", &error, true);
        assert_eq!(sample.outcome, Outcome::Refused("tunnel_timeout".into()));
        assert!(sample.warmup);
        assert_eq!(sample.value, None);
    }

    /// The `rebuild` series is the `reconnect` link case with the same name in every record that reads it.
    // TEST:bench_scenarios[the_rebuild_case_is_a_link_case_without_an_outage]
    #[test]
    fn the_rebuild_case_is_a_link_case_without_an_outage() {
        let spec = rebuild_spec();
        assert_eq!(spec.name, "rebuild");
        assert_eq!(spec.shape, Shape::Link);
        assert_eq!(spec.outage, Duration::ZERO);
    }
}

//! The tools every scenario shares (design section 12): a terminal with the probe running in it, attachments to it,
//! and the loop that reads an attachment's stream with a clock and a deadline.
//!
//! Fairness rules kept here: every time is taken with `Instant::now()` right after the receive returns, markers are
//! searched in program output only (never in a restore snapshot), a marker only counts when a line end follows it, and
//! every reply carries a sequence number that only rises, so an old reply in the first paint is never taken for a
//! new one.

use std::path::Path;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use dogr_shell::{
    AckMode, AttachMode, AttachOptions, Attachment, Error, ErrorKind, Input, Size, StreamItem,
};

use super::record::{Loss, Sample, entropy_hex};
use crate::live::{self, Live, Terminal};
use crate::probe;

/// How long one sample may wait for what it measures. A sample that waits this long is censored.
pub const SAMPLE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the probe may take to start (a shell starts, the program starts, history is printed).
pub const SETUP_TIMEOUT: Duration = Duration::from_secs(60);

/// How long the stream must be quiet before a sample is called finished: the first paint of the last attachment
/// must be over before the next one starts.
pub const SETTLE: Duration = Duration::from_millis(100);

/// The longest the harness waits for the stream to become quiet.
pub const SETTLE_LIMIT: Duration = Duration::from_secs(5);

/// The credit the benchmark gives at attach, so a burst of output waits in the client and not in the backend.
pub const EXTRA_CREDIT: usize = 32 << 20;

/// How long to wait between two attempts to attach when the backend says this client still has a connection to the
/// terminal (Rex releases the old data connection a moment after it was closed).
const CONFLICT_PAUSE: Duration = Duration::from_millis(1);

/// How long attaching may keep meeting that answer before the run gives up with the backend's own error.
const CONFLICT_LIMIT: Duration = Duration::from_secs(2);

/// Whether the loop of [`pump`] goes on after an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// Read the next item.
    Continue,
    /// Stop: the sample has what it needs.
    Stop,
}

/// Why the loop of [`pump`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// The callback asked to stop.
    Stopped,
    /// The deadline passed.
    Timeout,
    /// The attachment ended (the text says how, for the person running the tool).
    Ended(String),
}

/// What the loop of [`pump`] saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pumped {
    /// Why it ended.
    pub end: End,
    /// How many `InputFailed` items arrived meanwhile.
    pub input_failed: u32,
}

/// Reads an attachment's stream until the callback stops, the deadline passes or the attachment ends.
///
/// * `attachment` - the attachment to read.
/// * `deadline` - when to give up.
/// * `on_item` - called for every item with the moment it was taken from the stream.
///
/// Returns why it ended and how many failed inputs it saw. The callback also sees the final `Ended` item.
// TEST:live_bench[first_byte_and_echo_run_on_both_backends, live_ready_runs_on_both_backends]
// (an attachment can only be made by a real adapter, so the pump is tested through the live runs)
pub fn pump(
    attachment: &mut Attachment,
    deadline: Instant,
    mut on_item: impl FnMut(&StreamItem, Instant) -> Flow,
) -> Pumped {
    let mut input_failed = 0;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Pumped {
                end: End::Timeout,
                input_failed,
            };
        }
        match attachment.recv_timeout(deadline - now) {
            Ok(item) => {
                // The clock is read before anything else happens to the item.
                let at = Instant::now();
                if matches!(item, StreamItem::InputFailed { .. }) {
                    input_failed += 1;
                }
                let ended = match &item {
                    StreamItem::Ended(reason) => Some(format!("{reason:?}")),
                    _ => None,
                };
                let flow = on_item(&item, at);
                if let Some(reason) = ended {
                    return Pumped {
                        end: End::Ended(reason),
                        input_failed,
                    };
                }
                if flow == Flow::Stop {
                    return Pumped {
                        end: End::Stopped,
                        input_failed,
                    };
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                return Pumped {
                    end: End::Timeout,
                    input_failed,
                };
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Pumped {
                    end: End::Ended("disconnected".to_owned()),
                    input_failed,
                };
            }
        }
    }
}

/// Reads and drops items until the stream has been quiet for [`SETTLE`] (or [`SETTLE_LIMIT`] has passed), so the
/// next sample starts from a stream with nothing left in it.
///
/// * `attachment` - the attachment to drain.
///
/// Returns whether the attachment is still open.
// TEST:live_bench[resize_settle_runs_on_both_backends]
pub fn settle(attachment: &mut Attachment) -> bool {
    let limit = Instant::now() + SETTLE_LIMIT;
    loop {
        let now = Instant::now();
        if now >= limit {
            return true;
        }
        match attachment.recv_timeout(SETTLE.min(limit - now)) {
            Ok(StreamItem::Ended(_)) => return false,
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => return true,
            Err(RecvTimeoutError::Disconnected) => return false,
        }
    }
}

/// Finds a marker in a stream of bytes that arrive in pieces. A marker counts only when `\r` or `\n` follows it, so
/// `SIZE 100 30` is never found inside `SIZE 100 300`.
#[derive(Debug, Clone)]
pub struct Scanner {
    /// The text to find.
    marker: Vec<u8>,
    /// The tail of what has arrived: long enough to hold a marker that has been cut in two pieces.
    window: Vec<u8>,
}

impl Scanner {
    /// Makes a scanner.
    ///
    /// * `marker` - the text to find, without its line end.
    pub fn new(marker: &str) -> Scanner {
        Scanner {
            marker: marker.as_bytes().to_vec(),
            window: Vec::new(),
        }
    }

    /// Adds bytes and tells whether the marker is now complete.
    ///
    /// * `bytes` - what just arrived, in order.
    ///
    /// Returns true once the marker and the line end after it have both arrived.
    // TEST:bench_harness[a_marker_must_end_the_line, a_marker_cut_in_two_is_found]
    pub fn feed(&mut self, bytes: &[u8]) -> bool {
        self.window.extend_from_slice(bytes);
        let mut from = 0;
        while let Some(at) = probe::find(&self.window[from..], &self.marker) {
            let end = from + at + self.marker.len();
            match self.window.get(end) {
                Some(b'\r' | b'\n') => {
                    self.window.clear();
                    return true;
                }
                // Something else follows: this is a longer line, keep looking after it.
                Some(_) => from = from + at + 1,
                // The line end has not arrived yet: wait for it, with the marker kept.
                None => break,
            }
        }
        // Keep only what can still become a match: a marker's length of the newest bytes.
        if self.window.len() > self.marker.len() {
            let cut = self.window.len() - self.marker.len();
            self.window.drain(..cut);
        }
        false
    }
}

/// What a terminal with the probe in it is, for the scenarios.
pub struct Case<'a> {
    /// The connection.
    pub live: &'a dyn Live,
    /// The terminal the probe runs in.
    pub terminal: Terminal,
    /// The size attachments ask for.
    pub grid: Size,
    /// The history lines attachments ask for.
    pub history: usize,
    /// The run's nonce, used for the ready line and every request.
    nonce: String,
    /// The next request's sequence number.
    sequence: u64,
}

impl Drop for Case<'_> {
    /// Ends the terminal, whatever happened to the run.
    fn drop(&mut self) {
        // The terminal may be gone already; there is nobody to tell.
        let _ = self.live.stop(&self.terminal, live::call());
    }
}

impl<'a> Case<'a> {
    /// Starts a shell, runs the probe in it and waits until the probe is ready.
    ///
    /// * `live` - the connection.
    /// * `grid` - the size of the terminal.
    /// * `history` - how many lines of history the probe prints first (and the attachments ask for).
    /// * `probe_exe` - the program that answers `probe` (this executable, or its path on the backend's computer).
    ///
    /// Returns the case, or an error when the shell or the probe did not come up in time.
    // TEST:live_bench[first_byte_and_echo_run_on_both_backends]
    pub fn open(
        live: &'a dyn Live,
        grid: Size,
        history: usize,
        probe_exe: &Path,
    ) -> Result<Case<'a>, Error> {
        let mode = if history == 0 {
            "echo".to_owned()
        } else {
            format!("history {history}")
        };
        Case::open_mode(live, grid, history, probe_exe, &mode)
    }

    /// Starts a shell and runs the probe in `bytes` mode (it reports every read of its input), without history.
    ///
    /// * `live` - the connection.
    /// * `grid` - the size of the terminal.
    /// * `probe_exe` - the program that answers `probe`.
    ///
    /// Returns the case, or an error when the shell or the probe did not come up in time.
    // TEST:live_bench[input_integrity_runs_on_both_backends]
    pub fn open_bytes(live: &'a dyn Live, grid: Size, probe_exe: &Path) -> Result<Case<'a>, Error> {
        Case::open_mode(live, grid, 0, probe_exe, "bytes")
    }

    /// Starts a shell and runs the probe in `burst` mode (it prints a flood when a request names a size).
    ///
    /// * `live` - the connection.
    /// * `grid` - the size of the terminal.
    /// * `probe_exe` - the program that answers `probe`.
    ///
    /// Returns the case, or an error when the shell or the probe did not come up in time.
    // TEST:live_bench[flood_runs_on_both_backends]
    pub fn open_burst(live: &'a dyn Live, grid: Size, probe_exe: &Path) -> Result<Case<'a>, Error> {
        Case::open_mode(live, grid, 0, probe_exe, "burst")
    }

    /// Starts a shell and runs the probe in `tick` mode (it prints numbered records on a schedule when asked, and
    /// still answers requests).
    ///
    /// * `live` - the connection (the direct one: the terminal is stopped through it when the case ends).
    /// * `grid` - the size of the terminal.
    /// * `history` - the history lines the case's attachments ask for.
    /// * `probe_exe` - the program that answers `probe`.
    ///
    /// Returns the case, or an error when the shell or the probe did not come up in time.
    // TEST:live_bench[reconnect_runs_on_both_backends]
    pub fn open_tick(
        live: &'a dyn Live,
        grid: Size,
        history: usize,
        probe_exe: &Path,
    ) -> Result<Case<'a>, Error> {
        Case::open_mode(live, grid, history, probe_exe, "tick")
    }

    /// What to type to make a `burst` probe print a flood.
    ///
    /// * `bytes` - the size of the flood.
    ///
    /// Returns the bytes of the request.
    pub fn burst_request(&self, bytes: u64) -> Vec<u8> {
        probe::request_bytes(&self.nonce, bytes)
    }

    /// Starts a shell, runs the probe in the given mode and waits until the probe is ready.
    ///
    /// * `live` - the connection.
    /// * `grid` - the size of the terminal.
    /// * `history` - the history lines the attachments ask for (the mode prints them first, or does not).
    /// * `probe_exe` - the program that answers `probe`.
    /// * `mode` - the probe's mode and its argument, as typed after `probe` (`echo`, `history 100`, `bytes`).
    fn open_mode(
        live: &'a dyn Live,
        grid: Size,
        history: usize,
        probe_exe: &Path,
        mode: &str,
    ) -> Result<Case<'a>, Error> {
        let exe = probe_exe.to_string_lossy();
        if exe.contains('\'') || exe.contains('\n') || exe.contains('\r') {
            return Err(usage(
                "the probe program's path must not contain a quote or a line break",
            ));
        }
        let terminal = live::start_shell(live, grid)?;
        let case = Case {
            live,
            terminal,
            grid,
            history,
            nonce: entropy_hex(8),
            sequence: 1,
        };
        let command = format!("exec '{exe}' probe {mode} --nonce {}\r", case.nonce);
        let mut attachment = case.attach(AttachMode::Control, 0)?;
        send_input(&attachment, command.into_bytes())?;
        let mut scanner = Scanner::new(&probe::ready_marker(&case.nonce));
        let pumped = pump(
            &mut attachment,
            Instant::now() + SETUP_TIMEOUT,
            |item, _| match item {
                StreamItem::Output(bytes) if scanner.feed(bytes) => Flow::Stop,
                _ => Flow::Continue,
            },
        );
        attachment.handle().detach();
        match pumped.end {
            End::Stopped => Ok(case),
            End::Timeout => Err(Error::new(
                ErrorKind::Timeout,
                "the probe did not become ready in time",
            )),
            End::Ended(how) => Err(Error::new(
                ErrorKind::Closed,
                format!("the terminal ended before the probe was ready: {how}"),
            )),
        }
    }

    /// Attaches to the terminal the way the benchmark does.
    ///
    /// * `mode` - control or observe.
    /// * `history_lines` - the history lines of the first paint.
    pub fn attach(&self, mode: AttachMode, history_lines: usize) -> Result<Attachment, Error> {
        self.attach_with_credit(mode, history_lines, EXTRA_CREDIT)
    }

    /// Attaches with a credit of the caller's choosing.
    ///
    /// * `mode` - control or observe.
    /// * `history_lines` - the history lines of the first paint.
    /// * `extra_credit` - bytes of credit on top of the backend's own window (0 leaves the backend's own flow control
    ///   as the only limit).
    pub fn attach_with_credit(
        &self,
        mode: AttachMode,
        history_lines: usize,
        extra_credit: usize,
    ) -> Result<Attachment, Error> {
        self.attach_via(self.live, mode, history_lines, extra_credit)
    }

    /// Attaches to the case's terminal through another connection to the same backend (the `reconnect` scenario
    /// reaches the backend through a relay that it cuts, while the case itself stays on the direct connection).
    ///
    /// * `live` - the connection to attach through; a terminal is the same on every connection to its backend.
    /// * `mode` - control or observe.
    /// * `history_lines` - the history lines of the first paint.
    /// * `extra_credit` - bytes of credit on top of the backend's own window.
    // TEST:live_bench[reconnect_runs_on_both_backends]
    pub fn attach_via(
        &self,
        live: &dyn Live,
        mode: AttachMode,
        history_lines: usize,
        extra_credit: usize,
    ) -> Result<Attachment, Error> {
        live.attach(
            &self.terminal,
            self.grid,
            &AttachOptions {
                mode,
                history_lines,
                extra_credit,
                ack: AckMode::OnTake,
                ..AttachOptions::default()
            },
            live::call(),
        )
    }

    /// Attaches with the case's own history setting, in control mode.
    pub fn attach_control(&self) -> Result<Attachment, Error> {
        self.attach(AttachMode::Control, self.history)
    }

    /// Attaches for one timed sample, in control mode, and starts its clock.
    ///
    /// A backend may answer `Conflict` when the previous sample's attachment was closed a moment ago and the server
    /// has not released it yet (Rex does this: one data connection per client and terminal). That is a fact of the
    /// backend, not a failure of the sample, so the attempt is repeated every millisecond for up to two seconds. The
    /// clock starts just before the attempt that worked, so the wait is not part of the measured time; it is counted
    /// in the returned [`Conflicts`] and written into the sample, so a reader sees it and can compare backends.
    ///
    /// Returns the attachment with its start moment, or the backend's own error when it is not a `Conflict` or when
    /// the conflict lasted past the limit.
    // TEST:live_bench[first_byte_and_echo_run_on_both_backends]
    pub fn attach_timed(&self) -> Result<Attached, Error> {
        self.attach_timed_with_credit(EXTRA_CREDIT)
    }

    /// [`Case::attach_timed`] with a credit of the caller's choosing.
    ///
    /// * `extra_credit` - bytes of credit on top of the backend's own window.
    // TEST:live_bench[flood_runs_on_both_backends]
    pub fn attach_timed_with_credit(&self, extra_credit: usize) -> Result<Attached, Error> {
        self.attach_timed_via(self.live, self.history, extra_credit)
    }

    /// [`Case::attach_timed`] through another connection and with a history of the caller's choosing.
    ///
    /// * `live` - the connection to attach through.
    /// * `history_lines` - the history lines of the first paint.
    /// * `extra_credit` - bytes of credit on top of the backend's own window.
    // TEST:live_bench[reconnect_runs_on_both_backends]
    pub fn attach_timed_via(
        &self,
        live: &dyn Live,
        history_lines: usize,
        extra_credit: usize,
    ) -> Result<Attached, Error> {
        let began = Instant::now();
        let mut conflicts = 0u32;
        loop {
            let start = Instant::now();
            match self.attach_via(live, AttachMode::Control, history_lines, extra_credit) {
                Ok(attachment) => {
                    return Ok(Attached {
                        attachment,
                        start,
                        conflicts: Conflicts {
                            count: conflicts,
                            waited: start - began,
                        },
                    });
                }
                Err(error)
                    if error.kind == ErrorKind::Conflict && began.elapsed() < CONFLICT_LIMIT =>
                {
                    conflicts += 1;
                    std::thread::sleep(CONFLICT_PAUSE);
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Makes the next request.
    ///
    /// Returns the bytes to type and the marker that the reply will contain. Sequence numbers only rise.
    pub fn next_request(&mut self) -> (Vec<u8>, String) {
        let sequence = self.sequence;
        self.sequence += 1;
        (
            probe::request_bytes(&self.nonce, sequence),
            probe::reply_marker(&self.nonce, sequence),
        )
    }
}

/// What attaching cost in refused attempts before it worked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Conflicts {
    /// How many attempts the backend answered with `Conflict`.
    pub count: u32,
    /// How long those attempts and their pauses took in all.
    pub waited: Duration,
}

impl Conflicts {
    /// Writes the conflicts into a sample, when there were any, so the record says the attach was not immediate.
    ///
    /// * `sample` - the sample of the attachment.
    // TEST:bench_harness[conflicts_are_written_only_when_there_were_some]
    pub fn note(&self, sample: &mut Sample) {
        if self.count > 0 {
            sample
                .extra
                .insert("attach_conflicts".into(), self.count.into());
            sample.extra.insert(
                "attach_conflict_wait_us".into(),
                (self.waited.as_micros() as u64).into(),
            );
        }
    }
}

/// An attachment made for one timed sample.
pub struct Attached {
    /// The attachment.
    pub attachment: Attachment,
    /// The moment just before the attempt that worked: the start of the sample's clock.
    pub start: Instant,
    /// The refused attempts before it.
    pub conflicts: Conflicts,
}

/// An error for a command line that cannot be followed.
///
/// * `text` - what is wrong.
pub fn usage(text: &str) -> Error {
    Error::new(ErrorKind::Unsupported, text).with_action(dogr_shell::ActionRequired::InvalidInput)
}

/// Types bytes into an attachment.
///
/// * `attachment` - the attachment.
/// * `bytes` - what a keyboard would send.
///
/// Returns an error when the library refuses the input.
pub fn send_input(attachment: &Attachment, bytes: Vec<u8>) -> Result<(), Error> {
    attachment
        .handle()
        .send(Input::Bytes(bytes))
        .map(|_| ())
        .map_err(|e| Error::new(ErrorKind::Transport, format!("input refused: {e:?}")))
}

/// Sends one request and counts it.
///
/// * `attachment` - the attachment.
/// * `bytes` - the request's bytes.
/// * `loss` - the loss the sample keeps.
///
/// Returns whether the library accepted the request.
pub fn send_request(attachment: &Attachment, bytes: Vec<u8>, loss: &mut Loss) -> bool {
    match attachment.handle().send(Input::Bytes(bytes)) {
        Ok(_) => {
            loss.sent += 1;
            true
        }
        Err(_) => {
            loss.inputs_rejected += 1;
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Conflicts are written into a sample only when there were some, and the summary adds them up.
    // TEST:bench_harness[conflicts_are_written_only_when_there_were_some]
    #[test]
    fn conflicts_are_written_only_when_there_were_some() {
        let mut quiet = Sample::measured(100, false);
        Conflicts::default().note(&mut quiet);
        assert!(quiet.extra.is_empty());
        let mut refused = Sample::measured(100, false);
        Conflicts {
            count: 3,
            waited: Duration::from_micros(4500),
        }
        .note(&mut refused);
        assert_eq!(refused.extra["attach_conflicts"], 3);
        assert_eq!(refused.extra["attach_conflict_wait_us"], 4500);
    }

    /// A marker is found only when a line end follows it, also when the pieces cut it.
    // TEST:bench_harness[a_marker_must_end_the_line, a_marker_cut_in_two_is_found]
    #[test]
    fn a_marker_must_end_the_line() {
        let mut scanner = Scanner::new("dgr-probe/1 SIZE 100 30");
        assert!(!scanner.feed(b"dgr-probe/1 SIZE 100 300\r\n"));
        assert!(!scanner.feed(b"dgr-probe/1 SIZE 100 30"));
        assert!(scanner.feed(b"\r\n"));
        // A marker in the middle of a line that goes on is not a reply.
        let mut scanner = Scanner::new("R x 1");
        assert!(!scanner.feed(b"xR x 12\r\n"));
        assert!(scanner.feed(b"junk\r\nR x 1\n"));
    }

    /// A marker cut into three pieces, with other bytes around it, is still found; and old text does not pile up.
    // TEST:bench_harness[a_marker_cut_in_two_is_found]
    #[test]
    fn a_marker_cut_in_two_is_found() {
        let mut scanner = Scanner::new("dgr-probe/1 R abcd1234 7");
        assert!(!scanner.feed(&[b'.'; 10_000]));
        assert!(scanner.window.len() <= scanner.marker.len());
        assert!(!scanner.feed(b"\r\ndgr-probe"));
        assert!(!scanner.feed(b"/1 R abcd1"));
        assert!(!scanner.feed(b"234 7"));
        assert!(scanner.feed(b"\r"));
    }
}

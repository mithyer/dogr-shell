//! Runs the real probe program in a pseudo-terminal, the way a terminal backend runs it (design section 12.1).
//!
//! The test plays the terminal: it opens a pty pair, starts `dgrs probe` on the slave side as a session leader with
//! that terminal as its controlling one (so a window size change reaches it as `SIGWINCH`), and talks to it through
//! the master side with the protocol the benchmark uses.
#![cfg(unix)]

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// How long a step may take before the test gives up.
const STEP: Duration = Duration::from_secs(10);

/// The master side of a pseudo-terminal and the child that runs on its slave side.
struct Probe {
    /// The master side; reads see what the probe prints, writes are what a keyboard sends.
    master: OwnedFd,
    /// The probe process.
    child: Child,
    /// Everything read so far.
    seen: Vec<u8>,
}

/// Sets the window size of a pty.
///
/// * `fd` - the master side.
/// * `cols` - columns.
/// * `rows` - rows.
fn set_size(fd: RawFd, cols: u16, rows: u16) {
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: `TIOCSWINSZ` reads one `winsize` from the pointer.
    let result = unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) };
    assert_eq!(result, 0, "set the window size");
}

impl Probe {
    /// Starts `dgrs probe <args>` in a new pty of 100 by 30.
    ///
    /// * `args` - the arguments after `probe`.
    fn start(args: &[&str]) -> Probe {
        let (mut master_fd, mut slave_fd) = (0, 0);
        // SAFETY: `openpty` fills the two descriptors; the null pointers ask for no name, settings or size.
        let result = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(result, 0, "open a pty");
        // SAFETY: both descriptors are new and owned by nobody else.
        let (master, slave) = unsafe {
            (
                OwnedFd::from_raw_fd(master_fd),
                OwnedFd::from_raw_fd(slave_fd),
            )
        };
        set_size(master.as_raw_fd(), 100, 30);
        let mut command = Command::new(env!("CARGO_BIN_EXE_dgrs"));
        command
            .arg("probe")
            .args(args)
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave));
        // SAFETY: only async-signal-safe calls (`setsid`, `ioctl`) run between fork and exec.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                // The slave is the child's standard input: make it the controlling terminal.
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let child = command.spawn().expect("start the probe");
        Probe {
            master,
            child,
            seen: Vec::new(),
        }
    }

    /// Reads what the probe printed, waiting up to `wait_ms` for it to start.
    ///
    /// * `wait_ms` - how long to wait for the first byte; 0 only looks.
    ///
    /// Returns whether anything was read.
    ///
    /// # Panics
    /// When the probe's side is closed.
    fn read_some(&mut self, wait_ms: i32) -> bool {
        let mut poll = libc::pollfd {
            fd: self.master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid `pollfd`.
        let ready = unsafe { libc::poll(&mut poll, 1, wait_ms) };
        if ready <= 0 {
            return false;
        }
        let mut buf = [0u8; 8192];
        // SAFETY: reads at most `buf.len()` bytes.
        let n = unsafe { libc::read(self.master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            self.seen.extend_from_slice(&buf[..n as usize]);
            return true;
        }
        if n == 0 {
            panic!(
                "the probe ended early; saw {:?}",
                String::from_utf8_lossy(&self.seen)
            );
        }
        false
    }

    /// Reads from the master until everything seen so far satisfies a check.
    ///
    /// * `what` - what is waited for, for the failure message.
    /// * `done` - the check, given everything seen so far.
    ///
    /// # Panics
    /// When the check does not pass in time; the message holds what was seen.
    fn until_with(&mut self, what: &str, done: impl Fn(&[u8]) -> bool) {
        let end = Instant::now() + STEP;
        loop {
            if done(&self.seen) {
                return;
            }
            let left = end.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "timed out waiting for {what}; saw {:?}",
                String::from_utf8_lossy(&self.seen)
            );
            self.read_some(left.as_millis().min(200) as i32);
        }
    }

    /// Reads from the master until the needle has been seen.
    ///
    /// * `needle` - the text to wait for.
    ///
    /// # Panics
    /// When it does not arrive in time; the message holds what was seen.
    fn until(&mut self, needle: &str) {
        self.until_with(&format!("{needle:?}"), |seen| {
            String::from_utf8_lossy(seen).contains(needle)
        });
    }

    /// Types a long input in small pieces and reads the probe's output in between. A probe that reports every read
    /// writes more than it reads, and the pty holds little: typing it all first, without reading, would stop both.
    ///
    /// * `bytes` - what to type.
    fn type_and_read(&mut self, bytes: &[u8]) {
        for piece in bytes.chunks(256) {
            self.type_in(piece);
            while self.read_some(0) {}
        }
    }

    /// Types bytes, as a keyboard would.
    ///
    /// * `bytes` - what to type.
    fn type_in(&self, bytes: &[u8]) {
        // SAFETY: writes `bytes.len()` bytes from a valid slice.
        let n = unsafe { libc::write(self.master.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
        assert_eq!(n as usize, bytes.len(), "type into the pty");
    }

    /// Waits for the probe to end.
    fn finish(&mut self) {
        let end = Instant::now() + STEP;
        while Instant::now() < end {
            if let Ok(Some(status)) = self.child.try_wait() {
                assert!(status.success(), "the probe ended with {status}");
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        panic!("the probe did not end");
    }
}

/// The probe prints its history, the ready line with the nonce, answers a request at once and ends on `quit`.
// TEST:probe[the_probe_answers_requests_in_a_terminal]
#[test]
fn the_probe_answers_requests_in_a_terminal() {
    let mut probe = Probe::start(&["history", "3", "--nonce", "n0nce"]);
    probe.until("dgr-probe/1 READY n0nce");
    let text = String::from_utf8_lossy(&probe.seen).into_owned();
    assert!(text.contains("H 00000000 ") && text.contains("H 00000002 "));
    assert!(!text.contains("H 00000003 "), "exactly three lines");
    // A request the shell would have run is ignored; a real one is answered.
    probe.type_in(b"ls -l\r");
    probe.type_in(b"ab12 7\r");
    probe.until("dgr-probe/1 R ab12 7");
    // The tty's own echo is off: what was typed never comes back by itself, only inside the reply line.
    let text = String::from_utf8_lossy(&probe.seen).replace("dgr-probe/1 R ab12 7", "");
    assert!(
        !text.contains("ab12 7") && !text.contains("ls -l"),
        "no echo of the typed lines: {text:?}"
    );
    probe.type_in(b"quit\r");
    probe.finish();
}

/// A window size change is reported once, in the protocol's own line.
// TEST:probe[the_probe_reports_a_new_size]
#[test]
fn the_probe_reports_a_new_size() {
    let mut probe = Probe::start(&["echo", "--nonce", "x"]);
    probe.until("dgr-probe/1 READY x");
    set_size(probe.master.as_raw_fd(), 120, 40);
    probe.until("dgr-probe/1 SIZE 120 40");
    probe.type_in(b"quit\r");
    probe.finish();
}

/// A flood prints numbered records and says how many it printed.
// TEST:probe[a_flood_says_how_many_it_printed]
#[test]
fn a_flood_says_how_many_it_printed() {
    let mut probe = Probe::start(&["flood", "1280", "--nonce", "f"]);
    probe.until("dgr-probe/1 READY f");
    let text = String::from_utf8_lossy(&probe.seen).into_owned();
    // 1280 bytes of 64-byte records (62 plus the line end) are 20 records.
    assert!(text.contains("dgr-probe/1 FLOOD-END 20"), "{text}");
    assert!(text.contains("F00000019") && !text.contains("F00000020"));
    probe.type_in(b"quit\r");
    probe.finish();
}

/// In `burst` mode the probe is quiet until a request names a size, then prints that flood and its end line, and
/// sends no reply; a second request starts a second flood that is numbered from 0 again.
// TEST:probe[burst_mode_floods_when_asked]
#[test]
fn burst_mode_floods_when_asked() {
    use dogr_shell_cli::probe::FloodCounter;

    let mut probe = Probe::start(&["burst", "--nonce", "u"]);
    probe.until("dgr-probe/1 READY u");
    let quiet = String::from_utf8_lossy(&probe.seen).into_owned();
    assert!(
        !quiet.contains("FLOOD-END") && !quiet.contains("F0000"),
        "{quiet}"
    );
    // 6400 bytes of 64-byte records are 100 records.
    probe.type_in(b"u 6400\r");
    probe.until("dgr-probe/1 FLOOD-END 100\r\n");
    let mut counter = FloodCounter::default();
    counter.feed(&probe.seen);
    assert_eq!(counter.count().seen, 100);
    assert_eq!(counter.count().breaks, 0);
    let text = String::from_utf8_lossy(&probe.seen).into_owned();
    assert!(
        !text.contains("dgr-probe/1 R "),
        "a burst has no reply: {text}"
    );
    // Another request, another flood, from record 0.
    probe.type_in(b"u 128\r");
    probe.until("dgr-probe/1 FLOOD-END 2\r\n");
    probe.type_in(b"quit\r");
    probe.finish();
}

/// In `tick` mode the probe prints a numbered record at the interval a request names, goes on answering requests
/// while it ticks, and `tick 0` stops it and says how many records it printed.
// TEST:probe[tick_mode_prints_records_on_a_schedule]
#[test]
fn tick_mode_prints_records_on_a_schedule() {
    use dogr_shell_cli::probe::RecordScan;

    let mut probe = Probe::start(&["tick", "--nonce", "t"]);
    probe.until("dgr-probe/1 READY t");
    let quiet = String::from_utf8_lossy(&probe.seen).into_owned();
    assert!(!quiet.contains("F0000"), "{quiet}");
    probe.type_in(b"tick 10\r");
    probe.until("F00000010");
    // A request typed while it ticks is answered, and the ticking goes on after it.
    probe.type_in(b"ab12 7\r");
    probe.until("dgr-probe/1 R ab12 7");
    probe.until("F00000030");
    probe.type_in(b"tick 0\r");
    probe.until("dgr-probe/1 FLOOD-END ");
    probe.until_with("the end line", |seen| {
        String::from_utf8_lossy(seen).contains("FLOOD-END ") && seen.ends_with(b"\r\n")
    });
    let text = String::from_utf8_lossy(&probe.seen).into_owned();
    let end: u64 = text
        .split("FLOOD-END ")
        .nth(1)
        .and_then(|rest| rest.trim().parse().ok())
        .expect("the end line says how many records there were");
    let mut scan = RecordScan::default();
    scan.feed(&probe.seen);
    let numbers = scan.numbers();
    assert_eq!(
        numbers.len() as u64,
        end,
        "the end line counts the records printed"
    );
    assert!(
        numbers.iter().enumerate().all(|(i, n)| *n == i as u64),
        "records are numbered from 0 with no gap: {numbers:?}"
    );
    // Stopped means stopped: nothing more arrives.
    std::thread::sleep(Duration::from_millis(100));
    while probe.read_some(0) {}
    let mut after = RecordScan::default();
    after.feed(&probe.seen);
    assert_eq!(after.numbers().len() as u64, end);
    probe.type_in(b"quit\r");
    probe.finish();
}

/// In `bytes` mode the probe reports every byte it is typed, exactly and in order, whatever the bytes are, and the
/// word `quit` is data there, not a command.
// TEST:probe[bytes_mode_reports_every_byte_and_ignores_quit]
#[test]
fn bytes_mode_reports_every_byte_and_ignores_quit() {
    use dogr_shell_cli::probe::{ByteReports, Verdict, judge};

    let mut probe = Probe::start(&["bytes", "--nonce", "b"]);
    probe.until("dgr-probe/1 READY b");
    let everything: Vec<u8> = (0..=255).collect();
    let parts: [&[u8]; 4] = [
        b"quit\r",
        &everything,
        b"\x1b[A\x00\x03\x04\x1a\r\n",
        &[b'x'; 10_000],
    ];
    let mut sent = Vec::new();
    for part in parts {
        probe.type_and_read(part);
        sent.extend_from_slice(part);
    }
    let reported = |seen: &[u8]| {
        let mut reports = ByteReports::default();
        reports.feed(seen);
        reports.got().len() >= sent.len()
    };
    probe.until_with("every typed byte to be reported", reported);
    let mut reports = ByteReports::default();
    reports.feed(&probe.seen);
    assert_eq!(reports.malformed(), 0);
    assert_eq!(judge(&sent, reports.got()), Verdict::Intact);
    // `quit` did not end it.
    assert!(
        probe.child.try_wait().unwrap().is_none(),
        "the probe ended on a typed quit"
    );
    // Only a window size line may come besides the reports, and none came here.
    let text = String::from_utf8_lossy(&probe.seen).into_owned();
    assert!(!text.contains("dgr-probe/1 R "), "no reply to a request");
    let _ = probe.child.kill();
    let _ = probe.child.wait();
}

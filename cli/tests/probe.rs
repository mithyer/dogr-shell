//! Runs the real probe program in a pseudo-terminal, the way a terminal backend runs it (design section 12.1).
//!
//! The test plays the terminal: it opens a pty pair, starts `dgr probe` on the slave side as a session leader with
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
    /// Starts `dgr probe <args>` in a new pty of 100 by 30.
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
        let mut command = Command::new(env!("CARGO_BIN_EXE_dgr"));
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

    /// Reads from the master until the needle has been seen.
    ///
    /// * `needle` - the text to wait for.
    ///
    /// # Panics
    /// When it does not arrive in time; the message holds what was seen.
    fn until(&mut self, needle: &str) {
        let end = Instant::now() + STEP;
        loop {
            if String::from_utf8_lossy(&self.seen).contains(needle) {
                return;
            }
            let left = end.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "timed out waiting for {needle:?}; saw {:?}",
                String::from_utf8_lossy(&self.seen)
            );
            let mut poll = libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid `pollfd`.
            let ready = unsafe { libc::poll(&mut poll, 1, left.as_millis().min(200) as i32) };
            if ready <= 0 {
                continue;
            }
            let mut buf = [0u8; 8192];
            // SAFETY: reads at most `buf.len()` bytes.
            let n =
                unsafe { libc::read(self.master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                self.seen.extend_from_slice(&buf[..n as usize]);
            } else if n == 0 {
                panic!(
                    "the probe ended early; saw {:?}",
                    String::from_utf8_lossy(&self.seen)
                );
            }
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

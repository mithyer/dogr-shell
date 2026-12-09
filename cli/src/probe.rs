//! The probe program (`dgr probe`, design section 12.1): a tiny deterministic program that runs inside the terminal
//! under test, and the protocol the benchmark speaks to it.
//!
//! The probe puts its terminal in raw mode with echo off, so that the tty's own echo is never mistaken for a program
//! response, prints what its mode asks for, and then answers requests until its input ends. Everything it prints is
//! generated data: no names, paths or user text, so a benchmark record can never carry any.
//!
//! **Protocol `dgr-probe/1`.** Every line the probe writes ends with `\r\n` (raw mode turns the terminal's own
//! translation off, so the bytes on the wire do not depend on it).
//!
//! | Direction | Line | Meaning |
//! |---|---|---|
//! | probe to client | `dgr-probe/1 READY <nonce>` | Raw mode is on and the mode's own output is finished. `<nonce>` is the one given on the command line. |
//! | probe to client | `H <8 digits> <fill>` | One line of `history N`; the digits count from 0. |
//! | probe to client | `F<8 digits><dots>` | One 62-byte record of `flood N`, then `\r\n`; the digits count from 0. |
//! | probe to client | `dgr-probe/1 FLOOD-END <count>` | The flood printed `<count>` records. |
//! | client to probe | `<request nonce> <sequence>\r` | A request: 1 to 32 letters or digits, a space, a decimal number. Other lines are ignored. |
//! | probe to client | `dgr-probe/1 R <request nonce> <sequence>` | The reply to a request, written at once. |
//! | probe to client | `dgr-probe/1 SIZE <columns> <rows>` | Written after every window size change the probe notices (`SIGWINCH`). |
//!
//! A line `quit\r` ends the probe. The protocol version is part of every benchmark record.

use std::fmt::Write as _;

/// The protocol name and version; part of every benchmark record (`config.probe`).
pub const VERSION: &str = "dgr-probe/1";

/// What the probe prints before it serves requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Nothing.
    Echo,
    /// This many numbered lines (so the terminal has history).
    History(usize),
    /// This many bytes of numbered fixed-size records (so gaps are detectable).
    Flood(usize),
}

/// The size of one flood record in bytes, without its line end.
pub const FLOOD_RECORD: usize = 62;

/// Builds the line the probe prints when it is ready.
///
/// * `nonce` - the run's nonce, as given on the command line.
pub fn ready_line(nonce: &str) -> String {
    format!("{VERSION} READY {nonce}\r\n")
}

/// Builds the reply to a request.
///
/// * `request_nonce` - the nonce of the request.
/// * `sequence` - the sequence number of the request.
pub fn reply_line(request_nonce: &str, sequence: u64) -> String {
    format!("{VERSION} R {request_nonce} {sequence}\r\n")
}

/// Builds the line that reports a window size.
///
/// * `cols` - columns.
/// * `rows` - rows.
pub fn size_line(cols: u16, rows: u16) -> String {
    format!("{VERSION} SIZE {cols} {rows}\r\n")
}

/// The text a scanner looks for to see a reply (without the line end).
///
/// * `request_nonce` - the nonce of the request.
/// * `sequence` - the sequence number of the request.
pub fn reply_marker(request_nonce: &str, sequence: u64) -> String {
    format!("{VERSION} R {request_nonce} {sequence}")
}

/// The text a scanner looks for to see the probe is ready.
///
/// * `nonce` - the run's nonce.
pub fn ready_marker(nonce: &str) -> String {
    format!("{VERSION} READY {nonce}")
}

/// The text a scanner looks for to see a window size report.
///
/// * `cols` - columns.
/// * `rows` - rows.
pub fn size_marker(cols: u16, rows: u16) -> String {
    format!("{VERSION} SIZE {cols} {rows}")
}

/// Builds the bytes of one request, as a keyboard would send them.
///
/// * `request_nonce` - 1 to 32 letters or digits.
/// * `sequence` - the sequence number.
pub fn request_bytes(request_nonce: &str, sequence: u64) -> Vec<u8> {
    format!("{request_nonce} {sequence}\r").into_bytes()
}

/// What one line sent to the probe means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// A request to answer.
    Echo {
        /// The request's nonce.
        nonce: String,
        /// The request's sequence number.
        sequence: u64,
    },
    /// The line `quit`.
    Quit,
    /// Anything else (the shell's own typed line, for one): ignored.
    Ignored,
}

/// Reads one line (without its terminator) the way the probe does.
///
/// * `line` - the bytes between two terminators.
pub fn parse_request(line: &[u8]) -> Request {
    let Ok(text) = std::str::from_utf8(line) else {
        return Request::Ignored;
    };
    let text = text.trim();
    if text == "quit" {
        return Request::Quit;
    }
    let mut parts = text.split(' ');
    let (Some(nonce), Some(sequence), None) = (parts.next(), parts.next(), parts.next()) else {
        return Request::Ignored;
    };
    let nonce_ok =
        (1..=32).contains(&nonce.len()) && nonce.bytes().all(|b| b.is_ascii_alphanumeric());
    match sequence.parse::<u64>() {
        Ok(sequence) if nonce_ok => Request::Echo {
            nonce: nonce.to_owned(),
            sequence,
        },
        _ => Request::Ignored,
    }
}

/// Splits the bytes received so far into complete lines and what is left over.
///
/// * `pending` - the bytes not yet part of a line; complete lines are removed from the front.
/// * `new` - the bytes that just arrived.
///
/// Returns the lines (a line ends at `\r` or `\n`; empty lines are dropped).
pub fn take_lines(pending: &mut Vec<u8>, new: &[u8]) -> Vec<Vec<u8>> {
    pending.extend_from_slice(new);
    let mut lines = Vec::new();
    let mut start = 0;
    for (i, byte) in pending.iter().enumerate() {
        if *byte == b'\r' || *byte == b'\n' {
            if i > start {
                lines.push(pending[start..i].to_vec());
            }
            start = i + 1;
        }
    }
    pending.drain(..start);
    // A line that never ends must not grow without bound.
    if pending.len() > 4096 {
        pending.clear();
    }
    lines
}

/// Builds one line of `history N`.
///
/// * `index` - the line's number, counted from 0.
pub fn history_line(index: usize) -> String {
    let mut line = String::with_capacity(52);
    let _ = write!(line, "H {index:08} ");
    line.push_str("the quick brown fox jumps over a lazy dog");
    line.push_str("\r\n");
    line
}

/// Builds one record of `flood N`, with its line end.
///
/// * `index` - the record's number, counted from 0.
pub fn flood_record(index: usize) -> String {
    let mut record = format!("F{index:08}");
    while record.len() < FLOOD_RECORD {
        record.push('.');
    }
    record.push_str("\r\n");
    record
}

/// Finds the first occurrence of `needle` in `haystack`.
///
/// * `haystack` - the bytes to search.
/// * `needle` - the bytes to look for; empty never matches.
///
/// Returns the offset of the first byte of the match.
pub fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// What the flood reported and what a reader of its output counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FloodCount {
    /// Distinct records seen.
    pub seen: u64,
    /// Records whose number was not the one after the previous record's (a gap or a repeat).
    pub breaks: u64,
}

/// Counts flood records in a stream of output, so a benchmark can tell what was delivered from what was generated.
///
/// Feed it the output bytes in order; records may be split over any number of chunks.
#[derive(Debug, Default)]
pub struct FloodCounter {
    /// The bytes of an unfinished record.
    partial: Vec<u8>,
    /// The number of the last record seen.
    last: Option<u64>,
    /// What has been counted.
    count: FloodCount,
}

impl FloodCounter {
    /// Takes in output bytes.
    ///
    /// * `bytes` - the next chunk of the stream.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.partial.extend_from_slice(bytes);
        let mut start = 0;
        let mut i = 0;
        while i < self.partial.len() {
            if self.partial[i] == b'\n' {
                self.take(start, i);
                start = i + 1;
            }
            i += 1;
        }
        self.partial.drain(..start);
        if self.partial.len() > 4096 {
            self.partial.clear();
        }
    }

    /// Looks at one finished line of the buffer.
    fn take(&mut self, start: usize, end: usize) {
        let line = &self.partial[start..end];
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.len() != FLOOD_RECORD || line[0] != b'F' {
            return;
        }
        let Some(number) = std::str::from_utf8(&line[1..9])
            .ok()
            .and_then(|digits| digits.parse::<u64>().ok())
        else {
            return;
        };
        if self.last.is_some_and(|last| last + 1 != number) {
            self.count.breaks += 1;
        }
        self.last = Some(number);
        self.count.seen += 1;
    }

    /// What has been counted so far.
    pub fn count(&self) -> FloodCount {
        self.count
    }
}

#[cfg(unix)]
pub use run::run;

/// The probe process itself (Unix: it needs a terminal, raw mode and the window size).
#[cfg(unix)]
mod run {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{
        FLOOD_RECORD, Mode, Request, flood_record, history_line, parse_request, ready_line,
        reply_line, size_line, take_lines,
    };

    /// Set by the `SIGWINCH` handler; read by the main loop.
    static RESIZED: AtomicBool = AtomicBool::new(false);

    /// The signal handler: only sets a flag, which is all a handler may safely do.
    extern "C" fn on_resize(_signal: libc::c_int) {
        RESIZED.store(true, Ordering::SeqCst);
    }

    /// Puts the terminal back as it was when dropped.
    struct RawMode {
        /// The settings before raw mode.
        saved: libc::termios,
    }

    impl RawMode {
        /// Switches standard input's terminal to raw mode.
        ///
        /// Returns `None` when standard input is not a terminal.
        fn enter() -> Option<RawMode> {
            // SAFETY: `termios` is plain data; `tcgetattr` fills it, and both calls only use file descriptor 0.
            unsafe {
                let mut saved: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(0, &mut saved) != 0 {
                    return None;
                }
                let mut raw = saved;
                libc::cfmakeraw(&mut raw);
                // `read` returns as soon as one byte is there.
                raw.c_cc[libc::VMIN] = 1;
                raw.c_cc[libc::VTIME] = 0;
                if libc::tcsetattr(0, libc::TCSANOW, &raw) != 0 {
                    return None;
                }
                Some(RawMode { saved })
            }
        }
    }

    impl Drop for RawMode {
        fn drop(&mut self) {
            // SAFETY: restores the settings read in `enter`.
            unsafe {
                libc::tcsetattr(0, libc::TCSANOW, &self.saved);
            }
        }
    }

    /// Reads the window size of standard output's terminal.
    fn window_size() -> Option<(u16, u16)> {
        // SAFETY: `winsize` is plain data and `ioctl(TIOCGWINSZ)` fills it.
        unsafe {
            let mut size: libc::winsize = std::mem::zeroed();
            if libc::ioctl(1, libc::TIOCGWINSZ, &mut size) != 0
                || size.ws_col == 0
                || size.ws_row == 0
            {
                return None;
            }
            Some((size.ws_col, size.ws_row))
        }
    }

    /// Installs the `SIGWINCH` handler without `SA_RESTART`, so a blocked `read` returns and the loop can look.
    fn watch_resizes() {
        // SAFETY: the handler only stores into an atomic.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_resize as extern "C" fn(libc::c_int) as usize;
            libc::sigemptyset(&mut action.sa_mask);
            action.sa_flags = 0;
            libc::sigaction(libc::SIGWINCH, &action, std::ptr::null_mut());
        }
    }

    /// Writes bytes to standard output and flushes them at once.
    fn emit(out: &mut std::io::Stdout, text: &str) -> std::io::Result<()> {
        out.write_all(text.as_bytes())?;
        out.flush()
    }

    /// Runs the probe until its input ends or it is told to quit.
    ///
    /// * `mode` - what to print before serving requests.
    /// * `nonce` - the run's nonce, repeated in the ready line.
    ///
    /// Returns an error text when the terminal cannot be set up or written to.
    // TEST:probe[the_probe_answers_requests_in_a_terminal, the_probe_reports_a_new_size]
    pub fn run(mode: Mode, nonce: &str) -> Result<(), String> {
        let _raw = RawMode::enter().ok_or("standard input is not a terminal")?;
        watch_resizes();
        let mut out = std::io::stdout();
        let io = |e: std::io::Error| format!("cannot write: {}", e.kind());
        match mode {
            Mode::Echo => {}
            Mode::History(lines) => {
                // Written in chunks so a large history does not build one huge string.
                let mut chunk = String::new();
                for i in 0..lines {
                    chunk.push_str(&history_line(i));
                    if chunk.len() > 32 * 1024 {
                        emit(&mut out, &chunk).map_err(io)?;
                        chunk.clear();
                    }
                }
                emit(&mut out, &chunk).map_err(io)?;
            }
            Mode::Flood(bytes) => {
                let records = bytes / (FLOOD_RECORD + 2);
                let mut chunk = String::new();
                for i in 0..records {
                    chunk.push_str(&flood_record(i));
                    if chunk.len() > 32 * 1024 {
                        emit(&mut out, &chunk).map_err(io)?;
                        chunk.clear();
                    }
                }
                chunk.push_str(&format!("{} FLOOD-END {records}\r\n", super::VERSION));
                emit(&mut out, &chunk).map_err(io)?;
            }
        }
        emit(&mut out, &ready_line(nonce)).map_err(io)?;
        let mut pending = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            if RESIZED.swap(false, Ordering::SeqCst)
                && let Some((cols, rows)) = window_size()
            {
                emit(&mut out, &size_line(cols, rows)).map_err(io)?;
            }
            // SAFETY: reads at most `buf.len()` bytes into `buf` from file descriptor 0.
            let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
            if n == 0 {
                return Ok(());
            }
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err("cannot read the terminal".to_owned());
            }
            for line in take_lines(&mut pending, &buf[..n as usize]) {
                match parse_request(&line) {
                    Request::Echo { nonce, sequence } => {
                        emit(&mut out, &reply_line(&nonce, sequence)).map_err(io)?;
                    }
                    Request::Quit => return Ok(()),
                    Request::Ignored => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Requests are read strictly; other lines are ignored.
    // TEST:probe[requests_are_read_strictly]
    #[test]
    fn requests_are_read_strictly() {
        assert_eq!(
            parse_request(b"ab12 7"),
            Request::Echo {
                nonce: "ab12".into(),
                sequence: 7
            }
        );
        assert_eq!(parse_request(b"quit"), Request::Quit);
        for bad in [
            &b""[..],
            b"ab12",
            b"ab12 x",
            b"ab12 7 8",
            b"a-b 1",
            b"exec '/x/dgr' probe echo",
            &[0xff, 0xfe],
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 1",
        ] {
            assert_eq!(parse_request(bad), Request::Ignored, "{bad:?}");
        }
    }

    /// Lines are cut at either terminator, split reads join, and a runaway line is dropped.
    // TEST:probe[lines_are_cut_at_either_terminator]
    #[test]
    fn lines_are_cut_at_either_terminator() {
        let mut pending = Vec::new();
        assert!(take_lines(&mut pending, b"ab12 ").is_empty());
        let lines = take_lines(&mut pending, b"7\rcd 8\n\r\nrest");
        assert_eq!(lines, vec![b"ab12 7".to_vec(), b"cd 8".to_vec()]);
        assert_eq!(pending, b"rest");
        assert!(take_lines(&mut pending, &vec![b'x'; 5000]).is_empty());
        assert!(pending.is_empty());
    }

    /// The text the probe prints is what the scanner markers look for.
    // TEST:probe[markers_match_the_lines]
    #[test]
    fn markers_match_the_lines() {
        assert!(reply_line("ab", 3).contains(&reply_marker("ab", 3)));
        assert!(ready_line("n1").contains(&ready_marker("n1")));
        assert!(size_line(80, 24).contains(&size_marker(80, 24)));
        // A marker is a prefix of the line, so a size of 80 by 2 must not be found in 80 by 24 by accident: the
        // scanner adds the line end when it matters.
        assert_eq!(size_marker(80, 2), "dgr-probe/1 SIZE 80 2");
        assert_eq!(request_bytes("ab", 3), b"ab 3\r");
        assert_eq!(find(b"xxabcxx", b"abc"), Some(2));
        assert_eq!(find(b"xx", b"abc"), None);
        assert_eq!(find(b"xx", b""), None);
    }

    /// The flood counter sees every record, however the stream is cut, and notices gaps.
    // TEST:probe[the_flood_counter_sees_gaps]
    #[test]
    fn the_flood_counter_sees_gaps() {
        let mut whole = String::new();
        for i in 0..5 {
            whole.push_str(&flood_record(i));
        }
        assert_eq!(flood_record(0).len(), FLOOD_RECORD + 2);
        let mut counter = FloodCounter::default();
        for chunk in whole.as_bytes().chunks(7) {
            counter.feed(chunk);
        }
        assert_eq!(counter.count(), FloodCount { seen: 5, breaks: 0 });
        let mut gappy = FloodCounter::default();
        for i in [0, 1, 3, 4] {
            gappy.feed(flood_record(i).as_bytes());
        }
        assert_eq!(gappy.count(), FloodCount { seen: 4, breaks: 1 });
    }

    /// History lines are numbered and fixed in size.
    // TEST:probe[history_lines_are_numbered]
    #[test]
    fn history_lines_are_numbered() {
        assert!(history_line(7).starts_with("H 00000007 "));
        assert_eq!(history_line(1).len(), history_line(99_999).len());
    }
}

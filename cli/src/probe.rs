//! The probe program (`dgrs probe`, design section 12.1): a tiny deterministic program that runs inside the terminal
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
//! | client to probe | `<request nonce> <bytes>\r` | `burst` mode only: the number is a size, not a sequence. The probe prints that many bytes (at most 1 GiB) of flood records, as `flood N` does, then the `FLOOD-END` line, and sends no `R` reply. |
//! | client to probe | `tick <ms>\r` | `tick` mode only (the word `tick` is not a usable request nonce): starts one numbered flood record every `<ms>` milliseconds (1 to 60000), numbered from 0 on, and `tick 0` stops it and prints the `FLOOD-END` line with the number of records printed so far. Requests are answered while it ticks. |
//! | client to probe | `<request nonce> <sequence>\r` | A request: 1 to 32 letters or digits, a space, a decimal number. Other lines are ignored. |
//! | probe to client | `dgr-probe/1 R <request nonce> <sequence>` | The reply to a request, written at once. |
//! | probe to client | `dgr-probe/1 SIZE <columns> <rows>` | Written after every window size change the probe notices (`SIGWINCH`). |
//! | probe to client | `dgr-probe/1 B <total> <hex>` | `bytes` mode only: one read of the probe's input. `<hex>` is the bytes of that read as lowercase hex pairs, `<total>` is the number of bytes read so far including this read. |
//!
//! A line `quit\r` ends the probe, except in `bytes` mode, where the input is data and nothing in it is a command: that
//! mode ends when its input ends. The protocol version is part of every benchmark record; a mode that is added without
//! changing what the other modes print (as `bytes` was) does not change it.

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
    /// Nothing first; then every read of the input is reported as hex, so a benchmark can compare what arrived with
    /// what it sent (the `input_integrity` scenario).
    Bytes,
    /// Nothing first; then a request prints a flood of the size the request names, so a benchmark can attach first
    /// and start the flood afterwards (the `flood` scenario).
    Burst,
    /// Nothing first; then `tick <ms>` prints one numbered record every so many milliseconds until `tick 0`, and
    /// requests are still answered, so a benchmark can cut the connection while output flows (the `reconnect`
    /// scenario).
    Tick,
}

/// The longest interval a `tick` request may ask for, in milliseconds.
pub const TICK_LIMIT_MS: u64 = 60_000;

/// The most bytes one `burst` request may ask for, so a stray line cannot start a flood that never ends.
pub const BURST_LIMIT: u64 = 1 << 30;

/// The size of one flood record in bytes, without its line end.
pub const FLOOD_RECORD: usize = 62;

/// How many records a flood of the given size has (the probe prints whole records only).
///
/// * `bytes` - the size asked for.
// TEST:probe[a_flood_says_how_many_it_printed]
pub fn flood_records(bytes: usize) -> usize {
    bytes / (FLOOD_RECORD + 2)
}

/// The text of the line that ends a flood of `records` records, without its line end.
///
/// * `records` - how many records the flood had.
// TEST:probe[a_flood_says_how_many_it_printed]
pub fn flood_end_marker(records: usize) -> String {
    format!("{VERSION} FLOOD-END {records}")
}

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

/// Builds the bytes of a `tick` request, as a keyboard would send them.
///
/// * `interval_ms` - the interval between records in milliseconds; 0 stops the ticking.
pub fn tick_bytes(interval_ms: u64) -> Vec<u8> {
    format!("tick {interval_ms}\r").into_bytes()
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
    /// The line `tick <ms>`: start (or, with 0, stop) printing a record every `<ms>` milliseconds.
    Tick {
        /// The interval; 0 stops.
        interval_ms: u64,
    },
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
        // `tick` is a word of the protocol, never a nonce (a nonce is random hex).
        Ok(interval_ms) if nonce == "tick" && interval_ms <= TICK_LIMIT_MS => {
            Request::Tick { interval_ms }
        }
        Ok(_) if nonce == "tick" => Request::Ignored,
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
    /// Records seen (one that comes twice counts twice, and also counts as a break).
    pub seen: u64,
    /// Records whose number was not the one after the previous record's (a gap or a repeat).
    pub breaks: u64,
    /// How many records the probe says it printed, once its end line has been read as a whole line.
    pub end: Option<u64>,
    /// The number of the first record seen (not 0 when the start of the burst never came).
    pub first: Option<u64>,
    /// The number of the last record seen (not the last one printed when the tail of the burst never came).
    pub last: Option<u64>,
    /// The first break as `(the record before it, the record after it)`.
    pub first_break: Option<(u64, u64)>,
    /// The latest break, in the same form; it equals `first_break` when there was one break.
    pub last_break: Option<(u64, u64)>,
}

/// The start of the line that ends a flood; the number of records follows.
const FLOOD_END_PREFIX: &str = "dgr-probe/1 FLOOD-END ";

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
        if let Some(number) = line.strip_prefix(FLOOD_END_PREFIX.as_bytes()) {
            // Read as a whole line, so a cut or repainted end line is not taken for it.
            self.count.end = std::str::from_utf8(number)
                .ok()
                .and_then(|digits| digits.parse::<u64>().ok());
            return;
        }
        if line.len() != FLOOD_RECORD || line[0] != b'F' {
            return;
        }
        let Some(number) = std::str::from_utf8(&line[1..9])
            .ok()
            .and_then(|digits| digits.parse::<u64>().ok())
        else {
            return;
        };
        if let Some(last) = self.last.filter(|last| last + 1 != number) {
            self.count.breaks += 1;
            self.count.first_break.get_or_insert((last, number));
            self.count.last_break = Some((last, number));
        }
        self.last = Some(number);
        self.count.first.get_or_insert(number);
        self.count.last = Some(number);
        self.count.seen += 1;
    }

    /// What has been counted so far.
    pub fn count(&self) -> FloodCount {
        self.count
    }
}

/// What a stretch of bytes holds at one position when it starts with `F`.
enum RecordAt {
    /// A whole record, with its number.
    Whole(u64),
    /// So far a record, but the bytes end before it is complete.
    Partial,
    /// Not a record.
    No,
}

/// Reads the bytes at a position that starts with `F` as a flood record.
///
/// * `bytes` - the bytes from the `F` on.
fn record_at(bytes: &[u8]) -> RecordAt {
    let digits_end = bytes.len().min(9);
    if !bytes[1..digits_end].iter().all(u8::is_ascii_digit) {
        return RecordAt::No;
    }
    if bytes.len() > 9 {
        let fill_end = bytes.len().min(FLOOD_RECORD);
        if !bytes[9..fill_end].iter().all(|&b| b == b'.') {
            return RecordAt::No;
        }
    }
    if bytes.len() < FLOOD_RECORD {
        return RecordAt::Partial;
    }
    match std::str::from_utf8(&bytes[1..9])
        .ok()
        .and_then(|digits| digits.parse::<u64>().ok())
    {
        Some(number) => RecordAt::Whole(number),
        None => RecordAt::No,
    }
}

/// Finds numbered flood records anywhere in a stream of bytes, whatever surrounds them.
///
/// [`FloodCounter`] needs each record to be a line of its own. A restore snapshot or a repaint of the screen puts
/// the same 62 characters between cursor moves and colour codes instead, so this scanner looks for the record itself
/// (`F`, eight digits, and dots up to 62 bytes) at any position, however the bytes are cut into chunks. It needs
/// records that were not wrapped by the terminal, so the terminal must be at least 64 columns wide.
// TEST:probe[a_record_scan_finds_records_anywhere]
#[derive(Debug, Default, Clone)]
pub struct RecordScan {
    /// The end of the last chunk when it may be the start of a record (at most 61 bytes).
    tail: Vec<u8>,
    /// The numbers found, in the order they were found; a record that comes twice is listed twice.
    found: Vec<u64>,
}

impl RecordScan {
    /// Takes in the next bytes of the stream.
    ///
    /// * `bytes` - the next chunk.
    pub fn feed(&mut self, bytes: &[u8]) {
        let mut buf = std::mem::take(&mut self.tail);
        buf.extend_from_slice(bytes);
        let mut i = 0;
        while let Some(offset) = buf[i..].iter().position(|&b| b == b'F') {
            i += offset;
            match record_at(&buf[i..]) {
                RecordAt::Whole(number) => {
                    self.found.push(number);
                    i += FLOOD_RECORD;
                }
                RecordAt::Partial => {
                    // It may complete with the next chunk.
                    self.tail = buf[i..].to_vec();
                    return;
                }
                RecordAt::No => i += 1,
            }
        }
    }

    /// The numbers found so far, in the order they came.
    pub fn numbers(&self) -> &[u64] {
        &self.found
    }
}

/// What a report line of `bytes` mode starts with.
const BYTES_PREFIX: &str = "dgr-probe/1 B ";

/// The most an unfinished line may hold before the reader of reports gives it up. The longest real report is one read
/// of 4096 bytes, which is about 8.2 KB of text.
const BYTES_LINE_LIMIT: usize = 16 * 1024;

/// Builds the report of one read in `bytes` mode, with its line end.
///
/// * `total` - the bytes read so far, including this read.
/// * `bytes` - what this read returned.
// TEST:probe[a_report_line_reads_back]
pub fn bytes_line(total: u64, bytes: &[u8]) -> String {
    let mut line = String::with_capacity(BYTES_PREFIX.len() + 24 + bytes.len() * 2);
    let _ = write!(line, "{BYTES_PREFIX}{total} ");
    for byte in bytes {
        let _ = write!(line, "{byte:02x}");
    }
    line.push_str("\r\n");
    line
}

/// One hex digit's value (lowercase only, as the probe writes it).
fn nibble(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    }
}

/// Reads lowercase hex pairs.
///
/// * `text` - the hex digits.
///
/// Returns the bytes, or `None` when the length is odd or a character is not a lowercase hex digit.
fn unhex(text: &[u8]) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    text.chunks(2)
        .map(|pair| Some(nibble(pair[0])? << 4 | nibble(pair[1])?))
        .collect()
}

/// Collects what the probe in `bytes` mode reports, so a benchmark can compare it with what it sent.
///
/// Feed it the output bytes in order, cut anywhere. Only lines of the report form count, and a report whose running
/// total does not follow from the one before it is refused and counted: a damaged report (output lost or changed on
/// the way back) must not be mistaken for input that was lost or changed on the way in.
// TEST:probe[reports_are_collected_across_chunks, a_damaged_report_is_refused_and_counted]
#[derive(Debug, Default)]
pub struct ByteReports {
    /// The bytes of an unfinished line.
    partial: Vec<u8>,
    /// The input bytes reported since the last [`clear`](ByteReports::clear).
    got: Vec<u8>,
    /// The running total of the last report taken in (since the probe started).
    total: u64,
    /// Report lines that could not be used since the last clear.
    malformed: u32,
}

impl ByteReports {
    /// Takes in output bytes.
    ///
    /// * `bytes` - the next chunk of the stream.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.partial.extend_from_slice(bytes);
        let mut start = 0;
        while let Some(offset) = self.partial[start..].iter().position(|b| *b == b'\n') {
            let end = start + offset;
            let line = self.partial[start..end].to_vec();
            start = end + 1;
            self.take(&line);
        }
        self.partial.drain(..start);
        // A line that never ends must not grow without bound; it only counts as damage when it was a report.
        if self.partial.len() > BYTES_LINE_LIMIT {
            if find(&self.partial, BYTES_PREFIX.as_bytes()).is_some() {
                self.malformed += 1;
            }
            self.partial.clear();
        }
    }

    /// Looks at one finished line.
    fn take(&mut self, line: &[u8]) {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        // Anything before the prefix on the same line is the terminal's own business (a repaint, a cursor move).
        let Some(at) = find(line, BYTES_PREFIX.as_bytes()) else {
            return;
        };
        let parsed = std::str::from_utf8(&line[at + BYTES_PREFIX.len()..])
            .ok()
            .and_then(|fields| fields.split_once(' '))
            .and_then(|(total, hex)| Some((total.parse::<u64>().ok()?, unhex(hex.as_bytes())?)));
        match parsed {
            Some((total, bytes)) if total == self.total + bytes.len() as u64 => {
                self.total = total;
                self.got.extend_from_slice(&bytes);
            }
            // A well-formed report that does not follow on: one before it was lost. The total is taken over so
            // that the next report can follow on again, but its bytes are not trusted.
            Some((total, _)) => {
                self.malformed += 1;
                self.total = total;
            }
            None => self.malformed += 1,
        }
    }

    /// The input bytes reported since the last [`clear`](ByteReports::clear), in order.
    pub fn got(&self) -> &[u8] {
        &self.got
    }

    /// How many report lines could not be used (cut off, not hex, or not following on) since the last
    /// [`clear`](ByteReports::clear).
    pub fn malformed(&self) -> u32 {
        self.malformed
    }

    /// Starts a new sample: forgets the bytes and the damage of the one that is over. The running total is kept,
    /// because it counts from the start of the probe, and so is an unfinished line.
    pub fn clear(&mut self) {
        self.got.clear();
        self.malformed = 0;
    }
}

/// What the bytes a probe reported say about the bytes that were sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Exactly the bytes that were sent, nothing more.
    Intact,
    /// Everything received so far is right, but there is less than was sent.
    Short {
        /// How many bytes arrived.
        received: usize,
    },
    /// A byte differs from the one that was sent.
    Altered {
        /// The offset of the first byte that differs.
        first_diff: usize,
    },
    /// Everything that was sent arrived, and more followed.
    Extra {
        /// How many bytes came after.
        extra: usize,
    },
}

/// Compares what was sent with what the probe reported.
///
/// * `sent` - the bytes that were sent, in order.
/// * `got` - the bytes the probe reported so far.
// TEST:probe[the_verdict_names_what_went_wrong]
pub fn judge(sent: &[u8], got: &[u8]) -> Verdict {
    let common = sent.iter().zip(got).take_while(|(a, b)| a == b).count();
    if common < sent.len().min(got.len()) {
        Verdict::Altered { first_diff: common }
    } else if got.len() < sent.len() {
        Verdict::Short {
            received: got.len(),
        }
    } else if got.len() > sent.len() {
        Verdict::Extra {
            extra: got.len() - sent.len(),
        }
    } else {
        Verdict::Intact
    }
}

#[cfg(unix)]
pub use run::run;

/// The probe process itself (Unix: it needs a terminal, raw mode and the window size).
#[cfg(unix)]
mod run {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use super::{
        BURST_LIMIT, Mode, Request, bytes_line, flood_end_marker, flood_record, flood_records,
        history_line, parse_request, ready_line, reply_line, size_line, take_lines,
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

    /// The schedule of `tick` mode: record number `k` since the start is due at `start + k * interval`.
    struct Ticking {
        /// When the schedule started (the first record is due at once).
        start: Instant,
        /// The time between records.
        interval: Duration,
        /// How many records of this schedule were printed.
        printed: u64,
    }

    impl Ticking {
        /// How many records are due now and not yet printed (at most 1000 at a time, so a process that was held
        /// up does not print one huge burst; the next turn catches up).
        fn due(&self) -> u64 {
            let elapsed = self.start.elapsed().as_micros();
            let target = elapsed / self.interval.as_micros().max(1) + 1;
            (target as u64).saturating_sub(self.printed).min(1000)
        }

        /// How long to wait for input before the next record is due, in whole milliseconds rounded up.
        fn wait_ms(&self) -> i32 {
            let next = self.interval * u32::try_from(self.printed).unwrap_or(u32::MAX);
            let left = (self.start + next).saturating_duration_since(Instant::now());
            i32::try_from(left.as_micros().div_ceil(1000)).unwrap_or(i32::MAX)
        }
    }

    /// Waits until standard input can be read, or the time is up.
    ///
    /// * `timeout_ms` - the longest to wait.
    ///
    /// Returns whether input is there (also an end of input or an error, which `read` then reports); a signal or the
    /// end of the wait is `false`.
    fn input_ready(timeout_ms: i32) -> bool {
        let mut poll = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid `pollfd` on file descriptor 0.
        unsafe { libc::poll(&mut poll, 1, timeout_ms) > 0 }
    }

    /// Writes bytes to standard output and flushes them at once.
    fn emit(out: &mut std::io::Stdout, text: &str) -> std::io::Result<()> {
        out.write_all(text.as_bytes())?;
        out.flush()
    }

    /// Prints a flood: whole records numbered from 0, then the line that says how many there were.
    ///
    /// * `out` - where to write.
    /// * `bytes` - the size asked for; the flood has `flood_records(bytes)` records of 64 bytes each.
    // TEST:probe[a_flood_says_how_many_it_printed]
    fn write_flood(out: &mut std::io::Stdout, bytes: usize) -> std::io::Result<()> {
        let records = flood_records(bytes);
        // Written in chunks so a large flood does not build one huge string.
        let mut chunk = String::new();
        for i in 0..records {
            chunk.push_str(&flood_record(i));
            if chunk.len() > 32 * 1024 {
                emit(out, &chunk)?;
                chunk.clear();
            }
        }
        chunk.push_str(&format!("{}\r\n", flood_end_marker(records)));
        emit(out, &chunk)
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
            Mode::Echo | Mode::Bytes | Mode::Burst | Mode::Tick => {}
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
            Mode::Flood(bytes) => write_flood(&mut out, bytes).map_err(io)?,
        }
        emit(&mut out, &ready_line(nonce)).map_err(io)?;
        let mut pending = Vec::new();
        let mut buf = [0u8; 4096];
        // The bytes read so far; only `bytes` mode reports it.
        let mut total = 0u64;
        // `tick` mode: the running schedule, and how many records were printed in all (the next record's number).
        let mut ticking: Option<Ticking> = None;
        let mut ticked = 0usize;
        loop {
            if RESIZED.swap(false, Ordering::SeqCst)
                && let Some((cols, rows)) = window_size()
            {
                emit(&mut out, &size_line(cols, rows)).map_err(io)?;
            }
            if let Some(schedule) = ticking.as_mut() {
                // Due records go out first, so input that never stops cannot starve the ticking.
                let due = schedule.due();
                if due > 0 {
                    let mut chunk = String::new();
                    for _ in 0..due {
                        chunk.push_str(&flood_record(ticked));
                        ticked += 1;
                    }
                    schedule.printed += due;
                    emit(&mut out, &chunk).map_err(io)?;
                }
                // Then wait for input only until the next record is due.
                if !input_ready(schedule.wait_ms()) {
                    continue;
                }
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
            if mode == Mode::Bytes {
                // Every read is reported as it came and nothing in it is a command, not even `quit`: the bytes are
                // the data under test, and a read may end anywhere (a character or a sequence cut in two stays cut).
                total += n as u64;
                emit(&mut out, &bytes_line(total, &buf[..n as usize])).map_err(io)?;
                continue;
            }
            for line in take_lines(&mut pending, &buf[..n as usize]) {
                match parse_request(&line) {
                    // In `burst` mode the number of a request is a size, and the answer is the flood itself.
                    Request::Echo { sequence, .. } if mode == Mode::Burst => {
                        let bytes =
                            usize::try_from(sequence.min(BURST_LIMIT)).unwrap_or(usize::MAX);
                        write_flood(&mut out, bytes).map_err(io)?;
                    }
                    Request::Echo { nonce, sequence } => {
                        emit(&mut out, &reply_line(&nonce, sequence)).map_err(io)?;
                    }
                    Request::Quit => return Ok(()),
                    Request::Tick { interval_ms } if mode == Mode::Tick => {
                        if interval_ms == 0 {
                            ticking = None;
                            emit(&mut out, &format!("{}\r\n", flood_end_marker(ticked)))
                                .map_err(io)?;
                        } else {
                            ticking = Some(Ticking {
                                start: Instant::now(),
                                interval: Duration::from_millis(interval_ms),
                                printed: 0,
                            });
                        }
                    }
                    Request::Tick { .. } | Request::Ignored => {}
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
        // `tick` is a word of the protocol with its own meaning, and a number outside its range is nothing.
        assert_eq!(parse_request(b"tick 10"), Request::Tick { interval_ms: 10 });
        assert_eq!(parse_request(b"tick 0"), Request::Tick { interval_ms: 0 });
        assert_eq!(parse_request(b"tick 60001"), Request::Ignored);
        assert_eq!(parse_request(b"tick"), Request::Ignored);
        assert_eq!(tick_bytes(25), b"tick 25\r");
        for bad in [
            &b""[..],
            b"ab12",
            b"ab12 x",
            b"ab12 7 8",
            b"a-b 1",
            b"exec '/x/dgrs' probe echo",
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
        // A flood has whole records only, and its end line is found by the marker the benchmark builds.
        assert_eq!(flood_records(1280), 20);
        assert_eq!(flood_records(63), 0);
        assert_eq!(flood_end_marker(20), "dgr-probe/1 FLOOD-END 20");
        assert_eq!(find(b"xxabcxx", b"abc"), Some(2));
        assert_eq!(find(b"xx", b"abc"), None);
        assert_eq!(find(b"xx", b""), None);
    }

    /// The record scan finds records between other bytes, across chunks, and nothing that only looks like one.
    // TEST:probe[a_record_scan_finds_records_anywhere]
    #[test]
    fn a_record_scan_finds_records_anywhere() {
        let mut text = Vec::new();
        text.extend_from_slice(b"\x1b[2J\x1b[1;1H");
        for i in [3, 4] {
            text.extend_from_slice(flood_record(i).as_bytes());
        }
        // Records of a repaint sit between cursor moves, with no line end of their own.
        text.extend_from_slice(b"\x1b[5;1H");
        text.extend_from_slice(flood_record(9).trim_end().as_bytes());
        text.extend_from_slice(b"\x1b[0m");
        // Look-alikes: a short run of dots, letters in the digits, a record cut short.
        text.extend_from_slice(b"F00000001.....\r\nF0000000x");
        text.extend_from_slice("F00000002".as_bytes());
        text.extend_from_slice(&[b'.'; 40]);
        text.extend_from_slice(b"\r\n");
        let mut whole = RecordScan::default();
        whole.feed(&text);
        assert_eq!(whole.numbers(), &[3, 4, 9]);
        // However the bytes are cut, the same records come out.
        for size in [1, 2, 7, 61, 62, 63] {
            let mut cut = RecordScan::default();
            for chunk in text.chunks(size) {
                cut.feed(chunk);
            }
            assert_eq!(cut.numbers(), &[3, 4, 9], "chunks of {size}");
        }
        // A record that comes twice is listed twice.
        let mut twice = RecordScan::default();
        twice.feed(flood_record(5).as_bytes());
        twice.feed(flood_record(5).as_bytes());
        assert_eq!(twice.numbers(), &[5, 5]);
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
        assert_eq!(
            counter.count(),
            FloodCount {
                seen: 5,
                first: Some(0),
                last: Some(4),
                ..FloodCount::default()
            }
        );
        let mut gappy = FloodCounter::default();
        for i in [0, 1, 3, 4] {
            gappy.feed(flood_record(i).as_bytes());
        }
        assert_eq!(
            gappy.count(),
            FloodCount {
                seen: 4,
                breaks: 1,
                first: Some(0),
                last: Some(4),
                first_break: Some((1, 3)),
                last_break: Some((1, 3)),
                ..FloodCount::default()
            }
        );
        // A second break is kept as the latest one, the first stays; a record that comes again is a break too.
        for i in [9, 9] {
            gappy.feed(flood_record(i).as_bytes());
        }
        let count = gappy.count();
        assert_eq!(count.breaks, 3);
        assert_eq!(count.first_break, Some((1, 3)));
        assert_eq!(count.last_break, Some((9, 9)));
        // The end line counts only as a whole line, however it is cut.
        let mut ended = FloodCounter::default();
        let end = format!("{}\r\n", flood_end_marker(5));
        ended.feed(whole.as_bytes());
        ended.feed(&end.as_bytes()[..10]);
        assert_eq!(ended.count().end, None);
        ended.feed(&end.as_bytes()[10..]);
        assert_eq!(ended.count().end, Some(5));
        assert!(FLOOD_END_PREFIX.starts_with(VERSION));
    }

    /// A report line holds the running total and the bytes as hex, and the reader gets the same bytes back.
    // TEST:probe[a_report_line_reads_back]
    #[test]
    fn a_report_line_reads_back() {
        assert_eq!(
            bytes_line(3, &[0x1b, 0x5b, 0xff]),
            "dgr-probe/1 B 3 1b5bff\r\n"
        );
        let mut reports = ByteReports::default();
        reports.feed(bytes_line(3, &[0x1b, 0x5b, 0xff]).as_bytes());
        assert_eq!(reports.got(), &[0x1b, 0x5b, 0xff]);
        assert_eq!(reports.malformed(), 0);
        // Every byte value survives the trip.
        let all: Vec<u8> = (0..=255).collect();
        let mut reports = ByteReports::default();
        reports.feed(bytes_line(256, &all).as_bytes());
        assert_eq!(reports.got(), all.as_slice());
    }

    /// Reports are found however the output is cut, with text of the terminal's own around them, and only the bytes
    /// since the last `clear` are held while the running total goes on.
    // TEST:probe[reports_are_collected_across_chunks]
    #[test]
    fn reports_are_collected_across_chunks() {
        let mut text = Vec::new();
        text.extend_from_slice(b"dgr-probe/1 READY n\r\n\x1b[2Jdgr-probe/1 SIZE 80 24\r\n");
        text.extend_from_slice(bytes_line(4, b"abcd").as_bytes());
        // A cursor move in front of the report on the same line does not hide it.
        text.extend_from_slice(b"\x1b[1;1H");
        text.extend_from_slice(bytes_line(6, b"ef").as_bytes());
        let mut reports = ByteReports::default();
        for chunk in text.chunks(5) {
            reports.feed(chunk);
        }
        assert_eq!(reports.got(), b"abcdef");
        assert_eq!(reports.malformed(), 0);
        reports.clear();
        assert!(reports.got().is_empty());
        reports.feed(bytes_line(7, b"g").as_bytes());
        assert_eq!(reports.got(), b"g");
        assert_eq!(reports.malformed(), 0);
    }

    /// A report that is cut off, is not hex, or does not follow on is counted and its bytes are not taken.
    // TEST:probe[a_damaged_report_is_refused_and_counted]
    #[test]
    fn a_damaged_report_is_refused_and_counted() {
        let mut reports = ByteReports::default();
        for line in [
            "dgr-probe/1 B 2 abc\r\n",
            "dgr-probe/1 B 2 zz\r\n",
            "dgr-probe/1 B 2 AB\r\n",
            "dgr-probe/1 B x 6162\r\n",
            "dgr-probe/1 B 6162\r\n",
        ] {
            reports.feed(line.as_bytes());
        }
        assert_eq!(reports.malformed(), 5);
        assert!(reports.got().is_empty());
        // A report after a lost one is refused, and the one after that follows on again.
        let mut reports = ByteReports::default();
        reports.feed(bytes_line(2, b"ab").as_bytes());
        reports.feed(bytes_line(9, b"xy").as_bytes());
        reports.feed(bytes_line(11, b"cd").as_bytes());
        assert_eq!(reports.got(), b"abcd");
        assert_eq!(reports.malformed(), 1);
        // A report line that never ends is given up, once, and counts when it was a report.
        let mut reports = ByteReports::default();
        reports.feed(b"dgr-probe/1 B 1 ");
        reports.feed(&vec![b'0'; BYTES_LINE_LIMIT]);
        assert_eq!(reports.malformed(), 1);
        reports.feed(&vec![b'.'; BYTES_LINE_LIMIT + 1]);
        assert_eq!(reports.malformed(), 1);
    }

    /// The verdict names what went wrong, and the first difference wins over a length difference.
    // TEST:probe[the_verdict_names_what_went_wrong]
    #[test]
    fn the_verdict_names_what_went_wrong() {
        assert_eq!(judge(b"abc", b"abc"), Verdict::Intact);
        assert_eq!(judge(b"", b""), Verdict::Intact);
        assert_eq!(judge(b"abc", b"ab"), Verdict::Short { received: 2 });
        assert_eq!(judge(b"abc", b""), Verdict::Short { received: 0 });
        assert_eq!(judge(b"abc", b"abx"), Verdict::Altered { first_diff: 2 });
        assert_eq!(judge(b"abc", b"xb"), Verdict::Altered { first_diff: 0 });
        assert_eq!(judge(b"abc", b"abcd"), Verdict::Extra { extra: 1 });
        assert_eq!(judge(b"abc", b"abxde"), Verdict::Altered { first_diff: 2 });
    }

    /// History lines are numbered and fixed in size.
    // TEST:probe[history_lines_are_numbered]
    #[test]
    fn history_lines_are_numbered() {
        assert!(history_line(7).starts_with("H 00000007 "));
        assert_eq!(history_line(1).len(), history_line(99_999).len());
    }
}

//! The Rex control messages inside a terminal stream (design section 6.3).
//!
//! After the snapshot, a Rex terminal stream is the program's output with Rex's own messages mixed in at safe
//! points. A message is an APC sequence: `ESC _ rex1;<nonce>;<json> ESC \`. The nonce is the channel nonce from the
//! WELCOME frame, so a program that prints something that looks like a message cannot be taken for the server: a
//! sequence with another nonce is ordinary output and goes to the terminal untouched, as does every other APC (for
//! example the kitty graphics protocol, `ESC _ G...`).
//!
//! The filter is a byte-level state machine with no allocation driven by the sender: it buffers a message body only
//! after the whole correct prefix (nonce included) has matched, and never more than the configured limit.
//!
//! A held-back prefix (a lone `ESC` at the end of a chunk) shows nothing to the terminal in the meantime: a VT parser
//! that has seen `ESC` alone has not drawn anything either, so holding it back until the next byte changes no picture.

use serde_json::Value;

use crate::limits::LimitKind;
use crate::stream::{ColorScheme, EndReason, Rgb, Theme};

/// The escape byte, which starts a sequence and, followed by a backslash, ends one.
const ESC: u8 = 0x1B;

/// The largest value of a terminal size field (columns or rows) the filter accepts.
const MAX_CELLS: u64 = 65_535;

/// One Rex message the filter understood.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Message {
    /// The terminal's effective size (`resize`).
    Resize {
        /// Columns.
        cols: u16,
        /// Rows.
        rows: u16,
        /// The cell size in pixels, when both sides are known.
        cell_px: Option<(u16, u16)>,
    },
    /// The terminal's default colors (`theme`).
    Theme(Theme),
    /// The program ended (`child_exited`).
    ChildExited {
        /// The exit code, or `None` when the program has none (Rex uses -1 for a signal or no process).
        exit_code: Option<i32>,
    },
}

/// One piece of the filtered stream, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Piece {
    /// Program output, for the terminal.
    Output(Vec<u8>),
    /// A Rex message.
    Message(Message),
}

/// A message grew past the limit; the stream ends.
// TEST:rex::apc::tests[a_message_over_the_limit_is_an_error]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ApcTooLong;

impl ApcTooLong {
    /// How the attachment that met this error ends.
    pub(crate) fn end_reason(self) -> EndReason {
        EndReason::LimitExceeded(LimitKind::ApcMessage)
    }
}

/// Counters of messages that were skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct ApcStats {
    /// Well-formed messages of a `type` this library does not know (Rex says to skip them).
    pub(crate) unknown: u64,
    /// Messages with the right nonce whose body could not be read (bad JSON, a field out of range, no terminator).
    pub(crate) malformed: u64,
}

/// Where the filter is inside a sequence.
#[derive(Debug, Clone, Copy)]
enum State {
    /// Ordinary output.
    Ground,
    /// The first `n` bytes of the prefix have matched and are held back.
    Prefix(usize),
    /// Inside the body, after the whole prefix.
    Body,
    /// Inside the body, right after an `ESC`.
    BodyEsc,
}

/// What a message body turned out to be.
enum Parsed {
    /// A message this library knows.
    Known(Message),
    /// A `type` this library does not know.
    Unknown,
    /// Not readable.
    Malformed,
}

/// Cuts Rex messages out of a terminal stream.
// TEST:rex::apc::tests[every_split_of_a_message_gives_the_same_pieces, a_look_alike_with_another_nonce_is_output]
pub(crate) struct ApcFilter {
    /// `ESC _ rex1;<nonce>;`, the bytes a real message starts with.
    prefix: Vec<u8>,
    /// The most body bytes one message may have.
    max_message: usize,
    /// Where the filter is.
    state: State,
    /// The body collected so far.
    body: Vec<u8>,
    /// What was skipped.
    stats: ApcStats,
}

impl ApcFilter {
    /// Starts filtering a stream.
    ///
    /// # Parameters
    /// - `nonce`: the channel nonce from the WELCOME frame; only messages that carry it are taken as Rex's.
    /// - `max_message`: the most bytes one message body may have (`Limits::apc_bytes`).
    pub(crate) fn new(nonce: u64, max_message: usize) -> ApcFilter {
        let mut prefix = vec![ESC, b'_'];
        prefix.extend_from_slice(format!("rex1;{nonce};").as_bytes());
        ApcFilter {
            prefix,
            max_message,
            state: State::Ground,
            body: Vec::new(),
            stats: ApcStats::default(),
        }
    }

    /// What was skipped so far.
    // Kept for the benchmark's stream report (a later commit); the attachment itself does not read it.
    #[allow(dead_code)]
    pub(crate) fn stats(&self) -> ApcStats {
        self.stats
    }

    /// Whether the filter is inside a sequence (a prefix or a body is unfinished).
    // Kept for the benchmark's stream report (a later commit); the attachment itself does not read it.
    #[allow(dead_code)]
    pub(crate) fn is_pending(&self) -> bool {
        !matches!(self.state, State::Ground)
    }

    /// Takes in more stream bytes.
    ///
    /// # Parameters
    /// - `input`: the bytes that arrived, in order.
    /// - `out`: receives the pieces, in order; output runs inside one call come as one piece.
    ///
    /// # Errors
    /// [`ApcTooLong`] when a message body passes the limit. Pieces found before that are already in `out`.
    pub(crate) fn feed(&mut self, input: &[u8], out: &mut Vec<Piece>) -> Result<(), ApcTooLong> {
        let mut run: Vec<u8> = Vec::new();
        let mut at = 0;
        while at < input.len() {
            let byte = input[at];
            match self.state {
                State::Ground => {
                    at += 1;
                    if byte == ESC {
                        self.state = State::Prefix(1);
                    } else {
                        run.push(byte);
                    }
                }
                State::Prefix(matched) => {
                    if byte == self.prefix[matched] {
                        at += 1;
                        self.state = if matched + 1 == self.prefix.len() {
                            State::Body
                        } else {
                            State::Prefix(matched + 1)
                        };
                    } else {
                        // It was ordinary output after all (another nonce, another APC, a lone ESC): release the
                        // held bytes and look at this byte again from the start, because it may begin a new
                        // sequence (`ESC ESC _ rex1;...`).
                        run.extend_from_slice(&self.prefix[..matched]);
                        self.state = State::Ground;
                    }
                }
                State::Body => {
                    at += 1;
                    if byte == ESC {
                        self.state = State::BodyEsc;
                    } else {
                        if self.body.len() >= self.max_message {
                            flush(&mut run, out);
                            return Err(ApcTooLong);
                        }
                        self.body.push(byte);
                    }
                }
                State::BodyEsc => {
                    if byte == b'\\' {
                        at += 1;
                        flush(&mut run, out);
                        let body = std::mem::take(&mut self.body);
                        match parse_body(&body) {
                            Parsed::Known(message) => out.push(Piece::Message(message)),
                            Parsed::Unknown => self.stats.unknown += 1,
                            Parsed::Malformed => self.stats.malformed += 1,
                        }
                        self.state = State::Ground;
                    } else {
                        // An `ESC` inside a body that is not followed by a backslash: the message is broken. Drop
                        // it, and treat that `ESC` as the start of a new sequence (it may be the real next
                        // message). The byte after it is read again from there.
                        self.body.clear();
                        self.stats.malformed += 1;
                        self.state = State::Prefix(1);
                    }
                }
            }
        }
        flush(&mut run, out);
        Ok(())
    }
}

/// Moves a collected output run into the piece list.
///
/// # Parameters
/// - `run`: the bytes; left empty. Nothing is pushed when it is empty.
/// - `out`: the piece list.
fn flush(run: &mut Vec<u8>, out: &mut Vec<Piece>) {
    if !run.is_empty() {
        out.push(Piece::Output(std::mem::take(run)));
    }
}

/// Reads one message body (the JSON after the prefix).
///
/// # Parameters
/// - `body`: the bytes between the prefix and the terminator.
fn parse_body(body: &[u8]) -> Parsed {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Parsed::Malformed;
    };
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        return Parsed::Malformed;
    };
    let parsed = match kind {
        "resize" => parse_resize(&value),
        "theme" => parse_theme(&value),
        "child_exited" => parse_child_exited(&value),
        _ => return Parsed::Unknown,
    };
    match parsed {
        Some(message) => Parsed::Known(message),
        None => Parsed::Malformed,
    }
}

/// Reads a `resize` message. Columns and rows must be 1 to 65535; a cell size of 0, a missing one or one over 65535
/// is "unknown".
///
/// # Parameters
/// - `value`: the parsed JSON object.
fn parse_resize(value: &Value) -> Option<Message> {
    let cols = value
        .get("cols")?
        .as_u64()
        .filter(|n| (1..=MAX_CELLS).contains(n))?;
    let rows = value
        .get("rows")?
        .as_u64()
        .filter(|n| (1..=MAX_CELLS).contains(n))?;
    let cell = |name: &str| {
        value
            .get(name)
            .and_then(Value::as_u64)
            .filter(|n| (1..=MAX_CELLS).contains(n))
            .map(|n| n as u16)
    };
    let cell_px = match (cell("cell_width_px"), cell("cell_height_px")) {
        (Some(width), Some(height)) => Some((width, height)),
        _ => None,
    };
    Some(Message::Resize {
        cols: cols as u16,
        rows: rows as u16,
        cell_px,
    })
}

/// Reads a `theme` message. A color that is absent or null stays the terminal's own; one that is present but
/// unreadable makes the whole message malformed. An unknown `scheme` text is treated as no scheme.
///
/// # Parameters
/// - `value`: the parsed JSON object.
fn parse_theme(value: &Value) -> Option<Message> {
    let color = |name: &str| -> Option<Option<Rgb>> {
        match value.get(name) {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(text)) => parse_color(text).map(Some),
            Some(_) => None,
        }
    };
    let mut palette = Vec::new();
    match value.get("palette") {
        None | Some(Value::Null) => {}
        Some(Value::Array(entries)) => {
            for entry in entries {
                palette.push(parse_palette_entry(entry.as_str()?)?);
            }
        }
        Some(_) => return None,
    }
    let scheme = match value.get("scheme").and_then(Value::as_str) {
        Some("light") => Some(ColorScheme::Light),
        Some("dark") => Some(ColorScheme::Dark),
        _ => None,
    };
    Some(Message::Theme(Theme {
        foreground: color("foreground")?,
        background: color("background")?,
        cursor: color("cursor")?,
        palette,
        scheme,
    }))
}

/// Reads a `child_exited` message.
///
/// # Parameters
/// - `value`: the parsed JSON object.
fn parse_child_exited(value: &Value) -> Option<Message> {
    let exit_code = match value.get("exit_code") {
        None | Some(Value::Null) => None,
        // A negative code means no process or a signal; one that does not fit is no code either.
        Some(code) => i32::try_from(code.as_i64()?).ok().filter(|n| *n >= 0),
    };
    Some(Message::ChildExited { exit_code })
}

/// Reads `RRGGBB` or `#RRGGBB`.
///
/// # Parameters
/// - `text`: the color text.
fn parse_color(text: &str) -> Option<Rgb> {
    let hex = text.strip_prefix('#').unwrap_or(text);
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    Some([(value >> 16) as u8, (value >> 8) as u8, value as u8])
}

/// Reads one palette entry, `index=RRGGBB`, with an index from 0 to 255.
///
/// # Parameters
/// - `text`: the entry.
fn parse_palette_entry(text: &str) -> Option<(u8, Rgb)> {
    let (index, color) = text.split_once('=')?;
    let index: u8 = index.parse().ok()?;
    Some((index, parse_color(color)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A message as the server sends it.
    fn message(nonce: u64, json: &str) -> Vec<u8> {
        let mut bytes = format!("\x1b_rex1;{nonce};").into_bytes();
        bytes.extend_from_slice(json.as_bytes());
        bytes.extend_from_slice(b"\x1b\\");
        bytes
    }

    /// Feeds chunks and joins what comes out: adjacent output pieces become one, so a split does not show.
    fn run(nonce: u64, chunks: &[&[u8]]) -> (Vec<Piece>, ApcStats) {
        let mut filter = ApcFilter::new(nonce, 1024);
        let mut pieces: Vec<Piece> = Vec::new();
        for chunk in chunks {
            filter.feed(chunk, &mut pieces).unwrap();
        }
        let mut joined: Vec<Piece> = Vec::new();
        for piece in pieces {
            match (joined.last_mut(), piece) {
                (Some(Piece::Output(last)), Piece::Output(more)) => last.extend(more),
                (_, piece) => joined.push(piece),
            }
        }
        (joined, filter.stats())
    }

    fn out(bytes: &[u8]) -> Piece {
        Piece::Output(bytes.to_vec())
    }

    #[test]
    fn plain_output_passes_through_untouched() {
        let (pieces, stats) = run(7, &[b"hello \x1b[31mred\x1b[0m\r\n"]);
        assert_eq!(pieces, vec![out(b"hello \x1b[31mred\x1b[0m\r\n")]);
        assert_eq!(stats, ApcStats::default());
    }

    #[test]
    fn a_resize_theme_and_exit_are_cut_out_in_order() {
        let mut stream = b"before".to_vec();
        stream.extend(message(
            42,
            r##"{"type":"resize","cols":120,"rows":40,"cell_width_px":9,"cell_height_px":18,"owner":null}"##,
        ));
        stream.extend_from_slice(b"middle");
        stream.extend(message(
            42,
            r##"{"type":"theme","foreground":"#C0C0C0","background":"101010","cursor":null,"palette":["1=FF0000","15=#FFFFFF"],"scheme":"dark"}"##,
        ));
        stream.extend(message(42, r#"{"type":"child_exited","exit_code":3}"#));
        stream.extend_from_slice(b"after");
        let (pieces, stats) = run(42, &[&stream]);
        assert_eq!(
            pieces,
            vec![
                out(b"before"),
                Piece::Message(Message::Resize {
                    cols: 120,
                    rows: 40,
                    cell_px: Some((9, 18))
                }),
                out(b"middle"),
                Piece::Message(Message::Theme(Theme {
                    foreground: Some([0xC0, 0xC0, 0xC0]),
                    background: Some([0x10, 0x10, 0x10]),
                    cursor: None,
                    palette: vec![(1, [0xFF, 0, 0]), (15, [0xFF, 0xFF, 0xFF])],
                    scheme: Some(ColorScheme::Dark),
                })),
                Piece::Message(Message::ChildExited { exit_code: Some(3) }),
                out(b"after"),
            ]
        );
        assert_eq!(stats, ApcStats::default());
    }

    #[test]
    fn every_split_of_a_message_gives_the_same_pieces() {
        let mut stream = b"ab".to_vec();
        stream.extend(message(
            9,
            r#"{"type":"resize","cols":80,"rows":24,"cell_width_px":0,"cell_height_px":0}"#,
        ));
        stream.extend_from_slice(b"cd\x1b[1mef");
        stream.extend(message(9, r#"{"type":"child_exited","exit_code":-1}"#));
        let (whole, _) = run(9, &[&stream]);
        for cut in 0..=stream.len() {
            let (split, stats) = run(9, &[&stream[..cut], &stream[cut..]]);
            assert_eq!(split, whole, "cut {cut}");
            assert_eq!(stats, ApcStats::default(), "cut {cut}");
        }
        // And one byte at a time.
        let singles: Vec<&[u8]> = stream.chunks(1).collect();
        assert_eq!(run(9, &singles).0, whole);
        assert_eq!(
            whole,
            vec![
                out(b"ab"),
                Piece::Message(Message::Resize {
                    cols: 80,
                    rows: 24,
                    cell_px: None
                }),
                out(b"cd\x1b[1mef"),
                Piece::Message(Message::ChildExited { exit_code: None }),
            ]
        );
    }

    #[test]
    fn a_look_alike_with_another_nonce_is_output() {
        // The program printed something that looks like a message. It is for the terminal, byte for byte.
        let fake = message(1000, r#"{"type":"child_exited","exit_code":0}"#);
        let (pieces, stats) = run(100, &[&fake]);
        assert_eq!(pieces, vec![Piece::Output(fake.clone())]);
        assert_eq!(stats, ApcStats::default());
        // A nonce that only starts like the real one is another nonce too.
        let longer = message(1001, r#"{"type":"child_exited"}"#);
        assert_eq!(run(100, &[&longer]).0, vec![Piece::Output(longer.clone())]);
        let shorter = message(10, r#"{"type":"child_exited"}"#);
        assert_eq!(
            run(100, &[&shorter]).0,
            vec![Piece::Output(shorter.clone())]
        );
        // The same holds when it arrives in pieces.
        let singles: Vec<&[u8]> = fake.chunks(1).collect();
        assert_eq!(run(100, &singles).0, vec![Piece::Output(fake)]);
    }

    #[test]
    fn other_apc_sequences_pass_through() {
        // The kitty graphics protocol is an APC too.
        let kitty = b"\x1b_Ga=T,f=100;AAAA\x1b\\".to_vec();
        let mut stream = kitty.clone();
        stream.extend(message(5, r#"{"type":"child_exited","exit_code":1}"#));
        let (pieces, _) = run(5, &[&stream]);
        assert_eq!(
            pieces,
            vec![
                Piece::Output(kitty),
                Piece::Message(Message::ChildExited { exit_code: Some(1) })
            ]
        );
    }

    #[test]
    fn escapes_before_a_message_are_not_lost() {
        let mut stream = b"\x1b\x1b\x1b[".to_vec();
        stream.extend(message(3, r#"{"type":"child_exited","exit_code":0}"#));
        stream.extend_from_slice(b"\x1b");
        let (pieces, _) = run(3, &[&stream]);
        // The trailing ESC is held back (it may start a message); everything before it is complete.
        assert_eq!(
            pieces,
            vec![
                out(b"\x1b\x1b\x1b["),
                Piece::Message(Message::ChildExited { exit_code: Some(0) }),
            ]
        );
        // Fed with what follows, the held ESC is released as output.
        let (pieces, _) = run(3, &[&stream, b"[0m"]);
        assert_eq!(pieces.last(), Some(&out(b"\x1b[0m")));
    }

    #[test]
    fn an_unknown_type_is_skipped_and_counted() {
        let mut stream = b"a".to_vec();
        stream.extend(message(4, r#"{"type":"title_changed","title":"x"}"#));
        stream.extend_from_slice(b"b");
        let (pieces, stats) = run(4, &[&stream]);
        // A skipped message leaves no mark; the joiner of `run` merges the two output runs around it.
        assert_eq!(pieces, vec![out(b"ab")]);
        assert_eq!(
            stats,
            ApcStats {
                unknown: 1,
                malformed: 0
            }
        );
    }

    #[test]
    fn malformed_messages_are_skipped_and_counted() {
        let bodies = [
            "not json",
            r#"{"cols":80}"#,
            r#"{"type":"resize","cols":0,"rows":24}"#,
            r#"{"type":"resize","cols":80,"rows":70000}"#,
            r#"{"type":"resize","cols":"80","rows":24}"#,
            r#"{"type":"theme","foreground":"red"}"#,
            r#"{"type":"theme","foreground":5}"#,
            r#"{"type":"theme","palette":["300=FFFFFF"]}"#,
            r#"{"type":"theme","palette":["x"]}"#,
            r#"{"type":"theme","palette":"1=FFFFFF"}"#,
            r#"{"type":"child_exited","exit_code":"3"}"#,
        ];
        for body in bodies {
            let mut stream = b"x".to_vec();
            stream.extend(message(4, body));
            stream.extend_from_slice(b"y");
            let (pieces, stats) = run(4, &[&stream]);
            assert_eq!(pieces, vec![out(b"xy")], "{body}");
            assert_eq!(
                stats,
                ApcStats {
                    unknown: 0,
                    malformed: 1
                },
                "{body}"
            );
        }
    }

    #[test]
    fn an_escape_inside_a_body_breaks_the_message() {
        // `ESC` followed by something other than a backslash ends the message as malformed; the `ESC` then starts
        // a new sequence, which here is ordinary output.
        let mut stream = b"\x1b_rex1;6;{\"type\":".to_vec();
        stream.extend_from_slice(b"\x1b[31mtext");
        let (pieces, stats) = run(6, &[&stream]);
        assert_eq!(pieces, vec![out(b"\x1b[31mtext")]);
        assert_eq!(stats.malformed, 1);
        // An `ESC` that starts the next real message is not lost.
        let mut stream = b"\x1b_rex1;6;{\"type\":".to_vec();
        stream.extend(message(6, r#"{"type":"child_exited","exit_code":2}"#));
        let (pieces, stats) = run(6, &[&stream]);
        assert_eq!(
            pieces,
            vec![Piece::Message(Message::ChildExited { exit_code: Some(2) })]
        );
        assert_eq!(stats.malformed, 1);
    }

    #[test]
    fn a_message_over_the_limit_is_an_error() {
        let mut filter = ApcFilter::new(8, 16);
        let mut pieces = Vec::new();
        let mut stream = b"ok".to_vec();
        stream.extend_from_slice(b"\x1b_rex1;8;");
        stream.extend_from_slice(&[b'a'; 17]);
        assert_eq!(filter.feed(&stream, &mut pieces), Err(ApcTooLong));
        // What came before the message is delivered.
        assert_eq!(pieces, vec![out(b"ok")]);
        assert_eq!(
            ApcTooLong.end_reason(),
            EndReason::LimitExceeded(LimitKind::ApcMessage)
        );
        // Exactly the limit is fine.
        let mut filter = ApcFilter::new(8, 16);
        let mut stream = b"\x1b_rex1;8;".to_vec();
        stream.extend_from_slice(&[b'a'; 16]);
        stream.extend_from_slice(b"\x1b\\");
        let mut pieces = Vec::new();
        assert_eq!(filter.feed(&stream, &mut pieces), Ok(()));
        assert_eq!(filter.stats().malformed, 1);
    }

    #[test]
    fn a_program_cannot_make_the_filter_buffer_without_the_nonce() {
        // Endless bytes after a wrong prefix are output at once; nothing piles up inside the filter.
        let mut filter = ApcFilter::new(1, 16);
        let mut pieces = Vec::new();
        let mut stream = b"\x1b_rex1;2;".to_vec();
        stream.extend(std::iter::repeat_n(b'z', 100_000));
        filter.feed(&stream, &mut pieces).unwrap();
        assert!(!filter.is_pending());
        let total: usize = pieces
            .iter()
            .map(|piece| match piece {
                Piece::Output(bytes) => bytes.len(),
                Piece::Message(_) => 0,
            })
            .sum();
        assert_eq!(total, stream.len());
    }

    #[test]
    fn an_unfinished_message_is_pending_until_it_ends() {
        let mut filter = ApcFilter::new(11, 1024);
        let mut pieces = Vec::new();
        filter
            .feed(b"\x1b_rex1;11;{\"type\":\"child_exited\"", &mut pieces)
            .unwrap();
        assert!(filter.is_pending());
        assert!(pieces.is_empty());
        filter
            .feed(b",\"exit_code\":0}\x1b\\", &mut pieces)
            .unwrap();
        assert!(!filter.is_pending());
        assert_eq!(
            pieces,
            vec![Piece::Message(Message::ChildExited { exit_code: Some(0) })]
        );
    }

    #[test]
    fn resize_cell_sizes_and_exit_codes_follow_the_rules() {
        let sized = |json: &str| match run(1, &[&message(1, json)]).0.pop() {
            Some(Piece::Message(Message::Resize { cell_px, .. })) => cell_px,
            other => panic!("not a resize: {other:?}"),
        };
        assert_eq!(sized(r#"{"type":"resize","cols":1,"rows":1}"#), None);
        assert_eq!(
            sized(r#"{"type":"resize","cols":1,"rows":1,"cell_width_px":8,"cell_height_px":0}"#),
            None
        );
        assert_eq!(
            sized(
                r#"{"type":"resize","cols":1,"rows":1,"cell_width_px":70000,"cell_height_px":3}"#
            ),
            None
        );
        assert_eq!(
            sized(
                r#"{"type":"resize","cols":65535,"rows":65535,"cell_width_px":8,"cell_height_px":16}"#
            ),
            Some((8, 16))
        );
        let code = |json: &str| match run(1, &[&message(1, json)]).0.pop() {
            Some(Piece::Message(Message::ChildExited { exit_code })) => exit_code,
            other => panic!("not an exit: {other:?}"),
        };
        assert_eq!(code(r#"{"type":"child_exited","exit_code":0}"#), Some(0));
        assert_eq!(code(r#"{"type":"child_exited","exit_code":-1}"#), None);
        assert_eq!(code(r#"{"type":"child_exited"}"#), None);
        assert_eq!(code(r#"{"type":"child_exited","exit_code":null}"#), None);
        assert_eq!(
            code(r#"{"type":"child_exited","exit_code":99999999999}"#),
            None
        );
    }

    #[test]
    fn a_theme_message_with_nothing_set_is_the_empty_theme() {
        let (pieces, _) = run(2, &[&message(2, r#"{"type":"theme"}"#)]);
        assert_eq!(
            pieces,
            vec![Piece::Message(Message::Theme(Theme::default()))]
        );
        // An unknown scheme text is no scheme.
        let (pieces, _) = run(2, &[&message(2, r#"{"type":"theme","scheme":"sepia"}"#)]);
        assert_eq!(
            pieces,
            vec![Piece::Message(Message::Theme(Theme::default()))]
        );
        let (pieces, _) = run(2, &[&message(2, r#"{"type":"theme","scheme":"light"}"#)]);
        assert_eq!(
            pieces,
            vec![Piece::Message(Message::Theme(Theme {
                scheme: Some(ColorScheme::Light),
                ..Theme::default()
            }))]
        );
    }
}

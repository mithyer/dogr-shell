//! A Rex terminal stream turned into [`StreamItem`]s (design section 6).
//!
//! The decoder is pure: bytes in, items out, no socket and no clock. It first walks the Ghostty snapshot
//! ([`SnapshotReader`]) and hands it over as one `Restore`; from then on it cuts Rex's own messages out of the live
//! output ([`ApcFilter`]) and maps them to `Resize`, `Theme` and `Exited` items. The attachment (a later commit) owns
//! the socket and the deadline for the snapshot, and counts the bytes the decoder has used for a resume.

use std::time::{Duration, Instant};

use crate::limits::Limits;
use crate::rex::apc::{ApcFilter, ApcStats, Message, Piece};
use crate::rex::snapshot::{Snapshot, SnapshotReader, Step};
use crate::stream::{EndReason, Restore, RestoreFormat, StreamItem};

/// Facts about the snapshot, for the benchmark and the logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SnapshotInfo {
    /// The snapshot format version.
    pub(crate) version: u16,
    /// The size of the snapshot in bytes.
    pub(crate) bytes: usize,
    /// How many records it holds.
    pub(crate) records: u32,
    /// Where the `READY` record ends, when there is one.
    pub(crate) ready_end: Option<usize>,
}

/// Where the decoder is in the stream.
enum Phase {
    /// Walking the snapshot.
    Snapshot(SnapshotReader),
    /// Reading live output.
    Live(ApcFilter),
}

/// Decodes the bytes of one Rex terminal data stream.
// TEST:rex::terminal::tests[a_stream_is_a_restore_then_ordered_items, a_stream_cut_at_any_point_gives_the_same_items]
pub(crate) struct StreamDecoder {
    /// The channel nonce from the WELCOME frame.
    nonce: u64,
    /// The limits the decoder keeps.
    limits: Limits,
    /// Where it is.
    phase: Phase,
    /// How many bytes were fed, counted before any decoding: a resume tells the server this many were used.
    fed: u64,
    /// When the stream began waiting for the end of the snapshot; `None` once the snapshot is done.
    waiting_since: Option<Instant>,
    /// Facts about the snapshot, once it is done.
    snapshot: Option<SnapshotInfo>,
    /// Counters of the messages skipped before the stream went live (always zero) plus the live ones.
    // Kept for the benchmark's stream report (a later commit); the attachment itself does not read it.
    #[allow(dead_code)]
    stats: ApcStats,
}

impl StreamDecoder {
    /// Starts decoding a stream.
    ///
    /// # Parameters
    /// - `nonce`: the channel nonce from the WELCOME frame; only messages that carry it are Rex's.
    /// - `limits`: the snapshot and message limits.
    /// - `now`: the time the stream began, for the snapshot wait.
    pub(crate) fn new(nonce: u64, limits: Limits, now: Instant) -> StreamDecoder {
        let reader = SnapshotReader::new(limits.snapshot_bytes, limits.snapshot_record_bytes);
        StreamDecoder {
            nonce,
            limits,
            phase: Phase::Snapshot(reader),
            fed: 0,
            waiting_since: Some(now),
            snapshot: None,
            stats: ApcStats::default(),
        }
    }

    /// How many stream bytes have been fed to the decoder: the count a RESUME frame must carry.
    pub(crate) fn fed(&self) -> u64 {
        self.fed
    }

    /// Whether the snapshot is still arriving.
    // Kept for the benchmark's stream report (a later commit); the attachment itself does not read it.
    #[allow(dead_code)]
    pub(crate) fn in_snapshot(&self) -> bool {
        matches!(self.phase, Phase::Snapshot(_))
    }

    /// How many bytes of the snapshot have arrived so far (0 once it is done).
    // Kept for the benchmark's stream report (a later commit); the attachment itself does not read it.
    #[allow(dead_code)]
    pub(crate) fn snapshot_received(&self) -> usize {
        match &self.phase {
            Phase::Snapshot(reader) => reader.received(),
            Phase::Live(_) => 0,
        }
    }

    /// Facts about the snapshot once it has been taken in.
    // Kept for the benchmark's stream report (a later commit); the attachment itself does not read it.
    #[allow(dead_code)]
    pub(crate) fn snapshot_info(&self) -> Option<SnapshotInfo> {
        self.snapshot
    }

    /// The time left for the snapshot, or `None` when it is done.
    ///
    /// # Parameters
    /// - `now`: the current time.
    ///
    /// # Returns
    /// The time left before `Limits::snapshot_wait` runs out; zero when it already has.
    pub(crate) fn snapshot_time_left(&self, now: Instant) -> Option<Duration> {
        let since = self.waiting_since?;
        Some(
            self.limits
                .snapshot_wait
                .saturating_sub(now.saturating_duration_since(since)),
        )
    }

    /// What was skipped so far.
    // Kept for the benchmark's stream report (a later commit); the attachment itself does not read it.
    #[allow(dead_code)]
    pub(crate) fn stats(&self) -> ApcStats {
        match &self.phase {
            Phase::Live(filter) => filter.stats(),
            Phase::Snapshot(_) => self.stats,
        }
    }

    /// Takes in stream bytes.
    ///
    /// # Parameters
    /// - `input`: the bytes that arrived, in order.
    /// - `out`: receives the items, in order. The first is the `Restore` once the snapshot is complete; no `Output`
    ///   item is empty.
    ///
    /// # Errors
    /// An [`EndReason`] when the stream cannot go on: the snapshot is not one, is damaged or too large, or a message
    /// is too long. Items found before the error are already in `out`.
    pub(crate) fn feed(
        &mut self,
        input: &[u8],
        out: &mut Vec<StreamItem>,
    ) -> Result<(), EndReason> {
        self.fed += input.len() as u64;
        let rest = match &mut self.phase {
            Phase::Snapshot(reader) => match reader.feed(input) {
                Ok(Step::More) => return Ok(()),
                Ok(Step::Done { snapshot, consumed }) => {
                    out.push(self.take_snapshot(snapshot));
                    &input[consumed..]
                }
                Err(error) => return Err(error.end_reason()),
            },
            Phase::Live(_) => input,
        };
        let Phase::Live(filter) = &mut self.phase else {
            unreachable!("the snapshot phase ended above");
        };
        let mut pieces = Vec::new();
        let result = filter.feed(rest, &mut pieces);
        for piece in pieces {
            out.push(match piece {
                Piece::Output(bytes) => StreamItem::Output(bytes),
                Piece::Message(Message::Resize {
                    cols,
                    rows,
                    cell_px,
                }) => StreamItem::Resize {
                    cols,
                    rows,
                    cell_px,
                },
                Piece::Message(Message::Theme(theme)) => StreamItem::Theme(theme),
                Piece::Message(Message::ChildExited { exit_code }) => {
                    // Rex reports the exit code only; a signal is a negative code, which the filter reads as none.
                    StreamItem::Exited {
                        exit_code,
                        signal: None,
                    }
                }
            });
        }
        result.map_err(|error| error.end_reason())
    }

    /// Switches from the snapshot to live output and turns the snapshot into the `Restore` item.
    ///
    /// # Parameters
    /// - `snapshot`: the complete snapshot.
    fn take_snapshot(&mut self, snapshot: Snapshot) -> StreamItem {
        self.snapshot = Some(SnapshotInfo {
            version: snapshot.version,
            bytes: snapshot.bytes.len(),
            records: snapshot.records,
            ready_end: snapshot.ready_end,
        });
        self.waiting_since = None;
        self.phase = Phase::Live(ApcFilter::new(self.nonce, self.limits.apc_bytes));
        StreamItem::Restore(Restore {
            format: RestoreFormat::GhosttySnapshot {
                version: snapshot.version,
            },
            bytes: snapshot.bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::LimitKind;
    use crate::stream::{ColorScheme, Theme};

    /// The CRC32C of a record, through the snapshot module's own tests' helper logic: rebuilt here so the two test
    /// modules stay independent.
    fn crc32c(head: &[u8], tail: &[u8]) -> u32 {
        let mut state = 0xFFFF_FFFFu32;
        for &byte in head.iter().chain(tail) {
            state ^= u32::from(byte);
            for _ in 0..8 {
                state = if state & 1 == 1 {
                    (state >> 1) ^ 0x82F6_3B78
                } else {
                    state >> 1
                };
            }
        }
        !state
    }

    /// One snapshot record.
    fn record(tag: u16, payload: &[u8]) -> Vec<u8> {
        let mut bytes = tag.to_le_bytes().to_vec();
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        let crc = crc32c(&bytes, payload);
        bytes.extend_from_slice(&crc.to_le_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    /// A small whole snapshot.
    fn snapshot() -> Vec<u8> {
        let mut bytes = b"GHOSTSNP".to_vec();
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend(record(1, &[1; 20]));
        bytes.extend(record(5, &[]));
        bytes.extend(record(6, &[]));
        bytes
    }

    /// A message as the server sends it.
    fn message(nonce: u64, json: &str) -> Vec<u8> {
        let mut bytes = format!("\x1b_rex1;{nonce};").into_bytes();
        bytes.extend_from_slice(json.as_bytes());
        bytes.extend_from_slice(b"\x1b\\");
        bytes
    }

    /// A whole stream: the snapshot, a resize, a theme, output, an exit.
    fn stream(nonce: u64) -> Vec<u8> {
        let mut bytes = snapshot();
        bytes.extend(message(
            nonce,
            r#"{"type":"resize","cols":100,"rows":30,"cell_width_px":8,"cell_height_px":16}"#,
        ));
        bytes.extend(message(
            nonce,
            r##"{"type":"theme","background":"#000000","scheme":"dark"}"##,
        ));
        bytes.extend_from_slice(b"$ ls\r\nfile\r\n");
        bytes.extend(message(nonce, r#"{"type":"child_exited","exit_code":0}"#));
        bytes
    }

    /// Decodes chunks and joins adjacent output items.
    fn decode(nonce: u64, chunks: &[&[u8]]) -> Vec<StreamItem> {
        let mut decoder = StreamDecoder::new(nonce, Limits::default(), Instant::now());
        let mut items = Vec::new();
        for chunk in chunks {
            decoder.feed(chunk, &mut items).unwrap();
        }
        let mut joined: Vec<StreamItem> = Vec::new();
        for item in items {
            match (joined.last_mut(), item) {
                (Some(StreamItem::Output(last)), StreamItem::Output(more)) => last.extend(more),
                (_, item) => joined.push(item),
            }
        }
        joined
    }

    #[test]
    fn a_stream_is_a_restore_then_ordered_items() {
        let items = decode(77, &[&stream(77)]);
        assert_eq!(
            items,
            vec![
                StreamItem::Restore(Restore {
                    format: RestoreFormat::GhosttySnapshot { version: 1 },
                    bytes: snapshot(),
                }),
                StreamItem::Resize {
                    cols: 100,
                    rows: 30,
                    cell_px: Some((8, 16))
                },
                StreamItem::Theme(Theme {
                    background: Some([0, 0, 0]),
                    scheme: Some(ColorScheme::Dark),
                    ..Theme::default()
                }),
                StreamItem::Output(b"$ ls\r\nfile\r\n".to_vec()),
                StreamItem::Exited {
                    exit_code: Some(0),
                    signal: None
                },
            ]
        );
    }

    #[test]
    fn a_stream_cut_at_any_point_gives_the_same_items() {
        let bytes = stream(5);
        let whole = decode(5, &[&bytes]);
        for cut in 0..=bytes.len() {
            assert_eq!(
                decode(5, &[&bytes[..cut], &bytes[cut..]]),
                whole,
                "cut {cut}"
            );
        }
        let singles: Vec<&[u8]> = bytes.chunks(1).collect();
        assert_eq!(decode(5, &singles), whole);
    }

    #[test]
    fn a_theme_message_becomes_a_theme_item() {
        let mut bytes = snapshot();
        bytes.extend(message(
            3,
            r##"{"type":"theme","foreground":"#FFFFFF","palette":["4=0000FF"],"scheme":"light"}"##,
        ));
        let items = decode(3, &[&bytes]);
        assert_eq!(
            items[1],
            StreamItem::Theme(Theme {
                foreground: Some([255, 255, 255]),
                palette: vec![(4, [0, 0, 255])],
                scheme: Some(ColorScheme::Light),
                ..Theme::default()
            })
        );
    }

    #[test]
    fn output_before_any_message_is_not_split_or_empty() {
        let mut bytes = snapshot();
        bytes.extend_from_slice(b"hello");
        let mut decoder = StreamDecoder::new(1, Limits::default(), Instant::now());
        let mut items = Vec::new();
        decoder.feed(&bytes, &mut items).unwrap();
        // A feed that ends exactly at the end of the snapshot emits the restore and no empty output.
        let mut decoder = StreamDecoder::new(1, Limits::default(), Instant::now());
        let mut only = Vec::new();
        decoder.feed(&snapshot(), &mut only).unwrap();
        assert_eq!(only.len(), 1);
        assert!(matches!(only[0], StreamItem::Restore(_)));
        assert_eq!(items.len(), 2);
        assert_eq!(items[1], StreamItem::Output(b"hello".to_vec()));
    }

    #[test]
    fn fed_counts_every_byte_before_decoding() {
        let bytes = stream(9);
        let mut decoder = StreamDecoder::new(9, Limits::default(), Instant::now());
        let mut items = Vec::new();
        for chunk in bytes.chunks(7) {
            decoder.feed(chunk, &mut items).unwrap();
        }
        assert_eq!(decoder.fed(), bytes.len() as u64);
        assert!(!decoder.in_snapshot());
        let info = decoder.snapshot_info().unwrap();
        assert_eq!(info.version, 1);
        assert_eq!(info.bytes, snapshot().len());
        assert_eq!(info.records, 3);
        assert_eq!(info.ready_end, Some(10 + 10 + 20 + 10));
    }

    #[test]
    fn the_snapshot_wait_runs_until_the_snapshot_is_done() {
        let start = Instant::now();
        let limits = Limits {
            snapshot_wait: Duration::from_secs(30),
            ..Limits::default()
        };
        let mut decoder = StreamDecoder::new(1, limits, start);
        assert!(decoder.in_snapshot());
        assert_eq!(
            decoder.snapshot_time_left(start),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            decoder.snapshot_time_left(start + Duration::from_secs(12)),
            Some(Duration::from_secs(18))
        );
        assert_eq!(
            decoder.snapshot_time_left(start + Duration::from_secs(99)),
            Some(Duration::ZERO)
        );
        let mut items = Vec::new();
        decoder.feed(&snapshot()[..15], &mut items).unwrap();
        assert_eq!(decoder.snapshot_received(), 15);
        decoder.feed(&snapshot()[15..], &mut items).unwrap();
        assert_eq!(decoder.snapshot_time_left(start), None);
        assert_eq!(decoder.snapshot_received(), 0);
    }

    #[test]
    fn a_stream_that_is_not_a_snapshot_ends_with_a_protocol_reason() {
        let mut decoder = StreamDecoder::new(1, Limits::default(), Instant::now());
        let mut items = Vec::new();
        let result = decoder.feed(b"plain shell output", &mut items);
        assert!(matches!(result, Err(EndReason::Protocol(_))));
        assert!(items.is_empty());
    }

    #[test]
    fn a_damaged_snapshot_ends_with_a_protocol_reason() {
        let mut bytes = snapshot();
        bytes[10 + 12] ^= 0x40;
        let mut decoder = StreamDecoder::new(1, Limits::default(), Instant::now());
        let mut items = Vec::new();
        assert!(matches!(
            decoder.feed(&bytes, &mut items),
            Err(EndReason::Protocol(_))
        ));
    }

    #[test]
    fn a_large_snapshot_ends_with_the_snapshot_limit() {
        let limits = Limits {
            snapshot_bytes: 30,
            ..Limits::default()
        };
        let mut decoder = StreamDecoder::new(1, limits, Instant::now());
        let mut items = Vec::new();
        assert_eq!(
            decoder.feed(&snapshot(), &mut items),
            Err(EndReason::LimitExceeded(LimitKind::Snapshot))
        );
    }

    #[test]
    fn a_long_message_ends_with_the_message_limit_and_keeps_the_items_before_it() {
        let limits = Limits {
            apc_bytes: 8,
            ..Limits::default()
        };
        let mut bytes = snapshot();
        bytes.extend_from_slice(b"before");
        bytes.extend_from_slice(b"\x1b_rex1;2;");
        bytes.extend_from_slice(&[b'a'; 40]);
        let mut decoder = StreamDecoder::new(2, limits, Instant::now());
        let mut items = Vec::new();
        assert_eq!(
            decoder.feed(&bytes, &mut items),
            Err(EndReason::LimitExceeded(LimitKind::ApcMessage))
        );
        assert!(matches!(items[0], StreamItem::Restore(_)));
        assert_eq!(items[1], StreamItem::Output(b"before".to_vec()));
    }

    #[test]
    fn a_look_alike_message_is_output_and_unknown_ones_are_counted() {
        let mut bytes = snapshot();
        let fake = message(999, r#"{"type":"child_exited","exit_code":0}"#);
        bytes.extend(fake.clone());
        bytes.extend(message(4, r#"{"type":"future_thing"}"#));
        let mut decoder = StreamDecoder::new(4, Limits::default(), Instant::now());
        let mut items = Vec::new();
        decoder.feed(&bytes, &mut items).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[1], StreamItem::Output(fake));
        assert_eq!(decoder.stats().unknown, 1);
    }
}

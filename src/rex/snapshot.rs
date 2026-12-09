//! The boundary of a Ghostty terminal snapshot inside a Rex terminal stream (design section 6.2).
//!
//! A Rex terminal stream starts with a snapshot, and live output follows it. The library does not decode the
//! snapshot (the consumer's libghostty does); it only finds where the snapshot ends, without any terminal library:
//! it walks the records, checks every length before it keeps any memory for it, and checks every CRC32C.
//!
//! Layout (Ghostty `src/terminal/snapshot/envelope.zig` and `record.zig`, tag `vt-1.0.2`; all integers are
//! little-endian): an envelope of 10 bytes (`GHOSTSNP` and a `u16` version), then records
//! `[tag u16][payload_len u32][crc32c u32][payload]` until a record with tag 6 (`FINISH`). Tag 5 (`READY`) marks the
//! point at which the terminal can be drawn. The CRC covers the first six header bytes and the payload. A reader
//! skips tags it does not know, so this walker keeps them like any other record: it only acts on tags 5 and 6.

use crate::limits::LimitKind;
use crate::stream::EndReason;

/// The eight bytes every snapshot starts with.
const MAGIC: &[u8; 8] = b"GHOSTSNP";
/// The envelope: the magic and the `u16` format version.
const ENVELOPE_LEN: usize = 10;
/// One record header: tag, payload length and CRC.
const HEADER_LEN: usize = 10;
/// The record that marks the terminal as drawable.
const TAG_READY: u16 = 5;
/// The record that ends the snapshot.
const TAG_FINISH: u16 = 6;

/// The CRC32C (Castagnoli) lookup table, built at compile time. Reflected polynomial `0x82F63B78`.
const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut crc = n as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[n] = crc;
        n += 1;
    }
    table
};

/// Continues a CRC32C over more bytes.
///
/// # Parameters
/// - `state`: the running value; start with `0xFFFF_FFFF`.
/// - `bytes`: the bytes to add.
///
/// # Returns
/// The new running value. XOR it with `0xFFFF_FFFF` to get the checksum.
// TEST:rex::snapshot::tests[crc32c_matches_the_known_vectors]
fn crc32c_update(mut state: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        state = CRC_TABLE[((state ^ u32::from(byte)) & 0xFF) as usize] ^ (state >> 8);
    }
    state
}

/// The CRC32C of the concatenation of two byte slices (a record's six header bytes and its payload).
///
/// # Parameters
/// - `head`: the first part.
/// - `tail`: the second part.
fn crc32c_pair(head: &[u8], tail: &[u8]) -> u32 {
    crc32c_update(crc32c_update(0xFFFF_FFFF, head), tail) ^ 0xFFFF_FFFF
}

/// Why a snapshot could not be taken in.
// TEST:rex::snapshot::tests[a_wrong_magic_is_refused_at_the_first_wrong_byte, a_damaged_record_fails_its_crc]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SnapshotError {
    /// The stream did not start with the snapshot envelope.
    NotASnapshot,
    /// A record failed its checksum.
    Damaged {
        /// The tag of the damaged record.
        tag: u16,
    },
    /// The snapshot, or one record of it, is larger than the limit allows.
    TooLarge,
}

impl SnapshotError {
    /// How the attachment that met this error ends.
    pub(crate) fn end_reason(&self) -> EndReason {
        match self {
            SnapshotError::NotASnapshot => {
                EndReason::Protocol("the stream did not start with a terminal snapshot".into())
            }
            SnapshotError::Damaged { tag } => {
                EndReason::Protocol(format!("snapshot record {tag} failed its checksum"))
            }
            SnapshotError::TooLarge => EndReason::LimitExceeded(LimitKind::Snapshot),
        }
    }
}

/// A complete snapshot, cut out of the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Snapshot {
    /// The format version from the envelope.
    pub(crate) version: u16,
    /// Every byte of the snapshot, envelope and the closing `FINISH` record included.
    pub(crate) bytes: Vec<u8>,
    /// Where the `READY` record ends: the prefix up to there is enough to draw the terminal. `None` when the
    /// snapshot has no `READY` record.
    pub(crate) ready_end: Option<usize>,
    /// How many records the snapshot holds, `FINISH` included.
    pub(crate) records: u32,
}

/// What a complete snapshot looks like from the outside: how big it is and where the part that is enough to draw the
/// terminal ends. The benchmark reports it (`ready_offset`); a client may use it to decide how much to decode first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotShape {
    /// The format version from the envelope.
    pub version: u16,
    /// The bytes of the whole snapshot, envelope and the closing `FINISH` record included.
    pub total_bytes: usize,
    /// Where the `READY` record ends, or `None` when the snapshot has no `READY` record.
    pub ready_end: Option<usize>,
    /// How many records the snapshot holds, `FINISH` included.
    pub records: u32,
}

/// Walks the records of a complete snapshot and reports its shape. Every record's checksum is checked on the way.
///
/// # Parameters
/// - `bytes`: a snapshot as a `Restore` item holds it.
///
/// # Returns
/// The shape, or `None` when the bytes are not exactly one whole snapshot (damaged, cut short, or followed by other
/// bytes).
// TEST:rex::snapshot::tests[the_shape_of_a_snapshot_is_reported]
pub fn snapshot_shape(bytes: &[u8]) -> Option<SnapshotShape> {
    let mut reader = SnapshotReader::new(usize::MAX / 2, usize::MAX / 2);
    match reader.feed(bytes) {
        Ok(Step::Done { snapshot, consumed }) if consumed == bytes.len() => Some(SnapshotShape {
            version: snapshot.version,
            total_bytes: snapshot.bytes.len(),
            ready_end: snapshot.ready_end,
            records: snapshot.records,
        }),
        _ => None,
    }
}

/// What one `feed` call came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// More bytes are needed.
    More,
    /// The snapshot ended inside the fed bytes.
    Done {
        /// The snapshot.
        snapshot: Snapshot,
        /// How many of the fed bytes belong to it; the rest is live output.
        consumed: usize,
    },
}

/// Where the reader is inside the snapshot.
#[derive(Debug, Clone, Copy)]
enum State {
    /// Reading the 10-byte envelope.
    Envelope,
    /// Reading a record header that starts at `start`.
    Header { start: usize },
    /// Reading the payload of a record whose header starts at `start`.
    Payload {
        /// Where the record's header starts in the buffer.
        start: usize,
        /// The record's tag.
        tag: u16,
        /// The record's payload length.
        len: usize,
        /// The CRC the header declares.
        crc: u32,
    },
}

/// Finds the end of a snapshot in a stream, one read at a time.
///
/// It keeps only bytes that really arrived: a declared length never makes it reserve memory. The caller bounds the
/// time (`Limits::snapshot_wait`); this type bounds the size.
// TEST:rex::snapshot::tests[a_snapshot_is_cut_at_finish_and_the_rest_is_live, one_byte_at_a_time_gives_the_same_snapshot, a_hostile_length_is_refused_before_anything_is_reserved]
pub(crate) struct SnapshotReader {
    /// The most bytes a whole snapshot may have.
    max_total: usize,
    /// The most bytes one record's payload may have.
    max_record: usize,
    /// Everything taken in so far.
    buf: Vec<u8>,
    /// Where the reader is.
    state: State,
    /// The format version, once the envelope has been read.
    version: u16,
    /// Where the `READY` record ended.
    ready_end: Option<usize>,
    /// Records completed so far.
    records: u32,
}

impl SnapshotReader {
    /// Starts reading a snapshot.
    ///
    /// # Parameters
    /// - `max_total`: the largest snapshot accepted, in bytes.
    /// - `max_record`: the largest single record payload accepted, in bytes.
    pub(crate) fn new(max_total: usize, max_record: usize) -> SnapshotReader {
        SnapshotReader {
            max_total,
            max_record,
            buf: Vec::new(),
            state: State::Envelope,
            version: 0,
            ready_end: None,
            records: 0,
        }
    }

    /// How many bytes of the snapshot have arrived.
    // Kept for the benchmark's stream report (a later commit); the attachment itself does not read it.
    #[allow(dead_code)]
    pub(crate) fn received(&self) -> usize {
        self.buf.len()
    }

    /// Takes in more stream bytes.
    ///
    /// # Parameters
    /// - `input`: the bytes that arrived, in order.
    ///
    /// # Returns
    /// [`Step::More`] while the snapshot is unfinished, or [`Step::Done`] with the snapshot and how many of `input`'s
    /// bytes it used. After `Done` or an error the reader must not be fed again.
    ///
    /// # Errors
    /// [`SnapshotError`] when the bytes are not a snapshot, a record is damaged, or a limit is exceeded.
    pub(crate) fn feed(&mut self, input: &[u8]) -> Result<Step, SnapshotError> {
        let mut used = 0;
        loop {
            match self.state {
                State::Envelope => {
                    let take = ENVELOPE_LEN
                        .saturating_sub(self.buf.len())
                        .min(input.len() - used);
                    self.push(&input[used..used + take])?;
                    used += take;
                    // A wrong magic is refused at its first wrong byte, not after ten bytes.
                    let seen = self.buf.len().min(MAGIC.len());
                    if self.buf[..seen] != MAGIC[..seen] {
                        return Err(SnapshotError::NotASnapshot);
                    }
                    if self.buf.len() < ENVELOPE_LEN {
                        return Ok(Step::More);
                    }
                    self.version = u16::from_le_bytes([self.buf[8], self.buf[9]]);
                    self.state = State::Header {
                        start: self.buf.len(),
                    };
                }
                State::Header { start } => {
                    let need = (start + HEADER_LEN) - self.buf.len();
                    let take = need.min(input.len() - used);
                    self.push(&input[used..used + take])?;
                    used += take;
                    if self.buf.len() < start + HEADER_LEN {
                        return Ok(Step::More);
                    }
                    let header = &self.buf[start..start + HEADER_LEN];
                    let tag = u16::from_le_bytes([header[0], header[1]]);
                    let len =
                        u32::from_le_bytes([header[2], header[3], header[4], header[5]]) as usize;
                    let crc = u32::from_le_bytes([header[6], header[7], header[8], header[9]]);
                    // The declared length is checked now, before a single payload byte is read, so a hostile
                    // value (up to 0xFFFF_FFFF) costs nothing.
                    if len > self.max_record
                        || self
                            .buf
                            .len()
                            .checked_add(len)
                            .is_none_or(|end| end > self.max_total)
                    {
                        return Err(SnapshotError::TooLarge);
                    }
                    self.state = State::Payload {
                        start,
                        tag,
                        len,
                        crc,
                    };
                }
                State::Payload {
                    start,
                    tag,
                    len,
                    crc,
                } => {
                    let end = start + HEADER_LEN + len;
                    let take = (end - self.buf.len()).min(input.len() - used);
                    self.push(&input[used..used + take])?;
                    used += take;
                    if self.buf.len() < end {
                        return Ok(Step::More);
                    }
                    let actual = crc32c_pair(
                        &self.buf[start..start + 6],
                        &self.buf[start + HEADER_LEN..end],
                    );
                    if actual != crc {
                        return Err(SnapshotError::Damaged { tag });
                    }
                    self.records += 1;
                    match tag {
                        TAG_READY => self.ready_end = Some(self.buf.len()),
                        TAG_FINISH => {
                            return Ok(Step::Done {
                                snapshot: Snapshot {
                                    version: self.version,
                                    bytes: std::mem::take(&mut self.buf),
                                    ready_end: self.ready_end,
                                    records: self.records,
                                },
                                consumed: used,
                            });
                        }
                        _ => {}
                    }
                    self.state = State::Header {
                        start: self.buf.len(),
                    };
                }
            }
        }
    }

    /// Appends bytes that arrived, within the total limit.
    ///
    /// # Parameters
    /// - `bytes`: the bytes to keep.
    fn push(&mut self, bytes: &[u8]) -> Result<(), SnapshotError> {
        if self
            .buf
            .len()
            .checked_add(bytes.len())
            .is_none_or(|n| n > self.max_total)
        {
            return Err(SnapshotError::TooLarge);
        }
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    /// The memory the reader holds, for tests of the allocation rule.
    #[cfg(test)]
    fn capacity(&self) -> usize {
        self.buf.capacity()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encodes one record: header and payload, with a correct CRC.
    fn record(tag: u16, payload: &[u8]) -> Vec<u8> {
        let mut head = Vec::new();
        head.extend_from_slice(&tag.to_le_bytes());
        head.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        let crc = crc32c_pair(&head, payload);
        head.extend_from_slice(&crc.to_le_bytes());
        head.extend_from_slice(payload);
        head
    }

    /// Encodes a whole snapshot: the envelope, the records, a `READY` record before the last of them, and `FINISH`.
    fn snapshot(version: u16, records: &[(u16, Vec<u8>)]) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&version.to_le_bytes());
        for (tag, payload) in records {
            out.extend(record(*tag, payload));
        }
        out.extend(record(TAG_FINISH, &[]));
        out
    }

    /// A snapshot with a few records of different tags, one of them unknown.
    fn sample() -> Vec<u8> {
        snapshot(
            1,
            &[
                (1, vec![7; 40]),
                (2, vec![8; 100]),
                (0x4000, vec![9; 5]),
                (TAG_READY, vec![]),
                (4, vec![3; 300]),
            ],
        )
    }

    #[test]
    fn the_shape_of_a_snapshot_is_reported() {
        let snap = sample();
        let shape = snapshot_shape(&snap).expect("a whole snapshot has a shape");
        assert_eq!(shape.version, 1);
        assert_eq!(shape.total_bytes, snap.len());
        assert_eq!(shape.ready_end, Some(10 + 50 + 110 + 15 + 10));
        assert_eq!(shape.records, 6);
        // Cut short, followed by live bytes, or damaged: no shape.
        assert_eq!(snapshot_shape(&snap[..snap.len() - 1]), None);
        let mut longer = snap.clone();
        longer.push(b'x');
        assert_eq!(snapshot_shape(&longer), None);
        let mut bad = snap;
        bad[30] ^= 0xff;
        assert_eq!(snapshot_shape(&bad), None);
    }

    #[test]
    fn crc32c_matches_the_known_vectors() {
        // The check value of the CRC-32C parameter set, and the iSCSI test vector for 32 zero bytes (RFC 3720).
        assert_eq!(crc32c_pair(b"123456789", b""), 0xE306_9283);
        assert_eq!(crc32c_pair(b"1234", b"56789"), 0xE306_9283);
        assert_eq!(crc32c_pair(&[0u8; 32], b""), 0x8A91_36AA);
        assert_eq!(crc32c_pair(b"", b""), 0);
    }

    #[test]
    fn a_snapshot_is_cut_at_finish_and_the_rest_is_live() {
        let snap = sample();
        let mut stream = snap.clone();
        stream.extend_from_slice(b"live output \x1b[31mred");
        let mut reader = SnapshotReader::new(1 << 20, 1 << 20);
        let Step::Done { snapshot, consumed } = reader.feed(&stream).unwrap() else {
            panic!("the snapshot did not finish");
        };
        assert_eq!(snapshot.bytes, snap);
        assert_eq!(consumed, snap.len());
        assert_eq!(&stream[consumed..], b"live output \x1b[31mred");
        assert_eq!(snapshot.version, 1);
        assert_eq!(snapshot.records, 6);
        // READY ends after the record of tag 5 (envelope 10 + 10+40 + 10+100 + 10+5 + 10).
        assert_eq!(snapshot.ready_end, Some(10 + 50 + 110 + 15 + 10));
    }

    #[test]
    fn one_byte_at_a_time_gives_the_same_snapshot() {
        let snap = sample();
        let mut stream = snap.clone();
        stream.extend_from_slice(b"tail");
        let mut reader = SnapshotReader::new(1 << 20, 1 << 20);
        let mut done = None;
        for (index, byte) in stream.iter().enumerate() {
            match reader.feed(std::slice::from_ref(byte)).unwrap() {
                Step::More => {}
                Step::Done { snapshot, consumed } => {
                    assert_eq!(consumed, 1);
                    done = Some((snapshot, index));
                    break;
                }
            }
        }
        let (snapshot, index) = done.expect("finished");
        assert_eq!(snapshot.bytes, snap);
        // The reader stopped right at the last byte of the snapshot; `tail` was never fed.
        assert_eq!(index, snap.len() - 1);
    }

    #[test]
    fn every_split_point_gives_the_same_result() {
        let snap = sample();
        let mut stream = snap.clone();
        stream.extend_from_slice(b"xyz");
        for cut in 0..stream.len() {
            let mut reader = SnapshotReader::new(1 << 20, 1 << 20);
            let first = reader.feed(&stream[..cut]).unwrap();
            let (snapshot, rest_at) = match first {
                Step::Done { snapshot, consumed } => (snapshot, consumed),
                Step::More => match reader.feed(&stream[cut..]).unwrap() {
                    Step::Done { snapshot, consumed } => (snapshot, cut + consumed),
                    Step::More => panic!("unfinished at cut {cut}"),
                },
            };
            assert_eq!(snapshot.bytes, snap, "cut {cut}");
            assert_eq!(&stream[rest_at..], b"xyz", "cut {cut}");
        }
    }

    #[test]
    fn a_wrong_magic_is_refused_at_the_first_wrong_byte() {
        for bad in [
            &b"hello world, this is not a snapshot"[..],
            b"GHOSTSNX\x01\x00",
            b"GHOSTX",
        ] {
            let mut reader = SnapshotReader::new(1 << 20, 1 << 20);
            assert_eq!(reader.feed(bad), Err(SnapshotError::NotASnapshot));
        }
        // A prefix of the magic waits for more.
        let mut reader = SnapshotReader::new(1 << 20, 1 << 20);
        assert_eq!(reader.feed(b"GHOST").unwrap(), Step::More);
        // The first wrong byte is enough, even before ten bytes have arrived.
        let mut reader = SnapshotReader::new(1 << 20, 1 << 20);
        assert_eq!(reader.feed(b"x"), Err(SnapshotError::NotASnapshot));
    }

    #[test]
    fn a_damaged_record_fails_its_crc() {
        let good = sample();
        // A flipped payload byte, a flipped tag byte, a flipped CRC byte: every one is caught, wherever it sits.
        for position in [10 + 10 + 3, 10 + 50, 10 + 6, 10 + 50 + 2] {
            let mut bad = good.clone();
            bad[position] ^= 0x01;
            let mut reader = SnapshotReader::new(1 << 20, 1 << 20);
            let result = reader.feed(&bad);
            assert!(
                matches!(result, Err(SnapshotError::Damaged { .. })),
                "position {position}: {result:?}"
            );
        }
        // An unknown tag with a wrong CRC is damaged too: skipping still checks the checksum.
        let mut bad = snapshot(1, &[(0x4000, vec![1, 2, 3])]);
        bad[10 + 10] ^= 0xFF;
        let mut reader = SnapshotReader::new(1 << 20, 1 << 20);
        assert_eq!(
            reader.feed(&bad),
            Err(SnapshotError::Damaged { tag: 0x4000 })
        );
    }

    #[test]
    fn a_hostile_length_is_refused_before_anything_is_reserved() {
        let mut stream = MAGIC.to_vec();
        stream.extend_from_slice(&1u16.to_le_bytes());
        // A header that declares 0xFFFFFFFF payload bytes. Only the header is fed: the refusal does not wait.
        stream.extend_from_slice(&2u16.to_le_bytes());
        stream.extend_from_slice(&u32::MAX.to_le_bytes());
        stream.extend_from_slice(&0u32.to_le_bytes());
        let mut reader = SnapshotReader::new(64 << 20, 32 << 20);
        assert_eq!(reader.feed(&stream), Err(SnapshotError::TooLarge));
        assert!(
            reader.capacity() < 4096,
            "memory was reserved for a declared length"
        );
    }

    #[test]
    fn the_record_and_total_limits_hold() {
        // One record over the record limit is refused at its header.
        let big = snapshot(1, &[(3, vec![0; 2000])]);
        let mut reader = SnapshotReader::new(1 << 20, 1000);
        assert_eq!(reader.feed(&big[..30]), Err(SnapshotError::TooLarge));
        // Many small records over the total limit are refused when the limit is passed.
        let many: Vec<(u16, Vec<u8>)> = (0..50).map(|_| (3, vec![0u8; 100])).collect();
        let long = snapshot(1, &many);
        let mut reader = SnapshotReader::new(1000, 1000);
        assert_eq!(reader.feed(&long), Err(SnapshotError::TooLarge));
        // Exactly the limit is fine.
        let exact = sample();
        let mut reader = SnapshotReader::new(exact.len(), 1000);
        assert!(matches!(reader.feed(&exact).unwrap(), Step::Done { .. }));
        let mut reader = SnapshotReader::new(exact.len() - 1, 1000);
        assert_eq!(reader.feed(&exact), Err(SnapshotError::TooLarge));
    }

    #[test]
    fn a_snapshot_without_finish_stays_unfinished() {
        let whole = sample();
        // Cut before the FINISH record: the reader keeps asking for more and never invents an end.
        let cut = whole.len() - HEADER_LEN;
        let mut reader = SnapshotReader::new(1 << 20, 1 << 20);
        assert_eq!(reader.feed(&whole[..cut]).unwrap(), Step::More);
        assert_eq!(reader.received(), cut);
        // The tail then completes it.
        assert!(matches!(
            reader.feed(&whole[cut..]).unwrap(),
            Step::Done { .. }
        ));
    }

    #[test]
    fn a_snapshot_with_only_finish_is_a_snapshot() {
        let minimal = snapshot(3, &[]);
        let mut reader = SnapshotReader::new(1 << 20, 1 << 20);
        let Step::Done { snapshot, .. } = reader.feed(&minimal).unwrap() else {
            panic!("unfinished");
        };
        assert_eq!(snapshot.version, 3);
        assert_eq!(snapshot.ready_end, None);
        assert_eq!(snapshot.records, 1);
    }

    #[test]
    fn errors_map_to_end_reasons() {
        assert_eq!(
            SnapshotError::TooLarge.end_reason(),
            EndReason::LimitExceeded(LimitKind::Snapshot)
        );
        assert!(matches!(
            SnapshotError::NotASnapshot.end_reason(),
            EndReason::Protocol(_)
        ));
        let EndReason::Protocol(text) = (SnapshotError::Damaged { tag: 2 }).end_reason() else {
            panic!("not a protocol end");
        };
        assert!(text.contains('2'));
    }
}

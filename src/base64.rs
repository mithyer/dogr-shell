//! Standard base64 (RFC 4648, with padding), which herdr-core uses for file bytes and program output and which the
//! commands use for bytes inside JSON.
//!
//! Small enough to keep here instead of a dependency. The decoder is strict: a character outside the alphabet, a
//! wrong length or padding in the middle is an error, so a damaged reply is reported and never half read.

/// The alphabet, by value.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes bytes as padded base64.
///
/// # Parameters
/// - `bytes`: what to encode.
///
/// # Returns
/// The text, four characters for every three bytes (rounded up).
// TEST:base64::tests[round_trips_and_matches_the_rfc_vectors]
pub(crate) fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = match *chunk {
            [a, b, c] => u32::from(a) << 16 | u32::from(b) << 8 | u32::from(c),
            [a, b] => u32::from(a) << 16 | u32::from(b) << 8,
            [a] => u32::from(a) << 16,
            _ => unreachable!("chunks(3) gives one to three bytes"),
        };
        // Four sextets; the ones past the data become padding.
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The value of one alphabet character.
fn value(c: u8) -> Option<u32> {
    match c {
        b'A'..=b'Z' => Some(u32::from(c - b'A')),
        b'a'..=b'z' => Some(u32::from(c - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(c - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decodes padded base64.
///
/// # Parameters
/// - `text`: the encoded text; its length must be a multiple of four.
///
/// # Returns
/// The bytes, or `None` for any damage: a foreign character, a bad length, padding anywhere but the end, or
/// leftover bits that are not zero.
// TEST:base64::tests[refuses_every_kind_of_damage]
pub(crate) fn decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let groups = bytes.len() / 4;
    for (index, group) in bytes.chunks(4).enumerate() {
        let last = index + 1 == groups;
        let padding = group.iter().rev().take_while(|&&c| c == b'=').count();
        // Padding belongs to the last group only, and at most two characters of it.
        if padding > 2 || (padding > 0 && !last) {
            return None;
        }
        let mut n = 0u32;
        for &c in &group[..4 - padding] {
            n = n << 6 | value(c)?;
        }
        n <<= 6 * padding as u32;
        let produced = 3 - padding;
        // Bits that pad a short group must be zero, so one text has one decoding.
        if produced < 3 && n & (0x00ff_ffff >> (8 * produced)) != 0 {
            return None;
        }
        for i in 0..produced {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{decode, encode};

    /// The vectors of RFC 4648 section 10 encode and decode both ways, and every length round-trips.
    // TEST:base64::tests[round_trips_and_matches_the_rfc_vectors]
    #[test]
    fn round_trips_and_matches_the_rfc_vectors() {
        for (plain, text) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encode(plain.as_bytes()), text);
            assert_eq!(decode(text).as_deref(), Some(plain.as_bytes()));
        }
        // Every byte value, in every length from 0 to 300, so each padding case is met many times.
        let all: Vec<u8> = (0..=255u8).cycle().take(300).collect();
        for len in 0..=all.len() {
            assert_eq!(decode(&encode(&all[..len])).as_deref(), Some(&all[..len]));
        }
        assert_eq!(encode(&[0, 1, 2, 3, 250, 251]), "AAECA/r7");
    }

    /// Damaged text is refused as a whole, never half read.
    // TEST:base64::tests[refuses_every_kind_of_damage]
    #[test]
    fn refuses_every_kind_of_damage() {
        for bad in [
            "Zg",        // length is not a multiple of four
            "Z===",      // three characters of padding
            "Zg=a",      // padding inside a group
            "Zg==Zm9v",  // padding in a group that is not the last
            "Zh==",      // leftover bits that are not zero
            "Zm9=",      // the same, with two bytes
            "Zm9*",      // a character outside the alphabet
            "Zm 9",      // a space
            "Zm9v\n",    // a line break at the end
            "Zm9\u{e9}", // a letter outside ASCII
        ] {
            assert_eq!(decode(bad), None, "{bad:?} must be refused");
        }
    }
}

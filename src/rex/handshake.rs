//! The handshake messages of a Rex data connection (design section 6; Rex's own `llms.txt`, "Handshake Messages").
//!
//! Each message is a few bytes in a fixed layout, and integers are little-endian. The client sends a HELLO (with the
//! one-time ticket from `data.connect`) or a RESUME (with the reconnect token and the exact count of stream bytes it
//! used); the server answers with a WELCOME or a REJECT. Everything here is plain data: no I/O, no threads.
//!
//! DOGR: written from the server's documentation and checked against a live server (docs/rex-live-research.md).

use std::time::Duration;

use crate::error::{Error, ErrorKind};

/// The WebSocket subprotocol of a terminal's data stream.
pub(super) const DATA_SUBPROTOCOL: &str = "rex.data.terminal.v1";

/// The `data_ref_id` of a terminal's stream.
pub(super) const DATA_REF: &str = "terminal";

/// The first byte of a HELLO.
const HELLO: u8 = 0x01;
/// The first byte of a RESUME.
const RESUME: u8 = 0x02;
/// The first byte of a WELCOME.
const WELCOME: u8 = 0x81;
/// The first byte of a REJECT.
const REJECT: u8 = 0x82;

/// The size of a WELCOME, which is always exactly this long.
const WELCOME_LEN: usize = 32;

/// What the server said to a HELLO or a RESUME.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Reply {
    /// The stream is open.
    Welcome(Welcome),
    /// The server refused; the byte is the reason (section "Handshake Messages" of Rex's documentation).
    Reject(u8),
}

/// The server's WELCOME.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Welcome {
    /// The token a RESUME on a later connection must carry. Every WELCOME brings a new one.
    pub token: [u8; 16],
    /// How long the server keeps the stream for a resume after the connection dropped.
    pub keep: Duration,
    /// The channel nonce that marks Rex's own messages inside the stream. Never zero, and the same across resumes.
    pub nonce: u64,
}

/// Decodes the ticket of `data.connect`: 22 characters of base64url without padding, which are 16 bytes.
///
/// # Parameters
/// - `text`: the ticket as the server wrote it.
///
/// # Returns
/// The 16 bytes, or `None` when the text has another length or a character outside the base64url alphabet.
// TEST:rex::handshake::tests[a_ticket_is_22_base64url_characters]
pub(super) fn decode_ticket(text: &str) -> Option<[u8; 16]> {
    let text = text.as_bytes();
    if text.len() != 22 {
        return None;
    }
    // Twenty-two characters carry 132 bits; the last four bits are padding and are dropped.
    let mut bits: u32 = 0;
    let mut have = 0u32;
    let mut out = [0u8; 16];
    let mut at = 0;
    for &c in text {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        have += 6;
        if have >= 8 && at < 16 {
            have -= 8;
            out[at] = (bits >> have) as u8;
            at += 1;
            bits &= (1 << have) - 1;
        }
    }
    (at == 16).then_some(out)
}

/// Makes the HELLO that opens a new stream.
///
/// # Parameters
/// - `ticket`: the ticket's 16 bytes.
// TEST:rex::handshake::tests[hello_and_resume_have_the_documented_layout]
pub(super) fn hello(ticket: &[u8; 16]) -> [u8; 17] {
    let mut out = [0u8; 17];
    out[0] = HELLO;
    out[1..].copy_from_slice(ticket);
    out
}

/// Makes the RESUME that continues a stream on a new connection.
///
/// # Parameters
/// - `token`: the reconnect token of the latest WELCOME.
/// - `used`: how many stream bytes the client has used, across every connection of the stream. It must be exact.
// TEST:rex::handshake::tests[hello_and_resume_have_the_documented_layout]
pub(super) fn resume(token: &[u8; 16], used: u64) -> [u8; 25] {
    let mut out = [0u8; 25];
    out[0] = RESUME;
    out[1..17].copy_from_slice(token);
    out[17..].copy_from_slice(&used.to_le_bytes());
    out
}

/// Reads the server's first message after a HELLO or a RESUME.
///
/// # Parameters
/// - `bytes`: the whole binary message.
///
/// # Returns
/// The reply, or a text (without secrets) saying what is wrong with a message that is neither a WELCOME nor a REJECT.
// TEST:rex::handshake::tests[a_welcome_is_32_bytes_and_a_reject_names_its_reason]
pub(super) fn parse_reply(bytes: &[u8]) -> Result<Reply, String> {
    match bytes.first() {
        Some(&WELCOME) => {
            if bytes.len() != WELCOME_LEN {
                return Err(format!(
                    "a WELCOME has {} bytes, not {WELCOME_LEN}",
                    bytes.len()
                ));
            }
            let mut token = [0u8; 16];
            token.copy_from_slice(&bytes[1..17]);
            let mut keep = [0u8; 4];
            keep.copy_from_slice(&bytes[20..24]);
            let mut nonce = [0u8; 8];
            nonce.copy_from_slice(&bytes[24..32]);
            let nonce = u64::from_le_bytes(nonce);
            if nonce == 0 {
                return Err("a WELCOME carries the channel nonce zero".into());
            }
            Ok(Reply::Welcome(Welcome {
                token,
                keep: Duration::from_millis(u64::from(u32::from_le_bytes(keep))),
                nonce,
            }))
        }
        Some(&REJECT) => match bytes.get(1) {
            Some(&reason) => Ok(Reply::Reject(reason)),
            None => Err("a REJECT has no reason".into()),
        },
        Some(other) => Err(format!(
            "the first message of a data stream starts with {other:#04x}"
        )),
        None => Err("the first message of a data stream is empty".into()),
    }
}

/// Turns a REJECT into the error of the call that was refused.
///
/// # Parameters
/// - `reason`: the reason byte.
// TEST:rex::handshake::tests[a_welcome_is_32_bytes_and_a_reject_names_its_reason]
pub(super) fn reject_error(reason: u8) -> Error {
    let (kind, text) = match reason {
        0x01 => (
            ErrorKind::NotFound,
            "the server does not know the ticket (it is used up, expired or not for this client), or its session is gone",
        ),
        0x02 => (
            ErrorKind::Conflict,
            "this client already has a connection to the terminal's data stream",
        ),
        0x03 => (
            ErrorKind::NotFound,
            "the terminal's stream is not available (its block may have closed)",
        ),
        0x04 => (
            ErrorKind::LimitExceeded,
            "the server cannot open another data connection now",
        ),
        0x05 => (
            ErrorKind::Protocol,
            "the server found the data handshake malformed or late",
        ),
        0x06 => (ErrorKind::Protocol, "the server failed to open the stream"),
        0x07 => (
            ErrorKind::Unsupported,
            "the ticket was issued for another data subprotocol",
        ),
        _ => (
            ErrorKind::Protocol,
            "the server refused the data handshake for a reason this library does not know",
        ),
    };
    let mut error = Error::new(kind, text);
    error.backend_code = Some(i64::from(reason));
    error.backend_kind = Some("data_reject".into());
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encodes bytes as base64url without padding, the way the server writes a ticket.
    fn encode(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let mut n = 0u32;
            for (i, b) in chunk.iter().enumerate() {
                n |= u32::from(*b) << (16 - 8 * i);
            }
            let chars = chunk.len() + 1;
            for i in 0..chars {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        out
    }

    #[test]
    fn a_ticket_is_22_base64url_characters() {
        let bytes: [u8; 16] = std::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_add(250));
        let text = encode(&bytes);
        assert_eq!(text.len(), 22);
        assert_eq!(decode_ticket(&text), Some(bytes));
        // Both ends of the alphabet.
        assert_eq!(decode_ticket(&encode(&[0xff; 16])), Some([0xff; 16]));
        assert_eq!(decode_ticket(&encode(&[0; 16])), Some([0; 16]));
        // A wrong length or a character outside the alphabet is refused.
        assert_eq!(decode_ticket(&text[..21]), None);
        assert_eq!(decode_ticket(&format!("{text}A")), None);
        assert_eq!(decode_ticket(&text.replace(&text[3..4], "+")), None);
        assert_eq!(decode_ticket("=====================A"), None);
    }

    #[test]
    fn hello_and_resume_have_the_documented_layout() {
        let hello = hello(&[7; 16]);
        assert_eq!(hello[0], 0x01);
        assert_eq!(&hello[1..], &[7; 16]);
        assert_eq!(hello.len(), 17);
        let resume = resume(&[9; 16], 0x0102_0304_0506_0708);
        assert_eq!(resume.len(), 25);
        assert_eq!(resume[0], 0x02);
        assert_eq!(&resume[1..17], &[9; 16]);
        assert_eq!(&resume[17..], &[8, 7, 6, 5, 4, 3, 2, 1]);
    }

    #[test]
    fn a_welcome_is_32_bytes_and_a_reject_names_its_reason() {
        let mut welcome = vec![0x81];
        welcome.extend_from_slice(&[5; 16]);
        welcome.extend_from_slice(&[0, 0, 0]);
        welcome.extend_from_slice(&60_000u32.to_le_bytes());
        welcome.extend_from_slice(&77u64.to_le_bytes());
        assert_eq!(
            parse_reply(&welcome),
            Ok(Reply::Welcome(Welcome {
                token: [5; 16],
                keep: Duration::from_secs(60),
                nonce: 77,
            }))
        );
        // A wrong length is not a WELCOME, and a nonce of zero is not allowed.
        assert!(parse_reply(&welcome[..31]).is_err());
        let mut longer = welcome.clone();
        longer.push(0);
        assert!(parse_reply(&longer).is_err());
        welcome[24..].fill(0);
        assert!(parse_reply(&welcome).is_err());
        // A REJECT.
        assert_eq!(parse_reply(&[0x82, 0x07]), Ok(Reply::Reject(7)));
        assert!(parse_reply(&[0x82]).is_err());
        assert!(parse_reply(&[]).is_err());
        assert!(parse_reply(&[0x55, 1, 2]).is_err());
        // Every documented reason has a typed error, and the byte stays in `backend_code`.
        for (reason, kind) in [
            (1, ErrorKind::NotFound),
            (2, ErrorKind::Conflict),
            (3, ErrorKind::NotFound),
            (4, ErrorKind::LimitExceeded),
            (5, ErrorKind::Protocol),
            (6, ErrorKind::Protocol),
            (7, ErrorKind::Unsupported),
            (200, ErrorKind::Protocol),
        ] {
            let error = reject_error(reason);
            assert_eq!(error.kind, kind, "reason {reason}");
            assert_eq!(error.backend_code, Some(i64::from(reason)));
        }
    }
}

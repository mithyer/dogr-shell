//! What the file commands carry besides the requests of the services: the answer that says where a file landed, and
//! the base64 reading both the put and the later file writes share (design D40).

use serde::{Deserialize, Serialize};

use crate::base64;
use crate::error::Error;

use super::machine::invalid;

/// Where a file was saved and how many bytes it holds, as the machine that keeps it sees the path.
// TEST:commands_herdr[a_file_is_put_beside_a_terminal]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSaved {
    /// The path of the file on its machine: absolute, so it can be pasted into a terminal of that machine.
    pub path: String,
    /// The number of bytes the file holds.
    pub bytes: u64,
}

/// Reads the content of a file command, which is base64 in JSON so that any bytes fit.
///
/// * `text` - the base64 text.
///
/// Fails with `Protocol` and `ActionRequired::InvalidInput` when the text is not valid base64, before any backend is
/// asked.
// TEST:commands_herdr[a_file_is_put_beside_a_terminal]
pub(crate) fn decode_bytes(text: &str) -> Result<Vec<u8>, Error> {
    base64::decode(text).ok_or_else(|| invalid("the content is not valid base64"))
}

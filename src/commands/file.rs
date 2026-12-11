//! What the file commands share besides the requests of the services: the base64 reading of a put and of the later
//! file writes (design D40). The rule about where a relative path starts (design D41) is in `check.rs`, with the other
//! rules that need no backend.

use crate::base64;
use crate::error::Error;

use super::machine::invalid;

pub use crate::services::FileSaved;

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

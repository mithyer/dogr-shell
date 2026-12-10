//! What the file commands share besides the requests of the services: the base64 reading of a put and of the later
//! file writes (design D40), and the rule about where a relative path starts (design D41).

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

/// Refuses a path that has no sure start: a command that changes a file must say where it lands.
///
/// An absolute path names its file. A relative one starts where the backend runs (the core's folder, or the home
/// folder of another machine), which a person typing a command rarely has in mind, so the person must name the start
/// with `cwd`. A path that begins with `~` is relative too: the core does not expand it.
///
/// * `path` - the file as typed.
/// * `cwd` - where a relative path starts, when the caller gave it.
///
/// Fails with `Protocol` and `ActionRequired::InvalidInput` for a relative path without `cwd` (nothing is sent) and
/// for an empty path or empty `cwd`.
// TEST:commands_herdr[a_file_is_edited_by_exact_text]
#[cfg(feature = "herdr")]
pub(crate) fn needs_a_start(path: &str, cwd: Option<&str>) -> Result<(), Error> {
    if path.is_empty() {
        return Err(invalid("the file needs a path"));
    }
    if cwd.is_some_and(str::is_empty) {
        return Err(invalid("the folder to start from cannot be empty"));
    }
    if !path.starts_with('/') && cwd.is_none() {
        return Err(invalid(format!(
            "{path} is not an absolute path: give the whole path, or the folder it starts from with --cwd"
        )));
    }
    Ok(())
}

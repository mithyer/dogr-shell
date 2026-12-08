//! Turns Rex's control errors into the library's typed [`Error`] (design decision D14).
//!
//! A Rex error looks like `{"code":"not_found","message":"no such block","status":404}`.

use serde_json::Value;

use crate::error::{ActionRequired, Error, ErrorKind};

/// Maps one `error` object of a control response.
///
/// Rex's own message is kept (the words the server wrote), its HTTP-like status goes to `backend_code` and its
/// `code` word to `backend_kind`, so a caller can still branch on the exact reason. A code this library does not
/// know is classified by its status, and an unknown status is a refusal (`Protocol`).
///
/// # Parameters
/// - `method`: the method that failed, for the message when the server gave none.
/// - `error`: the `error` member of the response.
///
/// # Returns
/// The typed error.
// TEST:rex_wire[rex_errors_map_to_typed_errors]
pub(crate) fn rex_error(method: &str, error: &Value) -> Error {
    let code = error.get("code").and_then(Value::as_str);
    let status = error.get("status").and_then(Value::as_i64);
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .map_or_else(|| format!("{method} failed"), str::to_owned);
    let (kind, action) = classify(code, status);
    let mut out = Error::new(kind, message);
    out.backend_code = status;
    out.backend_kind = code.map(str::to_owned);
    out.action = action;
    out
}

/// Chooses the error kind and the action a person can take from the code and the status.
///
/// # Parameters
/// - `code`: the `code` word, when present.
/// - `status`: the `status` number, when present.
fn classify(code: Option<&str>, status: Option<i64>) -> (ErrorKind, Option<ActionRequired>) {
    use ActionRequired as A;
    match code {
        Some("not_found" | "session_not_found") => (ErrorKind::NotFound, None),
        Some("method_not_found" | "not_supported") => (ErrorKind::Unsupported, None),
        Some("conflict" | "client_unavailable") => (ErrorKind::Conflict, None),
        Some("bad_request") => (ErrorKind::Protocol, Some(A::InvalidInput)),
        Some("too_large") => (ErrorKind::LimitExceeded, None),
        Some("revision_too_low") => (ErrorKind::Unsupported, Some(A::Incompatible)),
        Some("timeout") => (ErrorKind::Timeout, None),
        Some("refused") => (ErrorKind::Protocol, None),
        Some("internal") => (ErrorKind::Protocol, None),
        _ => match status {
            Some(404) => (ErrorKind::NotFound, None),
            Some(409) => (ErrorKind::Conflict, None),
            Some(400) => (ErrorKind::Protocol, Some(A::InvalidInput)),
            Some(413) => (ErrorKind::LimitExceeded, None),
            Some(504) => (ErrorKind::Timeout, None),
            _ => (ErrorKind::Protocol, None),
        },
    }
}

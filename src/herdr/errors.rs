//! Turns herdr-core's JSON-RPC errors into the library's typed [`Error`] (design decision D14).
//!
//! A core error looks like `{"code":-32000,"message":"no terminal t9","data":{"kind":"not_found","hint":"..."}}`.

use serde_json::Value;

use crate::error::{ActionRequired, Error, ErrorKind};

/// Maps one JSON-RPC error object.
///
/// The core's own message and hint are kept (they contain no secrets of ours; they are the words the core wrote),
/// its numeric code goes to `backend_code`, and its `data.kind` text to `backend_kind`, so a caller can still branch
/// on the exact reason.
///
/// # Parameters
/// - `method`: the method that failed, for the message when the core gave none.
/// - `error`: the `error` member of the reply.
///
/// # Returns
/// The typed error.
// TEST:herdr_wire[core_errors_map_to_typed_errors]
pub fn rpc_error(method: &str, error: &Value) -> Error {
    let code = error.get("code").and_then(Value::as_i64);
    let kind_text = error.pointer("/data/kind").and_then(Value::as_str);
    let mut message = error
        .get("message")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .map_or_else(|| format!("{method} failed"), str::to_owned);
    if let Some(hint) = error
        .pointer("/data/hint")
        .and_then(Value::as_str)
        .filter(|h| !h.is_empty())
    {
        message = format!("{message} ({hint})");
    }
    let (kind, action) = classify(code, kind_text);
    let mut out = Error::new(kind, message);
    out.backend_code = code;
    out.backend_kind = kind_text.map(str::to_owned);
    out.action = action;
    out
}

/// Chooses the error kind and the action a person can take from the core's code and kind text.
///
/// # Parameters
/// - `code`: the JSON-RPC code, when present.
/// - `kind`: `data.kind`, when present.
fn classify(code: Option<i64>, kind: Option<&str>) -> (ErrorKind, Option<ActionRequired>) {
    use ActionRequired as A;
    match kind {
        Some("not_found" | "machine_unknown") => (ErrorKind::NotFound, None),
        Some("conflict") => (ErrorKind::Conflict, None),
        // `edit_failed`: an exact text of a file edit was not found once; the file is as it was, so reading it again
        // and retrying is what the caller can do.
        Some("edit_failed") => (ErrorKind::Conflict, None),
        Some("name_taken") => (ErrorKind::Conflict, Some(A::NameTaken)),
        Some("already_added") => (ErrorKind::Conflict, Some(A::AlreadyAdded)),
        // `dgrn_missing` (dogr-backend): the program is not installed on the machine that was added.
        Some("hc_missing" | "dgrn_missing") => (ErrorKind::Unsupported, Some(A::BackendMissing)),
        Some("incompatible" | "unsupported_generation") => {
            (ErrorKind::Unsupported, Some(A::Incompatible))
        }
        // `not_text`: the file is not text, which the person can change by naming another one.
        Some("invalid_params" | "not_text") => (ErrorKind::Protocol, Some(A::InvalidInput)),
        // `needs_update`: the other machine's core is too old for the call.
        Some("needs_update") => (ErrorKind::Unsupported, Some(A::Incompatible)),
        // `unavailable` (dogr-backend): the thing asked for cannot be had now or here, for example the stored history of
        // a backend that runs with it off, or a row counted for a width that is still being counted. The backend can
        // do the call in general, but not this time; a caller reads it like a missing capability and asks again later
        // or does without.
        Some("unavailable") => (ErrorKind::Unsupported, None),
        // `cancelled` (dogr-backend): the backend ended the call on request.
        Some("cancelled") => (ErrorKind::Cancelled, None),
        Some("login_needed") => (ErrorKind::Transport, Some(A::LoginNeeded)),
        Some("auth_failed") => (ErrorKind::Transport, Some(A::AuthFailed)),
        Some("host_key") => (ErrorKind::Transport, Some(A::HostKey)),
        Some("unreachable") => (ErrorKind::Transport, Some(A::Unreachable)),
        // JSON-RPC's own "method not found" and "invalid params".
        _ if code == Some(-32601) => (ErrorKind::Unsupported, None),
        _ if code == Some(-32602) => (ErrorKind::Protocol, Some(A::InvalidInput)),
        // A refusal the library does not know a name for: the backend understood the request and said no.
        _ => (ErrorKind::Protocol, None),
    }
}

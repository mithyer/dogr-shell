//! The one typed error every public call returns (design decision D14, section 7.2).

use std::fmt;

use serde::{Deserialize, Serialize};

/// The stable kind of a failure. A caller branches on this, never on the message text.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
// TEST:model_fixtures[fixture_backend_reports_bad_json]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorKind {
    /// The connection or attachment is closed.
    Closed,
    /// A deadline passed. Different from `Closed`: the other side may still be there.
    Timeout,
    /// The backend cannot do this (for example non-UTF-8 input on Rex).
    Unsupported,
    /// The named object does not exist.
    NotFound,
    /// A compare-and-set lost the race. Retrying is the caller's decision.
    Conflict,
    /// The backend broke its protocol or sent data the library cannot read.
    Protocol,
    /// A configured limit was exceeded.
    LimitExceeded,
    /// A mutating request may or may not have been applied; it is never replayed by the library.
    OutcomeUnknown,
    /// The byte stream under the protocol failed.
    Transport,
    /// The caller cancelled the call (its `CancelToken`). The request may still have been sent.
    Cancelled,
}

/// What a person has to do about a machine-admin failure. herdr-core's own reason kinds map onto these.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ActionRequired {
    /// A machine with this name already exists.
    NameTaken,
    /// This machine is already added.
    AlreadyAdded,
    /// The backend program is not installed on the machine.
    BackendMissing,
    /// The backend on the machine is too old or too new for this client.
    Incompatible,
    /// The request itself was malformed.
    InvalidInput,
    /// A file is already at the path and the write was not allowed to replace it.
    FileExists,
    /// The machine needs a login before it can be used.
    LoginNeeded,
    /// The login was refused.
    AuthFailed,
    /// The machine's host key is unknown or changed.
    HostKey,
    /// The machine cannot be reached.
    Unreachable,
    /// A reason this library does not know; the text is the backend's own word for it.
    Other(String),
}

/// What a public call returns on failure. The message never contains secrets.
// TEST:model_fixtures[fixture_backend_reports_bad_json]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Error {
    /// The stable kind.
    pub kind: ErrorKind,
    /// The backend's own numeric code (a JSON-RPC code or a close code), kept for logs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_code: Option<i64>,
    /// The backend's own kind text (herdr `data.kind`), kept so a caller can branch on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_kind: Option<String>,
    /// A text without secrets, for people and logs.
    pub message: String,
    /// What the person can do about it, when the backend says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ActionRequired>,
}

impl Error {
    /// Makes an error with no backend details.
    ///
    /// * `kind` - the stable kind.
    /// * `message` - a text without secrets.
    ///
    /// Returns the error; add details with the `with_*` methods.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            backend_code: None,
            backend_kind: None,
            message: message.into(),
            action: None,
        }
    }

    /// Returns the error with the backend's own numeric code attached.
    pub fn with_backend_code(mut self, code: i64) -> Self {
        self.backend_code = Some(code);
        self
    }

    /// Returns the error with the backend's own kind text attached.
    pub fn with_backend_kind(mut self, kind: impl Into<String>) -> Self {
        self.backend_kind = Some(kind.into());
        self
    }

    /// Returns the error with the action a person can take attached.
    pub fn with_action(mut self, action: ActionRequired) -> Self {
        self.action = Some(action);
        self
    }
}

impl fmt::Display for Error {
    /// Writes `<kind>: <message>`; the backend details are not part of the text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for Error {}

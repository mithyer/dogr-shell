//! The calls a client needs from a running backend, the same for herdr-core and Rex: show the world, start a
//! terminal, attach to it, end it and close the connection. A program that only does these (the `dgrs` tool and its
//! benchmark) goes through the one [`Live`] trait, so it never has to know which backend it talks to.
//!
//! What only one backend has (herdr-core's machines, documents and file puts, Rex's layout) stays on the
//! backend's own connection type; [`Live`] is deliberately the small part both can do today.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::attachment::Attachment;
use crate::cancel::CallOptions;
use crate::error::Error;
use crate::model::{BackendKind, PaneId, ScopedMachineId, Size};
use crate::stream::AttachOptions;
use crate::watch::WorldWatch;

/// How long a call of a [`Live`] connection may take when the caller has no better figure; callers pass their own
/// deadline in [`CallOptions`].
pub const DEFAULT_CALL: Duration = Duration::from_secs(20);

/// A terminal that a [`Live`] connection started or knows.
///
/// A herdr-core terminal is named by its pane. A Rex terminal is a block of a session, and every call on it needs
/// the session too, so both ids are kept.
///
/// It serializes as `{"herdr": <pane id>}` or `{"rex": {"session": ..., "block": ...}}`, and has a short text form
/// for a command line (see the [`fmt::Display`] impl).
// TEST:live_start[a_terminal_started_by_a_live_connection_is_attached_and_stopped]
// TEST:commands_model[a_terminal_has_a_text_form_and_a_json_form]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Terminal {
    /// A herdr-core pane.
    Herdr(PaneId),
    /// A Rex terminal block and the session that holds it.
    Rex {
        /// The session id.
        session: String,
        /// The block id.
        block: String,
    },
}

impl fmt::Display for Terminal {
    /// Writes the text form of the address: `herdr:<native id>` (for example `herdr:t7`) or
    /// `rex:<session id>/<block id>`. Neither id contains a `/`, so the text can be taken apart again; the backend's
    /// own [`crate::commands::Terminals::terminal`] does that, because only it knows the machine a bare id means.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Terminal::Herdr(pane) => write!(f, "herdr:{}", pane.0.native),
            Terminal::Rex { session, block } => write!(f, "rex:{session}/{block}"),
        }
    }
}

/// How a connection was reached; two measurements are only comparable when they went the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    /// The kind of path: `unix-socket` (straight to the backend) or `ssh-forward` (through the system `ssh`).
    pub transport: &'static str,
    /// Processes between the library and the backend: 0 for a socket, 2 for an `ssh` forward (the local `ssh` and the
    /// remote process that keeps the forward open).
    pub hops: u32,
}

impl Route {
    /// A Unix socket on this computer.
    pub const UNIX_SOCKET: Route = Route {
        transport: "unix-socket",
        hops: 0,
    };

    /// A forward made by the system `ssh`.
    pub const SSH_FORWARD: Route = Route {
        transport: "ssh-forward",
        hops: 2,
    };
}

/// What to start with [`Live::start`].
///
/// Every field that a backend cannot honor makes the call fail with `Unsupported` instead of being dropped, so a
/// caller never believes a program or a folder was applied when it was not. Build one with [`StartOptions::new`]
/// and set the fields that are wanted.
// TEST:live_start[a_start_with_a_field_the_backend_cannot_honor_is_refused]
// TEST:commands_model[a_start_option_set_round_trips_through_json]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StartOptions {
    /// The machine to start it on; the backend's own machine when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<ScopedMachineId>,
    /// The program and its arguments; empty starts the machine's own shell.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub argv: Vec<String>,
    /// The working directory there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Labels to put on the terminal. In JSON an object (`{"key": "value"}`).
    #[serde(default, with = "label_pairs", skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<(String, String)>,
    /// The size before the first viewer attaches. A hint: a backend whose terminal takes its size from the first
    /// viewer (Rex) does not use it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Size>,
    /// Environment variables that replace the backend's own for this terminal (herdr-core's `env`). Empty keeps the
    /// backend's environment as it is.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Replace a lost program with a shell in place instead of ending the terminal.
    #[serde(default)]
    pub keep: bool,
}

/// Which fields of [`StartOptions`] a backend applies, answered without a call, so that a client can leave out what it
/// only wants as a default (an environment, labels, keep) and show what the person asked for (a program, a folder)
/// only where it can be honored.
///
/// A field that is `false` makes [`Live::start`] fail with `Unsupported` when it is set; the machine and the size
/// are never listed (a machine of another connection is always refused, and a size is only a hint).
// TEST:live_start[a_backend_says_which_start_fields_it_applies]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct StartSupport {
    /// `argv`: a program other than the machine's own shell.
    pub program: bool,
    /// `cwd`: a working directory.
    pub folder: bool,
    /// `labels`.
    pub labels: bool,
    /// `env`.
    pub env: bool,
    /// `keep`.
    pub keep: bool,
}

impl StartSupport {
    /// Every field is applied (herdr-core).
    pub const ALL: StartSupport = StartSupport {
        program: true,
        folder: true,
        labels: true,
        env: true,
        keep: true,
    };

    /// No field is applied: the backend starts its own shell and nothing else (Rex).
    pub const NONE: StartSupport = StartSupport {
        program: false,
        folder: false,
        labels: false,
        env: false,
        keep: false,
    };
}

/// Writes a list of label pairs as a JSON object and reads it back (a later pair with the same key wins, and the
/// pairs come back sorted by key, because an object has no order).
pub(crate) mod label_pairs {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    /// Serializes the pairs as one object.
    ///
    /// * `pairs` - the label pairs.
    /// * `serializer` - the target format.
    pub fn serialize<S: Serializer>(
        pairs: &[(String, String)],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let map: BTreeMap<&str, &str> = pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        map.serialize(serializer)
    }

    /// Reads one object into pairs sorted by key.
    ///
    /// * `deserializer` - the source format.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<(String, String)>, D::Error> {
        let map = BTreeMap::<String, String>::deserialize(deserializer)?;
        Ok(map.into_iter().collect())
    }
}

impl StartOptions {
    /// Options that start the backend's plain shell, with nothing else set.
    pub fn new() -> Self {
        Self {
            machine: None,
            argv: Vec::new(),
            cwd: None,
            labels: Vec::new(),
            size: None,
            env: BTreeMap::new(),
            keep: false,
        }
    }
}

impl Default for StartOptions {
    fn default() -> Self {
        Self::new()
    }
}

/// What a client needs from a running backend.
///
/// An implementation is shared between threads: the world can be watched while a terminal is attached.
// TEST:live_start[a_terminal_started_by_a_live_connection_is_attached_and_stopped]
pub trait Live: Send + Sync {
    /// Which backend it is.
    fn kind(&self) -> BackendKind;

    /// How it is reached.
    fn route(&self) -> Route;

    /// Starts a watch of the world.
    ///
    /// # Parameters
    /// - `epoch`: the epoch the worlds of this watch carry; a later watch of one connection uses a higher one.
    ///
    /// # Errors
    /// The errors of starting the backend's own watch (`Transport`, `Timeout`, `Closed`).
    fn watch(&self, epoch: u64) -> Result<Box<dyn WorldWatch>, Error>;

    /// Starts a terminal that nobody is attached to yet.
    ///
    /// # Parameters
    /// - `options`: what to start; see [`StartOptions`].
    /// - `call`: deadline and cancellation.
    ///
    /// # Returns
    /// The new terminal.
    ///
    /// # Errors
    /// `Unsupported` for a field the backend cannot honor, `NotFound` for an unknown machine, `Transport`,
    /// `Timeout`, `OutcomeUnknown` (the terminal may exist: look at the world before starting another).
    fn start(&self, options: &StartOptions, call: CallOptions) -> Result<Terminal, Error>;

    /// Which fields of [`StartOptions`] [`Live::start`] applies. A field that is not listed makes a start that sets it
    /// fail with `Unsupported`; no call is made to find out.
    fn start_support(&self) -> StartSupport;

    /// Attaches to a terminal.
    ///
    /// # Parameters
    /// - `terminal`: a terminal of this connection.
    /// - `size`: the size the attachment asks for.
    /// - `options`: how to attach.
    /// - `call`: deadline and cancellation.
    ///
    /// # Errors
    /// `Unsupported` for a terminal of the other backend, plus the errors of the backend's own attach.
    fn attach(
        &self,
        terminal: &Terminal,
        size: Size,
        options: &AttachOptions,
        call: CallOptions,
    ) -> Result<Attachment, Error>;

    /// Ends a terminal.
    ///
    /// A Rex terminal is ended with its session, so this is only meant for a terminal that [`Live::start`] made in
    /// a session of its own.
    ///
    /// # Parameters
    /// - `terminal`: the terminal to end.
    /// - `call`: deadline and cancellation.
    ///
    /// # Errors
    /// `Unsupported` for a terminal of the other backend, `NotFound` when it is gone already, `Transport`,
    /// `Timeout`.
    fn stop(&self, terminal: &Terminal, call: CallOptions) -> Result<(), Error>;

    /// Closes the connection, and the forward under it when there is one. Closing twice is harmless.
    fn close(&self);
}

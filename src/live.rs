//! The calls a client needs from a running backend, the same for herdr-core and Rex: show the world, start a
//! terminal, attach to it, end it and close the connection. A program that only does these (the `dgr` tool and its
//! benchmark) goes through the one [`Live`] trait, so it never has to know which backend it talks to.
//!
//! What only one backend has (herdr-core's machines, documents and file puts, Rex's layout) stays on the
//! backend's own connection type; [`Live`] is deliberately the small part both can do today.

use std::time::Duration;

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
// TEST:live_start[a_terminal_started_by_a_live_connection_is_attached_and_stopped]
#[derive(Debug, Clone, PartialEq, Eq)]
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
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StartOptions {
    /// The machine to start it on; the backend's own machine when absent.
    pub machine: Option<ScopedMachineId>,
    /// The program and its arguments; empty starts the machine's own shell.
    pub argv: Vec<String>,
    /// The working directory there.
    pub cwd: Option<String>,
    /// Labels to put on the terminal.
    pub labels: Vec<(String, String)>,
    /// The size before the first viewer attaches. A hint: a backend whose terminal takes its size from the first
    /// viewer (Rex) does not use it.
    pub size: Option<Size>,
    /// Replace a lost program with a shell in place instead of ending the terminal.
    pub keep: bool,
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

//! A Rex connection as a [`Live`]: the six calls both backends share, made on one [`RexConnection`].

#[cfg(unix)]
use std::sync::Arc;

use serde_json::{Value, json};

use crate::attachment::Attachment;
use crate::cancel::CallOptions;
use crate::error::{Error, ErrorKind};
use crate::live::{Live, Route, StartOptions, StartSupport, Terminal};
use crate::model::{BackendKind, ConnectionId, Size};
use crate::stream::AttachOptions;
use crate::watch::WorldWatch;

use super::control::RexConnection;
#[cfg(unix)]
use super::tunnel::{OverSsh, SshTunnel};
use super::watch::{Watch, WatchConfig};

/// The terminal creator's shell flavor of Rex.
const SHELL_FLAVOR: &str = "com.superlogical.terminal.shell";

/// A Rex connection that can be used through [`Live`].
// TEST:live_start[a_terminal_started_by_a_live_connection_is_attached_and_stopped]
pub struct RexLive {
    /// The control connection.
    connection: RexConnection,
    /// The id the connection's worlds carry.
    id: ConnectionId,
    /// The name of the server's machine in the world.
    machine_name: String,
    /// The forward the connection runs over, when it is one.
    #[cfg(unix)]
    tunnel: Option<Arc<SshTunnel>>,
    /// How the connection was reached.
    route: Route,
}

impl RexLive {
    /// Wraps a connection that was opened on a socket of this computer.
    ///
    /// # Parameters
    /// - `connection`: an open connection; this value owns it from now on.
    /// - `id`: the id the connection's worlds carry.
    pub fn new(connection: RexConnection, id: ConnectionId) -> RexLive {
        RexLive {
            connection,
            id,
            machine_name: "rex".to_owned(),
            #[cfg(unix)]
            tunnel: None,
            route: Route::UNIX_SOCKET,
        }
    }

    /// Wraps a connection that was opened through an `ssh` forward; closing it closes the forward too.
    ///
    /// # Parameters
    /// - `over`: what [`super::open_over_ssh`] returned.
    /// - `id`: the id the connection's worlds carry.
    #[cfg(unix)]
    pub fn over_ssh(over: OverSsh, id: ConnectionId) -> RexLive {
        RexLive {
            connection: over.connection,
            id,
            machine_name: "rex".to_owned(),
            tunnel: Some(over.tunnel),
            route: Route::SSH_FORWARD,
        }
    }

    /// Sets the name the server's machine has in the world.
    ///
    /// # Parameters
    /// - `name`: the name to show; "rex" when this is not called.
    pub fn with_machine_name(mut self, name: impl Into<String>) -> RexLive {
        self.machine_name = name.into();
        self
    }

    /// The name the server's machine has in the world and in the machine list.
    pub(super) fn machine_name(&self) -> &str {
        &self.machine_name
    }

    /// The connection underneath, for the calls that only Rex has.
    pub fn connection(&self) -> &RexConnection {
        &self.connection
    }

    /// Starts a watch as its concrete type, which also knows the session of every terminal block (the `Live` form
    /// hides that).
    ///
    /// # Parameters
    /// - `epoch`: the epoch the worlds of this watch carry.
    ///
    /// # Errors
    /// The errors of starting the watch.
    pub(super) fn start_watch(&self, epoch: u64) -> Result<Watch, Error> {
        let mut config = WatchConfig::new(self.id.clone(), epoch);
        config.machine_name = self.machine_name.clone();
        Watch::start(&self.connection, config)
    }

    /// Closes one terminal block and leaves its session, and the session's other blocks, alone.
    ///
    /// [`Live::stop`] ends the whole session, which is right for a terminal that [`Live::start`] made (that session
    /// holds nothing else) but not for a block that sits among others in a session a person made.
    ///
    /// # Parameters
    /// - `session`: the session that holds the block.
    /// - `block`: the block to close.
    /// - `call`: deadline and cancellation; the call is a changing one, whatever the options say.
    ///
    /// # Errors
    /// `NotFound` for an unknown session or block, `Transport`, `Timeout`, `OutcomeUnknown` (the block may be closed).
    // TEST:live_start[a_rex_block_is_closed_without_ending_its_session]
    pub fn close_block(&self, session: &str, block: &str, call: CallOptions) -> Result<(), Error> {
        self.connection
            .session_call(
                session,
                "block.close",
                json!({ "session_id": session, "block_id": block }),
                CallOptions {
                    mutating: true,
                    ..call
                },
            )
            .map(|_| ())
    }
}

/// Reads a text field of a reply that must have it.
fn text(value: &Value, what: &str) -> Result<String, Error> {
    value.as_str().map(str::to_owned).ok_or_else(|| {
        Error::new(
            ErrorKind::Protocol,
            format!("session.create answered without {what}"),
        )
    })
}

impl Live for RexLive {
    fn kind(&self) -> BackendKind {
        BackendKind::Rex
    }

    fn route(&self) -> Route {
        self.route
    }

    fn watch(&self, epoch: u64) -> Result<Box<dyn WorldWatch>, Error> {
        Ok(Box::new(self.start_watch(epoch)?))
    }

    fn start_support(&self) -> StartSupport {
        // Rex starts its own shell; the check in `start` refuses every field this lists as `false`.
        StartSupport::NONE
    }

    fn start(&self, options: &StartOptions, call: CallOptions) -> Result<Terminal, Error> {
        // Nothing is dropped silently: a field Rex cannot apply is an error.
        let own_machine = options
            .machine
            .as_ref()
            .is_none_or(|machine| machine.connection == self.id);
        if !own_machine {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "a Rex connection starts terminals on its own server only",
            ));
        }
        if !options.argv.is_empty()
            || options.cwd.is_some()
            || !options.labels.is_empty()
            || !options.env.is_empty()
            || options.keep
        {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "Rex starts its own shell: a program, a folder, labels, an environment and keep are not supported",
            ));
        }
        // A Rex terminal takes its size from the first controller that attaches, so `options.size` is not sent.
        let reply = self.connection.call(
            "session.create",
            json!({
                "label": "dogr-shell",
                "initial_windows": [{
                    "window_label": "shell",
                    "layout": {"block": {"flavor": SHELL_FLAVOR}}
                }]
            }),
            call,
        )?;
        Ok(Terminal::Rex {
            session: text(&reply["session_id"], "a session id")?,
            block: text(&reply["initial_windows"][0]["block_ids"][0], "a block id")?,
        })
    }

    fn attach(
        &self,
        terminal: &Terminal,
        size: Size,
        options: &AttachOptions,
        call: CallOptions,
    ) -> Result<Attachment, Error> {
        let Terminal::Rex { session, block } = terminal else {
            return Err(Error::new(ErrorKind::Unsupported, "not a Rex terminal"));
        };
        self.connection
            .attach_block(session, block, size, options, call)
    }

    fn stop(&self, terminal: &Terminal, call: CallOptions) -> Result<(), Error> {
        let Terminal::Rex { session, .. } = terminal else {
            return Err(Error::new(ErrorKind::Unsupported, "not a Rex terminal"));
        };
        // `start` makes a session that holds only this terminal, so destroying the session ends the shell too.
        self.connection
            .call("session.destroy", json!({ "session_id": session }), call)
            .map(|_| ())
    }

    fn close(&self) {
        self.connection.close();
        #[cfg(unix)]
        if let Some(tunnel) = &self.tunnel {
            tunnel.close();
        }
    }
}

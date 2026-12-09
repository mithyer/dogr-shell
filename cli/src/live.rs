//! The live side of the tool: a connection to a running herdr-core or Rex server that can show the world, start a
//! shell and attach to it. `info`, `world`, `watch` and the benchmark all go through the one [`Live`] trait, so no
//! command has to know which backend it talks to (the same idea as the desktop's single UI over both).
//!
//! The two backends are reached over Unix sockets, so their implementations are Unix only (module `unix`); the trait
//! and the way a source is opened are the same everywhere, and on another system opening a live source is a clear
//! error.

use std::path::PathBuf;
use std::time::Duration;

use dogr_shell::watch::{WatchState, WorldWatch};
use dogr_shell::{AttachOptions, Attachment, BackendKind, Error, ErrorKind, PaneId, Size, World};

use crate::source::Source;

/// How long a step (a call, the first world) may take before it is an error.
pub const STEP: Duration = Duration::from_secs(20);

/// A terminal the tool started.
#[derive(Debug, Clone)]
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

/// How the tool reaches the backend; part of every benchmark record, because two numbers are only comparable when
/// they went the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    /// The kind of path: `unix-socket` (straight to the backend) or `ssh-forward` (through the system `ssh`).
    pub transport: &'static str,
    /// Processes between the library and the backend: 0 for a socket, 2 for an `ssh` forward (the local `ssh` and the
    /// remote process that keeps the forward open).
    pub hops: u32,
}

/// What the tool needs from a running backend.
pub trait Live: Send + Sync {
    /// Which backend it is.
    fn kind(&self) -> BackendKind;

    /// How it is reached.
    fn route(&self) -> Route;

    /// Starts a watch of the world.
    ///
    /// * `epoch` - the epoch the worlds of this watch carry; a new watch of one connection uses a higher one.
    fn watch(&self, epoch: u64) -> Result<Box<dyn WorldWatch>, Error>;

    /// Starts a shell that nobody is attached to yet.
    ///
    /// * `size` - the size the terminal has before the first viewer.
    fn start_shell(&self, size: Size) -> Result<Terminal, Error>;

    /// Attaches to a terminal.
    ///
    /// * `terminal` - a terminal this connection started.
    /// * `size` - the size the attachment asks for.
    /// * `options` - how to attach.
    fn attach(
        &self,
        terminal: &Terminal,
        size: Size,
        options: &AttachOptions,
    ) -> Result<Attachment, Error>;

    /// Ends a terminal this connection started; a failure is ignored (it may be gone already).
    ///
    /// * `terminal` - the terminal to end.
    fn stop_terminal(&self, terminal: &Terminal);

    /// Closes the connection (and the forward under it, when there is one).
    fn close(&self);
}

/// Reads one snapshot of the world of a live backend: starts a watch, waits for its first world and returns it.
///
/// * `live` - the connection.
///
/// Returns the world (its `backend` field says what the backend is), the reason the watch ended, or a timeout error.
// TEST:live_cli[a_scratch_core_is_shown_and_watched, a_scratch_rex_is_shown_and_watched]
pub fn snapshot(live: &dyn Live) -> Result<World, Error> {
    let watch = live.watch(1)?;
    if let Some(world) = watch.wait_newer(None, STEP) {
        return Ok(world);
    }
    match watch.state() {
        WatchState::Ended(error) => Err(error),
        WatchState::Live => Err(Error::new(ErrorKind::Timeout, "no world arrived in time")),
    }
}

/// The settings of the system `ssh` the tool runs for an `ssh://` address.
#[derive(Debug, Clone, Default)]
pub struct SshFlags {
    /// `ssh -F <file>`.
    pub config: Option<PathBuf>,
    /// `ssh -i <file>`.
    pub identity: Option<PathBuf>,
}

/// Opens the live backend a source names.
///
/// * `source` - a `--socket` or `--rex` source.
/// * `ssh` - the settings of the system `ssh`.
///
/// Returns the connection, or the error of opening it; a stub or a fixture is refused (nothing can be attached to
/// data).
// TEST:live_cli[a_scratch_core_is_shown_and_watched, a_scratch_rex_is_shown_and_watched]
pub fn open(source: &Source, ssh: &SshFlags) -> Result<Box<dyn Live>, Error> {
    if !source.is_live() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "a stub or a world file has no terminals; use --socket or --rex",
        ));
    }
    open_backend(source, ssh)
}

/// Opens a running backend (Unix).
#[cfg(unix)]
fn open_backend(source: &Source, ssh: &SshFlags) -> Result<Box<dyn Live>, Error> {
    use crate::source::RexAddress;
    match source {
        Source::Socket(path) => Ok(Box::new(unix::HerdrLive::open(path)?)),
        Source::Rex(RexAddress::Unix(path)) => Ok(Box::new(unix::RexLive::open_unix(path)?)),
        Source::Rex(RexAddress::Ssh(target)) => Ok(Box::new(unix::RexLive::open_ssh(target, ssh)?)),
        Source::Stub(_) | Source::Fixture(_) => unreachable!("checked by `open`"),
    }
}

/// Opening a running backend needs a Unix socket.
#[cfg(not(unix))]
fn open_backend(_source: &Source, _ssh: &SshFlags) -> Result<Box<dyn Live>, Error> {
    Err(Error::new(
        ErrorKind::Unsupported,
        "a running backend is reached over a Unix socket; this system has none",
    ))
}

/// The implementations (Unix only).
#[cfg(unix)]
mod unix {
    use std::path::Path;
    use std::sync::Arc;

    use dogr_shell::herdr;
    use dogr_shell::rex::{
        self, RemoteSocket, RexConnection, SshTunnel, TunnelOptions, UnixDialer,
    };
    use dogr_shell::ssh::{SshOptions, SshTarget};
    use dogr_shell::transport::UnixTransport;
    use dogr_shell::{
        CallOptions, ConnectionId, Limits, Origin, RunOptions, ScopedMachineId, TerminalAdmin,
    };
    use serde_json::json;

    use super::*;

    /// The terminal creator's shell flavor of Rex.
    const REX_SHELL: &str = "com.superlogical.terminal.shell";

    /// A herdr-core connection straight over the core's own socket.
    pub struct HerdrLive {
        /// The connection.
        connection: herdr::Connection,
        /// The machine the core runs on; terminals start there.
        machine: ScopedMachineId,
    }

    impl HerdrLive {
        /// Connects to a core's socket and finds the machine terminals will run on.
        ///
        /// * `path` - the absolute path of the core's socket.
        pub(super) fn open(path: &Path) -> Result<HerdrLive, Error> {
            let connection = herdr::Connection::open(
                Box::new(UnixTransport::connect(path)),
                herdr::OpenOptions {
                    limits: Limits::default(),
                    cancel: None,
                },
            )?;
            // The machine id is only known from the world, so one watch is started and dropped again.
            let watch = herdr::Watch::start(
                &connection,
                herdr::WatchConfig::new(ConnectionId::new("dgr-open"), 1),
            )?;
            let world = watch
                .wait_newer(None, STEP)
                .unwrap_or_else(|| watch.world());
            let machine = world
                .machines
                .iter()
                .find(|m| m.origin == Origin::Host)
                .map(|m| m.id.clone())
                .ok_or_else(|| {
                    Error::new(
                        ErrorKind::NotFound,
                        "the core reports no machine of its own",
                    )
                })?;
            drop(watch);
            Ok(HerdrLive {
                connection,
                machine,
            })
        }
    }

    /// The shell a herdr terminal runs: zsh without the user's setup, or `sh` where there is no zsh.
    fn herdr_shell() -> Vec<String> {
        if Path::new("/bin/zsh").exists() {
            vec!["/bin/zsh".into(), "-f".into()]
        } else {
            vec!["/bin/sh".into(), "-i".into()]
        }
    }

    impl Live for HerdrLive {
        fn kind(&self) -> BackendKind {
            BackendKind::Herdr
        }

        fn route(&self) -> Route {
            Route {
                transport: "unix-socket",
                hops: 0,
            }
        }

        fn watch(&self, epoch: u64) -> Result<Box<dyn WorldWatch>, Error> {
            let config = herdr::WatchConfig::new(ConnectionId::new("dgr"), epoch);
            Ok(Box::new(herdr::Watch::start(&self.connection, config)?))
        }

        fn start_shell(&self, size: Size) -> Result<Terminal, Error> {
            let mut options = RunOptions::shell(self.machine.clone());
            options.argv = herdr_shell();
            options.size = Some(size);
            options.labels = vec![("dgr.bench".to_owned(), "1".to_owned())];
            let pane = self
                .connection
                .run(&options, CallOptions::with_timeout(STEP))?;
            Ok(Terminal::Herdr(pane))
        }

        fn attach(
            &self,
            terminal: &Terminal,
            size: Size,
            options: &AttachOptions,
        ) -> Result<Attachment, Error> {
            let Terminal::Herdr(pane) = terminal else {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "not a herdr-core terminal",
                ));
            };
            self.connection
                .attach(pane, size, options, CallOptions::with_timeout(STEP))
        }

        fn stop_terminal(&self, terminal: &Terminal) {
            if let Terminal::Herdr(pane) = terminal {
                let _ = self.connection.kill(pane, CallOptions::with_timeout(STEP));
            }
        }

        fn close(&self) {
            self.connection.close();
        }
    }

    /// A Rex connection over a local socket, or over an `ssh` forward.
    pub struct RexLive {
        /// The control connection.
        connection: RexConnection,
        /// The forward the connection runs over, when it is one.
        tunnel: Option<Arc<SshTunnel>>,
        /// How it was reached.
        route: Route,
    }

    impl RexLive {
        /// Connects to a Rex socket on this computer.
        ///
        /// * `path` - the absolute path of the server's socket.
        pub(super) fn open_unix(path: &Path) -> Result<RexLive, Error> {
            let connection = RexConnection::open(Arc::new(UnixDialer::new(path)), rex_options())?;
            Ok(RexLive {
                connection,
                tunnel: None,
                route: Route {
                    transport: "unix-socket",
                    hops: 0,
                },
            })
        }

        /// Connects to a Rex server on another computer through one `ssh` forward.
        ///
        /// * `target` - the computer to log in to.
        /// * `flags` - the settings of the system `ssh`.
        pub(super) fn open_ssh(target: &SshTarget, flags: &SshFlags) -> Result<RexLive, Error> {
            let ssh = SshOptions {
                config_file: flags.config.clone(),
                identity_file: flags.identity.clone(),
                ..SshOptions::default()
            };
            let tunnel = TunnelOptions {
                ssh,
                remote: RemoteSocket::Discover,
                ..TunnelOptions::default()
            };
            let over = rex::open_over_ssh(target, tunnel, rex_options())?;
            Ok(RexLive {
                connection: over.connection,
                tunnel: Some(over.tunnel),
                route: Route {
                    transport: "ssh-forward",
                    hops: 2,
                },
            })
        }
    }

    /// How this tool names itself to a Rex server (the server lists it among its clients).
    fn rex_options() -> rex::OpenOptions {
        rex::OpenOptions {
            client_name: "dgr".to_owned(),
            ..rex::OpenOptions::default()
        }
    }

    impl Live for RexLive {
        fn kind(&self) -> BackendKind {
            BackendKind::Rex
        }

        fn route(&self) -> Route {
            self.route
        }

        fn watch(&self, epoch: u64) -> Result<Box<dyn WorldWatch>, Error> {
            let mut config = rex::WatchConfig::new(ConnectionId::new("dgr"), epoch);
            config.machine_name = "rex".to_owned();
            Ok(Box::new(rex::Watch::start(&self.connection, config)?))
        }

        fn start_shell(&self, _size: Size) -> Result<Terminal, Error> {
            // A Rex terminal takes its size from the first controller that attaches, so `_size` is not sent here.
            let reply = self.connection.call(
                "session.create",
                json!({
                    "label": "dgr-bench",
                    "initial_windows": [{
                        "window_label": "bench",
                        "layout": {"block": {"flavor": REX_SHELL}}
                    }]
                }),
                CallOptions::with_timeout(STEP),
            )?;
            let text = |value: &serde_json::Value| {
                value.as_str().map(str::to_owned).ok_or_else(|| {
                    Error::new(ErrorKind::Protocol, "session.create answered without an id")
                })
            };
            Ok(Terminal::Rex {
                session: text(&reply["session_id"])?,
                block: text(&reply["initial_windows"][0]["block_ids"][0])?,
            })
        }

        fn attach(
            &self,
            terminal: &Terminal,
            size: Size,
            options: &AttachOptions,
        ) -> Result<Attachment, Error> {
            let Terminal::Rex { session, block } = terminal else {
                return Err(Error::new(ErrorKind::Unsupported, "not a Rex terminal"));
            };
            self.connection.attach_block(
                session,
                block,
                size,
                options,
                CallOptions::with_timeout(STEP),
            )
        }

        fn stop_terminal(&self, terminal: &Terminal) {
            // The session holds only this terminal, so destroying it ends the shell too.
            if let Terminal::Rex { session, .. } = terminal {
                let _ = self.connection.call(
                    "session.destroy",
                    json!({ "session_id": session }),
                    CallOptions::with_timeout(STEP),
                );
            }
        }

        fn close(&self) {
            self.connection.close();
            if let Some(tunnel) = &self.tunnel {
                tunnel.close();
            }
        }
    }
}

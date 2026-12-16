//! The live side of the tool: a connection to a running herdr-core or Rex server that can show the world, start a
//! shell and attach to it. `info`, `world`, `watch` and the benchmark all go through the one [`Live`] trait, so no
//! command has to know which backend it talks to (the same idea as the desktop's single UI over both).
//!
//! The two backends are reached over Unix sockets, so their implementations are Unix only (module `unix`); the trait
//! and the way a source is opened are the same everywhere, and on another system opening a live source is a clear
//! error.

use std::path::PathBuf;
use std::time::Duration;

pub use dogr_shell::commands::Terminals;
pub use dogr_shell::live::{Live, Route, StartOptions, Terminal};
use dogr_shell::watch::WatchState;
use dogr_shell::{CallOptions, Error, ErrorKind, Size, World};

use crate::source::Source;

/// How long a step (a call, the first world) may take before it is an error.
pub const STEP: Duration = Duration::from_secs(20);

/// The deadline every call of the tool has.
pub fn call() -> CallOptions {
    CallOptions::with_timeout(STEP)
}

/// Starts the shell a benchmark runs in, with what each backend needs for it.
///
/// A herdr-core terminal starts zsh without the user's setup (or `sh` where there is no zsh) and carries a label
/// that says a benchmark made it. A Rex terminal is its server's own shell.
///
/// * `live` - the connection.
/// * `size` - the size the terminal has before the first viewer.
///
/// Returns the terminal, or the error of starting it.
// TEST:live_bench[first_byte_and_echo_run_on_both_backends]
pub fn start_shell(live: &dyn Live, size: Size) -> Result<Terminal, Error> {
    let mut options = StartOptions::new();
    options.size = Some(size);
    if live.kind().speaks_herdr() {
        options.argv = if std::path::Path::new("/bin/zsh").exists() {
            vec!["/bin/zsh".into(), "-f".into()]
        } else {
            vec!["/bin/sh".into(), "-i".into()]
        };
        options.labels = vec![("dgr.bench".to_owned(), "1".to_owned())];
    }
    live.start(&options, call())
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
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshFlags {
    /// `ssh -F <file>`.
    pub config: Option<PathBuf>,
    /// `ssh -i <file>`.
    pub identity: Option<PathBuf>,
}

/// Opens the live backend a source names. What comes back is a [`Terminals`], which is also a [`Live`] (a `&dyn
/// Terminals` is used where a `&dyn Live` is wanted).
///
/// * `source` - a `--herdr` or `--rex` source.
/// * `ssh` - the settings of the system `ssh`.
///
/// Returns the connection, or the error of opening it; a stub or a fixture is refused (nothing can be attached to
/// data).
// TEST:live_cli[a_scratch_core_is_shown_and_watched, a_scratch_rex_is_shown_and_watched]
pub fn open(source: &Source, ssh: &SshFlags) -> Result<Box<dyn Terminals>, Error> {
    if !source.is_live() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "a stub or a world file has no terminals; use --herdr, --dogr-backend or --rex",
        )
        .with_action(dogr_shell::ActionRequired::InvalidInput));
    }
    open_backend(source, ssh)
}

/// The absolute path of the socket a scratch backend listens on: what a forward of it must reach.
///
/// * `source` - a `--herdr` or Unix `--rex` source.
///
/// Returns the path, or an error for a source with no socket on this computer.
#[cfg(unix)]
pub(crate) fn backend_socket(source: &Source) -> Result<&std::path::Path, Error> {
    use crate::source::RexAddress;
    match source {
        Source::Socket(path) | Source::Dogr(path) | Source::Rex(RexAddress::Unix(path)) => Ok(path),
        _ => Err(Error::new(
            ErrorKind::Unsupported,
            "only a backend on a socket of this computer can be forwarded",
        )
        .with_action(dogr_shell::ActionRequired::InvalidInput)),
    }
}

/// Opens a backend through one `ssh` forward of its socket to a scratch server (design D48): the same backend, reached
/// the way a person's machine on another computer is, with two hops in the route.
///
/// * `source` - a `--herdr` or Unix `--rex` source; the forward reaches that socket.
/// * `forward` - the scratch `sshd` to log in to.
///
/// Returns the connection, which owns the forward (closing it ends the forward), or the error of opening either.
// TEST:live_transport[the_scratch_sshd_forwards_a_socket_and_is_cut]
#[cfg(unix)]
pub fn open_forwarded(
    source: &Source,
    forward: &crate::sshd::Forward,
) -> Result<Box<dyn Terminals>, Error> {
    let tunnel = forward.open_tunnel(backend_socket(source)?)?;
    open_on_tunnel(source, tunnel)
}

/// Opens a backend on a forward that is already open, so a caller can time the forward and the connection apart.
///
/// * `source` - the source whose socket the forward reaches (it only says which backend this is).
/// * `tunnel` - the open forward. The connection holds it; closing the connection ends it too. When this returns an
///   error the caller still holds the forward and closes it.
///
/// Returns the connection, or the error of opening it.
// TEST:live_transport[the_scratch_sshd_forwards_a_socket_and_is_cut]
#[cfg(unix)]
pub fn open_on_tunnel(
    source: &Source,
    tunnel: std::sync::Arc<dogr_shell::rex::SshTunnel>,
) -> Result<Box<dyn Terminals>, Error> {
    use dogr_shell::BackendKind;
    match source {
        Source::Socket(_) => unix::herdr_over(tunnel, BackendKind::Herdr),
        Source::Dogr(_) => unix::herdr_over(tunnel, BackendKind::DogrBackend),
        Source::Rex(_) => unix::rex_over(tunnel),
        Source::Stub(_) | Source::Fixture(_) => Err(Error::new(
            ErrorKind::Unsupported,
            "a stub or a world file has no terminals; use --herdr, --dogr-backend or --rex",
        )
        .with_action(dogr_shell::ActionRequired::InvalidInput)),
    }
}

/// Opens a running backend (Unix).
#[cfg(unix)]
fn open_backend(source: &Source, ssh: &SshFlags) -> Result<Box<dyn Terminals>, Error> {
    use dogr_shell::BackendKind;

    use crate::source::RexAddress;
    match source {
        Source::Socket(path) => unix::herdr(path, BackendKind::Herdr),
        Source::Dogr(path) => unix::herdr(path, BackendKind::DogrBackend),
        Source::Rex(RexAddress::Unix(path)) => unix::rex_unix(path),
        Source::Rex(RexAddress::Ssh(target)) => unix::rex_ssh(target, ssh),
        Source::Stub(_) | Source::Fixture(_) => unreachable!("checked by `open`"),
    }
}

/// Opening a running backend needs a Unix socket.
#[cfg(not(unix))]
fn open_backend(_source: &Source, _ssh: &SshFlags) -> Result<Box<dyn Terminals>, Error> {
    Err(Error::new(
        ErrorKind::Unsupported,
        "a running backend is reached over a Unix socket; this system has none",
    ))
}

/// The implementations (Unix only): how the tool opens each kind of source.
#[cfg(unix)]
mod unix {
    use std::path::Path;
    use std::sync::Arc;

    use dogr_shell::herdr::{self, HerdrLive};
    use dogr_shell::rex::{
        self, OverSsh, RemoteSocket, RexConnection, RexLive, SshTunnel, TunnelOptions, UnixDialer,
    };
    use dogr_shell::ssh::{SshOptions, SshTarget};
    use dogr_shell::transport::UnixTransport;
    use dogr_shell::{BackendKind, ConnectionId, Error, ErrorKind, Limits};

    use super::{Route, STEP, SshFlags, Terminals};

    /// The id the connection's worlds carry.
    fn connection_id() -> ConnectionId {
        ConnectionId::new("dgrs")
    }

    /// Connects to the socket of a core that speaks the herdr protocol.
    ///
    /// * `path` - the absolute path of the core's socket.
    /// * `kind` - which core it is (herdr-core or dogr-backend): the connection reports it, and a dogr-backend also
    ///   answers the history commands.
    pub(super) fn herdr(path: &Path, kind: BackendKind) -> Result<Box<dyn Terminals>, Error> {
        let connection = herdr::Connection::open_as(
            Box::new(UnixTransport::connect(path)),
            herdr::OpenOptions {
                limits: Limits::default(),
                cancel: None,
            },
            kind,
        )?;
        Ok(Box::new(HerdrLive::new(
            connection,
            connection_id(),
            Route::UNIX_SOCKET,
            STEP,
        )?))
    }

    /// Connects to a core through an open `ssh` forward of its socket.
    ///
    /// * `tunnel` - the forward; the connection holds it and ends it when it is closed.
    /// * `kind` - which core the forward reaches (herdr-core or dogr-backend).
    pub(super) fn herdr_over(
        tunnel: Arc<SshTunnel>,
        kind: BackendKind,
    ) -> Result<Box<dyn Terminals>, Error> {
        // The tool opens its forwards with the default local end, which is a socket on every system it runs on.
        let socket = tunnel
            .local_socket()
            .ok_or_else(|| Error::new(ErrorKind::Transport, "the forward has no local socket"))?;
        let connection = herdr::Connection::open_as(
            Box::new(UnixTransport::connect(socket)),
            herdr::OpenOptions {
                limits: Limits::default(),
                cancel: None,
            },
            kind,
        )?;
        let ends = tunnel.clone();
        Ok(Box::new(
            HerdrLive::new(connection, connection_id(), Route::SSH_FORWARD, STEP)?
                .with_cleanup(Box::new(move || ends.close())),
        ))
    }

    /// Connects to a Rex server through an open `ssh` forward of its socket.
    ///
    /// * `tunnel` - the forward; the connection holds it and ends it when it is closed.
    pub(super) fn rex_over(tunnel: Arc<SshTunnel>) -> Result<Box<dyn Terminals>, Error> {
        let connection = RexConnection::open(tunnel.dialer(), rex_options())?;
        Ok(Box::new(RexLive::over_ssh(
            OverSsh { connection, tunnel },
            connection_id(),
        )))
    }

    /// How this tool names itself to a Rex server (the server lists it among its clients).
    fn rex_options() -> rex::OpenOptions {
        rex::OpenOptions {
            client_name: "dgrs".to_owned(),
            ..rex::OpenOptions::default()
        }
    }

    /// Connects to a Rex socket on this computer.
    ///
    /// * `path` - the absolute path of the server's socket.
    pub(super) fn rex_unix(path: &Path) -> Result<Box<dyn Terminals>, Error> {
        let connection = RexConnection::open(Arc::new(UnixDialer::new(path)), rex_options())?;
        Ok(Box::new(RexLive::new(connection, connection_id())))
    }

    /// Connects to a Rex server on another computer through one `ssh` forward.
    ///
    /// * `target` - the computer to log in to.
    /// * `flags` - the settings of the system `ssh`.
    pub(super) fn rex_ssh(
        target: &SshTarget,
        flags: &SshFlags,
    ) -> Result<Box<dyn Terminals>, Error> {
        let tunnel = TunnelOptions {
            ssh: SshOptions {
                config_file: flags.config.clone(),
                identity_file: flags.identity.clone(),
                ..SshOptions::default()
            },
            remote: RemoteSocket::Discover,
            ..TunnelOptions::default()
        };
        let over = rex::open_over_ssh(target, tunnel, rex_options())?;
        Ok(Box::new(RexLive::over_ssh(over, connection_id())))
    }
}

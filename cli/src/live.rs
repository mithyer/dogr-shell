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
use dogr_shell::{BackendKind, CallOptions, Error, ErrorKind, Size, World};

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
    if live.kind() == BackendKind::Herdr {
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
/// * `source` - a `--socket` or `--rex` source.
/// * `ssh` - the settings of the system `ssh`.
///
/// Returns the connection, or the error of opening it; a stub or a fixture is refused (nothing can be attached to
/// data).
// TEST:live_cli[a_scratch_core_is_shown_and_watched, a_scratch_rex_is_shown_and_watched]
pub fn open(source: &Source, ssh: &SshFlags) -> Result<Box<dyn Terminals>, Error> {
    if !source.is_live() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "a stub or a world file has no terminals; use --socket or --rex",
        )
        .with_action(dogr_shell::ActionRequired::InvalidInput));
    }
    open_backend(source, ssh)
}

/// Opens a running backend (Unix).
#[cfg(unix)]
fn open_backend(source: &Source, ssh: &SshFlags) -> Result<Box<dyn Terminals>, Error> {
    use crate::source::RexAddress;
    match source {
        Source::Socket(path) => unix::herdr(path),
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
    use dogr_shell::rex::{self, RemoteSocket, RexConnection, RexLive, TunnelOptions, UnixDialer};
    use dogr_shell::ssh::{SshOptions, SshTarget};
    use dogr_shell::transport::UnixTransport;
    use dogr_shell::{ConnectionId, Error, Limits};

    use super::{Route, STEP, SshFlags, Terminals};

    /// The id the connection's worlds carry.
    fn connection_id() -> ConnectionId {
        ConnectionId::new("dgr")
    }

    /// Connects to a core's socket.
    ///
    /// * `path` - the absolute path of the core's socket.
    pub(super) fn herdr(path: &Path) -> Result<Box<dyn Terminals>, Error> {
        let connection = herdr::Connection::open(
            Box::new(UnixTransport::connect(path)),
            herdr::OpenOptions {
                limits: Limits::default(),
                cancel: None,
            },
        )?;
        Ok(Box::new(HerdrLive::new(
            connection,
            connection_id(),
            Route::UNIX_SOCKET,
            STEP,
        )?))
    }

    /// How this tool names itself to a Rex server (the server lists it among its clients).
    fn rex_options() -> rex::OpenOptions {
        rex::OpenOptions {
            client_name: "dgr".to_owned(),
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

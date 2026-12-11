//! Reaching a Rex server on another computer through the system `ssh` (design section 8).
//!
//! A Rex server listens on a Unix socket, and its own command line and the third-party client rexy reach a remote one
//! the same way: ask that computer where the socket is, then forward it to a local end and connect to that. One
//! forward serves the control stream and every terminal's data stream, because each of them is a new connection to
//! the local end.
//!
//! The local end is a Unix socket where the system has them, and a port of this computer (`127.0.0.1`) where it has
//! not (Windows); [`LocalEnd`] chooses. `ssh -L` takes either form with the same remote socket.
//!
//! ```text
//! this computer                           the other computer
//!   RexConnection --> local end ==ssh== > server.sock (Rex)
//!                     (socket or port)
//! ```
//!
//! The library starts nothing on the other computer except `rex server status` (read only, with
//! `REX_AUTOSTART=0`, so asking never starts a server) and `cat`, which holds the session open. Starting a Rex
//! server there is a decision of the caller.
//!
//! **No orphans.** The remote `cat` ends when its input ends, and its input is a pipe this process holds. If this
//! process dies the pipe closes, `cat` ends, `ssh` ends and the forward goes with it. A Unix socket lives in a
//! folder only this user can enter (mode 0700, owner checked by making it fresh), and both are removed when the
//! tunnel is closed or dropped; a process killed hard leaves that one folder behind. A port leaves nothing behind.
//!
//! **A port is less private than a socket.** The folder of the socket keeps other users out; a port on `127.0.0.1`
//! can be opened by any process of this computer while the forward is up, and what it reaches on the other computer
//! is reached as the user who logged in. The port is chosen free at the moment of opening, lives only as long as the
//! tunnel, and is bound to the loopback address alone; there is nothing more `ssh` offers. A caller on a computer
//! with several users decides whether that is acceptable.

use std::ffi::OsString;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, FileTypeExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::control::{Dialer, OpenOptions, RexConnection};
use crate::cancel::CancelToken;
use crate::error::{ActionRequired, Error, ErrorKind};
use crate::ssh::{SshOptions, SshTarget, failure};
#[cfg(unix)]
use crate::transport::UnixTransport;
use crate::transport::{Diagnostics, TcpTransport, Transport};

/// What the remote status command runs. Rex's installer puts a personal `rex` in `~/.local/bin`, which the shell
/// `ssh` runs a command in often has not been told about. `REX_AUTOSTART=0` makes a missing server an answer, not a
/// start.
const STATUS_COMMAND: &str =
    r#"sh -c 'PATH="$HOME/.local/bin:$PATH" REX_AUTOSTART=0 rex server status --json'"#;

/// How much of the status answer is kept; the real one is under 1 KiB.
pub(super) const STATUS_CAP: usize = 64 * 1024;

/// How much of `ssh`'s error output is kept.
pub(super) const STDERR_CAP: usize = 4 * 1024;

/// The longest local socket path accepted. A Unix socket path is limited to 104 bytes on macOS and 108 on Linux,
/// including the end mark; the check leaves room.
#[cfg(unix)]
const MAX_SOCKET_PATH: usize = 100;

/// How long the loops that wait for a process sleep between looks.
const POLL: Duration = Duration::from_millis(25);

/// How long one look at the local port waits for an answer. The port is on this computer: it either accepts at once
/// or nothing listens yet.
const PROBE_TIMEOUT: Duration = Duration::from_millis(200);

/// How many times a forward on a port is tried when another process took the chosen port first.
const PORT_ATTEMPTS: usize = 3;

/// Which Unix socket on the other computer to forward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteSocket {
    /// Ask the other computer's `rex server status --json` where its server listens.
    Discover,
    /// This absolute path, with no colon or control character in it.
    Path(String),
}

/// What the forward ends in on this computer.
// TEST:rex_tunnel[the_forward_opens_and_closes, a_port_forward_opens_and_closes]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum LocalEnd {
    /// A Unix socket where the system has them (macOS, Linux), a port of this computer elsewhere (Windows).
    #[default]
    Auto,
    /// A Unix socket in a private folder (mode 0700) of its own. Not on Windows.
    #[cfg(unix)]
    Socket,
    /// A port of `127.0.0.1`, chosen free when the forward opens. Works on every system, which also lets the path
    /// that Windows takes be tested elsewhere. See the module's note on how private a port is.
    Tcp,
}

impl LocalEnd {
    /// Whether this choice ends in a port on this system. Only asked where a socket is possible: elsewhere the
    /// answer is always yes.
    #[cfg(unix)]
    fn uses_port(self) -> bool {
        match self {
            LocalEnd::Tcp => true,
            #[cfg(unix)]
            LocalEnd::Socket => false,
            LocalEnd::Auto => !cfg!(unix),
        }
    }
}

/// How a tunnel is opened.
#[derive(Debug, Clone)]
pub struct TunnelOptions {
    /// How `ssh` is run.
    pub ssh: SshOptions,
    /// The folder in which the tunnel makes its own private folder for a local socket. It must exist and its path
    /// must stay short. Not used when the forward ends in a port.
    pub socket_dir: PathBuf,
    /// Which socket to forward.
    pub remote: RemoteSocket,
    /// What the forward ends in on this computer.
    pub local_end: LocalEnd,
    /// How long the status question may take, from the start of `ssh` to its answer.
    pub discover_timeout: Duration,
    /// How long the forward may take to open (login included), counted after the status question.
    pub open_timeout: Duration,
    /// Stops the wait when cancelled; the attempt then fails with `Cancelled`.
    pub cancel: Option<CancelToken>,
}

impl Default for TunnelOptions {
    /// The user's own `ssh` configuration, the system's temporary folder for a socket, the remote socket found by
    /// asking, and the local end the system suits ([`LocalEnd::Auto`]).
    fn default() -> Self {
        TunnelOptions {
            ssh: SshOptions::default(),
            socket_dir: std::env::temp_dir(),
            remote: RemoteSocket::Discover,
            local_end: LocalEnd::Auto,
            discover_timeout: Duration::from_secs(20),
            open_timeout: Duration::from_secs(20),
            cancel: None,
        }
    }
}

/// What a running forward owns: the `ssh` process and the pipe that keeps the remote `cat` alive.
struct Live {
    /// The `ssh` process.
    child: Child,
    /// The remote `cat`'s input. Dropping it ends `cat`, which ends `ssh`.
    _stdin: Option<ChildStdin>,
}

/// Where the local end of a forward is.
enum Local {
    /// A Unix socket, and the private folder that holds it.
    #[cfg(unix)]
    Socket {
        /// The socket path.
        path: PathBuf,
        /// The private folder that holds it.
        dir: PathBuf,
    },
    /// A port of the loopback address.
    Port(SocketAddr),
}

impl Local {
    /// Whether the forward answers at its local end now: the socket exists, or the port accepts a connection.
    fn is_open(&self) -> bool {
        match self {
            #[cfg(unix)]
            Local::Socket { path, .. } => is_socket(path),
            // `ssh` listens on the port only once it has logged in and set the forward up, so a connection that is
            // accepted means the forward is there. The connection is closed at once; `ssh` finds nothing to carry.
            Local::Port(addr) => TcpStream::connect_timeout(addr, PROBE_TIMEOUT).is_ok(),
        }
    }
}

/// A forward of a Rex server's socket to a local socket or port. Dropping it (or [`SshTunnel::close`]) ends the
/// forward and removes the socket and its folder.
// TEST:rex_tunnel[a_failed_login_is_classified, a_slow_login_times_out, a_cancel_stops_the_wait, a_port_forward_opens_and_closes], rex_ssh_live[the_world_through_a_forward]
pub struct SshTunnel {
    /// The running process; `None` once closed.
    live: Mutex<Option<Live>>,
    /// The local end.
    local: Local,
    /// The socket on the other computer that this forward reaches.
    remote: String,
}

/// How one start of `ssh` ended while the forward was awaited.
enum Attempt {
    /// The local end answers and `ssh` is still running.
    Open(SshTunnel),
    /// `ssh` ended first: what it wrote to its error output, and its exit status.
    Ended {
        /// The error output, for [`failure`] and for the check for a taken port.
        text: String,
        /// The exit status, when the system gave one.
        code: Option<i32>,
    },
}

impl SshTunnel {
    /// Opens the forward: finds the remote socket when asked to, starts `ssh` and waits until the local end
    /// answers.
    ///
    /// # Parameters
    /// - `target`: the computer to log in to.
    /// - `options`: how `ssh` runs and which socket to forward.
    ///
    /// # Errors
    /// `Transport` with `AuthFailed`, `HostKey`, `Unreachable` or `Other` as [`crate::ssh::failure`] classifies the
    /// output of `ssh`; `NotFound` when no Rex server runs there (with `BackendMissing` when there is no `rex`
    /// program); `Unsupported` when the server listens on no Unix socket or a value cannot be given to `ssh`;
    /// `Timeout` and `Cancelled` while waiting.
    // TEST:rex_tunnel[a_failed_login_is_classified, a_slow_login_times_out, a_cancel_stops_the_wait, a_port_forward_opens_and_closes]
    pub fn open(target: &SshTarget, options: &TunnelOptions) -> Result<SshTunnel, Error> {
        let remote = match &options.remote {
            RemoteSocket::Path(path) => {
                valid_remote_path(path).ok_or_else(|| {
                    invalid("the remote socket path must be absolute, with no colon in it")
                })?;
                path.clone()
            }
            RemoteSocket::Discover => discover(target, options)?,
        };
        #[cfg(unix)]
        if !options.local_end.uses_port() {
            return open_socket(target, options, remote);
        }
        open_port(target, options, remote)
    }

    /// The path of the local socket, when the forward ends in one.
    pub fn local_socket(&self) -> Option<&Path> {
        match &self.local {
            #[cfg(unix)]
            Local::Socket { path, .. } => Some(path),
            Local::Port(_) => None,
        }
    }

    /// The loopback address of the local port, when the forward ends in one.
    pub fn local_addr(&self) -> Option<SocketAddr> {
        match &self.local {
            #[cfg(unix)]
            Local::Socket { .. } => None,
            Local::Port(addr) => Some(*addr),
        }
    }

    /// The socket on the other computer that this forward reaches.
    pub fn remote_socket(&self) -> &str {
        &self.remote
    }

    /// Whether the `ssh` process is still running. `false` after [`SshTunnel::close`] and after the link broke.
    pub fn is_up(&self) -> bool {
        let mut live = self.live.lock().unwrap();
        match live.as_mut() {
            Some(live) => matches!(live.child.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// Ends the forward: closes the remote `cat`'s input, stops `ssh`, and removes the socket and its folder (a
    /// port needs no removal). Does nothing the second time.
    pub fn close(&self) {
        let taken = self.live.lock().unwrap().take();
        if let Some(Live { mut child, _stdin }) = taken {
            drop(_stdin);
            let _ = child.kill();
            let _ = child.wait();
        }
        #[cfg(unix)]
        if let Local::Socket { path, dir } = &self.local {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_dir(dir);
        }
    }

    /// A dialer for the local end, for [`RexConnection::open`]. It holds the tunnel, so the forward lives as long
    /// as the connection does; it refuses to dial once `ssh` has ended, so a dead forward is an error at once
    /// instead of a connection to a socket or port nobody serves.
    pub fn dialer(self: &Arc<Self>) -> Arc<dyn Dialer> {
        Arc::new(TunnelDialer(self.clone()))
    }

    /// The exit status of `ssh` when it has ended.
    fn exit_status(&self) -> Option<ExitStatus> {
        let mut live = self.live.lock().unwrap();
        live.as_mut()?.child.try_wait().ok().flatten()
    }
}

impl Drop for SshTunnel {
    fn drop(&mut self) {
        self.close();
    }
}

/// Opens a forward that ends in a Unix socket.
///
/// # Parameters
/// - `target`: the computer to log in to.
/// - `options`: how `ssh` runs and how long to wait.
/// - `remote`: the socket path on the other computer.
///
/// # Errors
/// As [`SshTunnel::open`].
#[cfg(unix)]
fn open_socket(
    target: &SshTarget,
    options: &TunnelOptions,
    remote: String,
) -> Result<SshTunnel, Error> {
    let dir = make_private_dir(&options.socket_dir)?;
    let path = dir.join("s");
    // The forward's own syntax is `local:remote`, so a colon in the local path would split it in the wrong place.
    if path.as_os_str().len() > MAX_SOCKET_PATH || path.to_string_lossy().contains(':') {
        let _ = std::fs::remove_dir(&dir);
        return Err(invalid(
            "the folder for the local socket has a path that is too long or has a colon",
        ));
    }
    let extra: Vec<OsString> = [
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "StreamLocalBindUnlink=yes",
        "-o",
        // Mode 0600: the socket is for this user only.
        "StreamLocalBindMask=0177",
        "-L",
    ]
    .into_iter()
    .map(OsString::from)
    .chain(std::iter::once(OsString::from(format!(
        "{}:{remote}",
        path.display()
    ))))
    .collect();
    // From here the tunnel owns the folder (it is removed when the value is dropped, whatever the way out).
    let local = Local::Socket { path, dir };
    match attempt(target, options, extra, local, remote)? {
        Attempt::Open(tunnel) => Ok(tunnel),
        Attempt::Ended { text, code } => Err(failure(&text, code)),
    }
}

/// Opens a forward that ends in a port of the loopback address.
///
/// A free port is found by binding port 0 and letting it go, because `ssh` cannot report the port it picked itself.
/// Another process may take the port in between; `ssh` then fails to listen (`ExitOnForwardFailure`) and the attempt
/// is repeated with a new port.
///
/// # Parameters
/// - `target`: the computer to log in to.
/// - `options`: how `ssh` runs and how long to wait.
/// - `remote`: the socket path on the other computer.
///
/// # Errors
/// As [`SshTunnel::open`].
// TEST:rex_tunnel[a_port_forward_opens_and_closes, a_taken_port_is_tried_again]
fn open_port(
    target: &SshTarget,
    options: &TunnelOptions,
    remote: String,
) -> Result<SshTunnel, Error> {
    for tries_left in (0..PORT_ATTEMPTS).rev() {
        let addr = free_loopback_port()?;
        let extra: Vec<OsString> = vec![
            "-o".into(),
            "ExitOnForwardFailure=yes".into(),
            "-L".into(),
            // `127.0.0.1` is written out: a bare port would follow `GatewayPorts` of the user's configuration.
            format!("{addr}:{remote}").into(),
        ];
        match attempt(target, options, extra, Local::Port(addr), remote.clone())? {
            Attempt::Open(tunnel) => return Ok(tunnel),
            Attempt::Ended { text, .. } if tries_left > 0 && port_was_taken(&text) => {}
            Attempt::Ended { text, code } => return Err(failure(&text, code)),
        }
    }
    // The loop returns on its last turn; this only satisfies the compiler.
    Err(Error::new(
        ErrorKind::Transport,
        "no free port for the forward",
    ))
}

/// Starts `ssh` with the forward and waits until its local end answers or `ssh` ends.
///
/// # Parameters
/// - `target`: the computer to log in to.
/// - `options`: how `ssh` runs and how long to wait.
/// - `extra`: the arguments that make the forward.
/// - `local`: the local end those arguments make; the returned tunnel owns it.
/// - `remote`: the socket path on the other computer.
///
/// # Errors
/// `Timeout` and `Cancelled` while waiting, and what starting `ssh` gives. An `ssh` that ends is not an error here:
/// it is [`Attempt::Ended`], so that the caller can look at its output.
fn attempt(
    target: &SshTarget,
    options: &TunnelOptions,
    extra: Vec<OsString>,
    local: Local,
    remote: String,
) -> Result<Attempt, Error> {
    // The tunnel is made first and holds no process yet: whatever way out follows, dropping it removes the socket
    // folder the caller made.
    let tunnel = SshTunnel {
        live: Mutex::new(None),
        local,
        remote,
    };
    let mut child = options
        .ssh
        .command(target, &extra, Some("cat"))
        .and_then(|mut command| {
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(spawn_error)
        })?;
    let stderr = child.stderr.take();
    let stdin = child.stdin.take();
    *tunnel.live.lock().unwrap() = Some(Live {
        child,
        _stdin: stdin,
    });
    let diagnostics = match stderr.map(|pipe| Diagnostics::drain(pipe, STDERR_CAP)) {
        Some(Ok(diagnostics)) => diagnostics,
        _ => {
            return Err(Error::new(
                ErrorKind::Transport,
                "cannot read the output of ssh",
            ));
        }
    };
    let ended = |status: ExitStatus| -> Result<Attempt, Error> {
        Ok(Attempt::Ended {
            text: diagnostics.text(Duration::from_secs(1)),
            code: status.code(),
        })
    };
    let started = Instant::now();
    loop {
        if options
            .cancel
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
        {
            return Err(Error::new(
                ErrorKind::Cancelled,
                "the connection was cancelled",
            ));
        }
        // The exit is looked at before the local end: a process that has ended leaves no forward behind, whatever
        // file it made on the way.
        if let Some(status) = tunnel.exit_status() {
            return ended(status);
        }
        if tunnel.local.is_open() {
            // A socket that exists is `ssh`'s own: the folder is fresh and private.
            if !matches!(tunnel.local, Local::Port(_)) {
                return Ok(Attempt::Open(tunnel));
            }
            // A port that answers may be another process's, taken between the choice of the port and the start of
            // `ssh`; `ssh` would then end within moments (it must listen, `ExitOnForwardFailure`). A short wait and
            // a second look tell the two apart.
            std::thread::sleep(POLL);
            if let Some(status) = tunnel.exit_status() {
                return ended(status);
            }
            if tunnel.local.is_open() {
                return Ok(Attempt::Open(tunnel));
            }
        }
        if started.elapsed() >= options.open_timeout {
            return Err(
                Error::new(ErrorKind::Timeout, "ssh did not open the forward in time")
                    .with_action(ActionRequired::Unreachable),
            );
        }
        std::thread::sleep(POLL);
    }
}

/// Finds a port of the loopback address that nothing listens on now.
///
/// # Errors
/// `Transport` when no port can be bound.
fn free_loopback_port() -> Result<SocketAddr, Error> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .map_err(|e| {
            Error::new(
                ErrorKind::Transport,
                format!("cannot find a free local port: {}", e.kind()),
            )
        })
}

/// Whether the error output of `ssh` says that it could not listen on the port it was given.
///
/// The texts are those of OpenSSH (`bind [127.0.0.1]:PORT: Address already in use`, `cannot listen to port`, `Could
/// not request local forwarding`); Windows words the first one differently (a refused bind), which `bind [` covers.
///
/// # Parameters
/// - `text`: what `ssh` wrote to its error output.
// TEST:rex_tunnel[a_taken_port_is_tried_again, a_failed_login_on_a_port_is_not_tried_again], tunnel::tests[a_taken_port_is_recognised]
fn port_was_taken(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("address already in use")
        || text.contains("bind [")
        || text.contains("cannot listen to port")
        || text.contains("could not request local forwarding")
}

/// Dials the local end of a forward.
struct TunnelDialer(Arc<SshTunnel>);

impl Dialer for TunnelDialer {
    fn dial(&self) -> io::Result<Box<dyn Transport>> {
        if !self.0.is_up() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "the ssh forward has ended",
            ));
        }
        Ok(match &self.0.local {
            #[cfg(unix)]
            Local::Socket { path, .. } => Box::new(UnixTransport::connect(path.clone())),
            Local::Port(addr) => Box::new(TcpTransport::connect(*addr)),
        })
    }
}

/// A Rex connection and the forward it runs over.
pub struct OverSsh {
    /// The control connection.
    pub connection: RexConnection,
    /// The forward. It ends when this value is dropped, and [`SshTunnel::close`] ends it earlier (closing the
    /// connection does not end it: the connection cannot know who else holds the forward).
    pub tunnel: Arc<SshTunnel>,
}

impl OverSsh {
    /// Closes the connection and then the forward it ran over. Safe to call more than once.
    // TEST:rex_ssh_live[the_world_through_a_forward]
    pub fn close(&self) {
        self.connection.close();
        self.tunnel.close();
    }
}

/// Opens a tunnel and a Rex connection through it.
///
/// # Parameters
/// - `target`: the computer to log in to.
/// - `tunnel`: how the tunnel opens. When it has no cancel token, the one of `open` is used.
/// - `open`: how the connection opens.
///
/// # Errors
/// As [`SshTunnel::open`] and [`RexConnection::open`]. A failed connection ends the tunnel it opened.
// TEST:rex_ssh_live[the_world_through_a_forward]
pub fn open_over_ssh(
    target: &SshTarget,
    mut tunnel: TunnelOptions,
    open: OpenOptions,
) -> Result<OverSsh, Error> {
    if tunnel.cancel.is_none() {
        tunnel.cancel = open.cancel.clone();
    }
    let tunnel = Arc::new(SshTunnel::open(target, &tunnel)?);
    let connection = RexConnection::open(tunnel.dialer(), open)?;
    Ok(OverSsh { connection, tunnel })
}

/// Asks the other computer where its Rex server listens.
///
/// # Parameters
/// - `target`: the computer.
/// - `options`: how `ssh` runs and how long to wait.
///
/// # Returns
/// The server's socket path on that computer.
///
/// # Errors
/// As [`SshTunnel::open`].
fn discover(target: &SshTarget, options: &TunnelOptions) -> Result<String, Error> {
    // The user's configuration may carry forwards; this run must not bind any of them.
    let extra: Vec<OsString> = vec!["-o".into(), "ClearAllForwardings=yes".into()];
    let mut command = options.ssh.command(target, &extra, Some(STATUS_COMMAND))?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(spawn_error)?;
    let pipes = child
        .stdout
        .take()
        .zip(child.stderr.take())
        .ok_or_else(|| Error::new(ErrorKind::Transport, "ssh has no output streams"));
    let drained = pipes.and_then(|(out, err)| {
        let out = Diagnostics::drain(out, STATUS_CAP);
        let err = Diagnostics::drain(err, STDERR_CAP);
        match (out, err) {
            (Ok(out), Ok(err)) => Ok((out, err)),
            _ => Err(Error::new(
                ErrorKind::Transport,
                "cannot read the output of ssh",
            )),
        }
    });
    let (stdout, stderr) = match drained {
        Ok(pair) => pair,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    };
    let status = wait_for(
        &mut child,
        options.discover_timeout,
        options.cancel.as_ref(),
    )?;
    let stdout = stdout.text(Duration::from_secs(2));
    let stderr = stderr.text(Duration::from_secs(1));
    match status.code() {
        Some(0) => parse_status(&stdout),
        // 1 is the status `rex` itself gives when no server answers; ssh's own failures are 255.
        Some(1) if stderr.to_ascii_lowercase().contains("not running") => Err(Error::new(
            ErrorKind::NotFound,
            "no Rex server is running on that computer",
        )),
        code => Err(failure(&stderr, code)),
    }
}

/// Reads the socket path from the answer of `rex server status --json`.
///
/// The answer names the endpoint it found the server at (`"endpoint": "unix:///path"`); newer servers also list
/// everything they listen on, which is where to look when that endpoint is not a Unix socket.
///
/// # Parameters
/// - `text`: what the command printed.
///
/// # Returns
/// The absolute socket path.
///
/// # Errors
/// `Protocol` when the text is not the JSON of a status; `Unsupported` with `Incompatible` when the server listens on
/// no Unix socket this library can forward.
// TEST:rex_tunnel[the_status_names_the_socket, a_status_with_no_unix_socket_is_refused]
pub(crate) fn parse_status(text: &str) -> Result<String, Error> {
    let status: Value = serde_json::from_str(text.trim()).map_err(|_| {
        Error::new(
            ErrorKind::Protocol,
            "`rex server status --json` on that computer did not print JSON (is its Rex too old?)",
        )
    })?;
    // The endpoint is a URL: Rex writes a space as `%20` (`Application%20Support` on macOS), so it is decoded before
    // it is used as a path. A text that does not decode falls through to the listeners, whose addresses are plain paths.
    let from_endpoint = status["endpoint"]
        .as_str()
        .and_then(|endpoint| endpoint.strip_prefix("unix://"))
        .and_then(percent_decode)
        .and_then(|path| valid_remote_path(&path));
    let listeners = status["listeners"].as_array().into_iter().flatten();
    let unix = |listener: &&Value| listener["transport"] == "unix";
    let first_address = |listener: &Value| {
        listener["addresses"][0]
            .as_str()
            .and_then(valid_remote_path)
    };
    let from_listeners = listeners
        .clone()
        .filter(unix)
        .find(|l| l["primary"] == true)
        .and_then(first_address)
        .or_else(|| listeners.filter(unix).find_map(first_address));
    from_endpoint.or(from_listeners).ok_or_else(|| {
        Error::new(
            ErrorKind::Unsupported,
            "that Rex server listens on no Unix socket that can be forwarded",
        )
        .with_action(ActionRequired::Incompatible)
    })
}

/// Turns the percent escapes of a URL path back into the characters they stand for (`%20` is a space).
///
/// Public so that a caller reading a `unix://` text a person pasted decodes it by the same rule as the status answer.
///
/// # Parameters
/// - `text`: the path part of a `unix://` endpoint.
///
/// # Returns
/// The decoded text, or `None` when an escape is cut short or not hexadecimal, or the bytes are not UTF-8.
// TEST:rex_tunnel[the_status_names_the_socket, an_endpoint_with_escapes_is_decoded]
pub fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            // Two hexadecimal digits must follow; anything else is a broken escape, not a literal percent sign.
            let digits = bytes.get(i + 1..i + 3)?;
            let hex = std::str::from_utf8(digits).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Checks a path on the other computer and returns it back when it can be given to the forward.
///
/// # Parameters
/// - `path`: the candidate.
///
/// # Returns
/// The path when it is absolute and has no colon (the forward's own separator) or control character.
fn valid_remote_path(path: &str) -> Option<String> {
    (path.starts_with('/') && !path.contains(':') && !path.chars().any(char::is_control))
        .then(|| path.to_owned())
}

/// Makes the private folder of one tunnel inside `base`.
///
/// The folder is created fresh (never reused, so a folder or a link someone else made first is never used: the name
/// is skipped when it exists) with mode 0700.
///
/// # Parameters
/// - `base`: the folder that holds it; it must exist.
///
/// # Errors
/// `Transport` when no folder could be made.
#[cfg(unix)]
fn make_private_dir(base: &Path) -> Result<PathBuf, Error> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    for _ in 0..100 {
        let dir = base.join(format!(
            "dogr-shell-ssh-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(Error::new(
                    ErrorKind::Transport,
                    format!("cannot make the folder for the forward: {}", e.kind()),
                ));
            }
        }
    }
    Err(Error::new(
        ErrorKind::Transport,
        "cannot make the folder for the forward: every name is taken",
    ))
}

/// Whether `path` is a socket (not following a link).
#[cfg(unix)]
fn is_socket(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket())
}

/// Waits for a process to end, killing it when the time is up or the caller cancels.
///
/// # Parameters
/// - `child`: the process.
/// - `timeout`: the longest wait.
/// - `cancel`: stops the wait when cancelled.
///
/// # Errors
/// `Timeout` and `Cancelled`; the process is killed and reaped in both cases.
pub(super) fn wait_for(
    child: &mut Child,
    timeout: Duration,
    cancel: Option<&CancelToken>,
) -> Result<ExitStatus, Error> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::new(ErrorKind::Transport, "cannot wait for ssh"));
            }
        }
        let error = if cancel.is_some_and(CancelToken::is_cancelled) {
            Some(Error::new(
                ErrorKind::Cancelled,
                "the connection was cancelled",
            ))
        } else if started.elapsed() >= timeout {
            Some(
                Error::new(ErrorKind::Timeout, "that computer did not answer in time")
                    .with_action(ActionRequired::Unreachable),
            )
        } else {
            None
        };
        if let Some(error) = error {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        std::thread::sleep(POLL);
    }
}

/// The error of an `ssh` that could not be started. The text names the kind only: the platform's own message can
/// hold a path.
pub(super) fn spawn_error(error: io::Error) -> Error {
    let mut out = Error::new(
        ErrorKind::Transport,
        format!("cannot run ssh: {}", error.kind()),
    );
    if error.kind() == io::ErrorKind::NotFound {
        out.action = Some(ActionRequired::BackendMissing);
    }
    out
}

/// The error of a value the forward cannot take.
fn invalid(message: &str) -> Error {
    Error::new(ErrorKind::Unsupported, message).with_action(ActionRequired::InvalidInput)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answer of a real Rex 1.0.1 server to `rex server status --json`, cut down to the fields the library reads.
    /// Hand-written: no recorded server output is kept in this repository (design question Q6).
    const STATUS: &str = r#"{
        "endpoint": "unix:///run/user/1000/rex/server.sock",
        "rex_version": "1.0.1",
        "listeners": [
            {"endpoint": "unix:///run/user/1000/rex/server.sock", "addresses": ["/run/user/1000/rex/server.sock"],
             "transport": "unix", "admission": "peer_credentials", "primary": true}
        ]
    }"#;

    #[test]
    fn the_status_names_the_socket() {
        assert_eq!(
            parse_status(STATUS).unwrap(),
            "/run/user/1000/rex/server.sock"
        );
        // Whitespace around the JSON, as a shell may leave it.
        assert_eq!(
            parse_status(&format!("\n{STATUS}\n")).unwrap(),
            "/run/user/1000/rex/server.sock"
        );
        // An endpoint that is not a Unix socket: the primary Unix listener is used.
        let listed = r#"{"endpoint": "tcp://127.0.0.1:7000", "listeners": [
            {"transport": "tcp", "addresses": ["127.0.0.1:7000"], "primary": true},
            {"transport": "unix", "addresses": ["/tmp/other.sock"], "primary": false},
            {"transport": "unix", "addresses": ["/tmp/main.sock"], "primary": true}]}"#;
        assert_eq!(parse_status(listed).unwrap(), "/tmp/main.sock");
        // No primary one: the first Unix listener.
        let unlisted = r#"{"listeners": [{"transport": "unix", "addresses": ["/tmp/only.sock"]}]}"#;
        assert_eq!(parse_status(unlisted).unwrap(), "/tmp/only.sock");
    }

    #[test]
    fn an_endpoint_with_escapes_is_decoded() {
        // What Rex 1.0.1 printed on macOS (2026-12-11): the endpoint is encoded, the listener address is plain.
        let mac = r#"{"endpoint": "unix:///Users/a/Library/Application%20Support/rex/server.sock",
            "listeners": [{"transport": "unix", "primary": true,
            "addresses": ["/Users/a/Library/Application Support/rex/server.sock"]}]}"#;
        assert_eq!(
            parse_status(mac).unwrap(),
            "/Users/a/Library/Application Support/rex/server.sock"
        );
        // Without listeners the endpoint alone still gives the plain path.
        let alone = r#"{"endpoint": "unix:///a%20b/s%25x.sock"}"#;
        assert_eq!(parse_status(alone).unwrap(), "/a b/s%x.sock");
        // A broken escape is not guessed at: the endpoint is skipped and the listeners decide.
        let broken = r#"{"endpoint": "unix:///a%2/s.sock", "listeners": [{"transport": "unix", "addresses": ["/tmp/l.sock"]}]}"#;
        assert_eq!(parse_status(broken).unwrap(), "/tmp/l.sock");
        let broken_alone = r#"{"endpoint": "unix:///a%zz/s.sock"}"#;
        assert!(parse_status(broken_alone).is_err());
        // An escape may not smuggle in the forward's separator or a control character.
        assert!(parse_status(r#"{"endpoint": "unix:///a%3Ab.sock"}"#).is_err());
        assert!(parse_status(r#"{"endpoint": "unix:///a%0Ab.sock"}"#).is_err());
        assert_eq!(percent_decode("/plain").unwrap(), "/plain");
        assert!(percent_decode("/%").is_none());
        assert!(percent_decode("/%ff").is_none());
    }

    #[test]
    fn a_status_with_no_unix_socket_is_refused() {
        for text in [
            r#"{"endpoint": "tcp://127.0.0.1:7000", "listeners": [{"transport": "tcp", "addresses": ["127.0.0.1:7000"]}]}"#,
            // A path that is not absolute, or has the forward's separator in it, is not forwarded.
            r#"{"endpoint": "unix://relative.sock"}"#,
            r#"{"endpoint": "unix:///tmp/a:b.sock"}"#,
            "{}",
        ] {
            let error = parse_status(text).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Unsupported, "{text}");
            assert_eq!(error.action, Some(ActionRequired::Incompatible), "{text}");
        }
        for text in ["", "rex: command not found", "not json {"] {
            assert_eq!(
                parse_status(text).unwrap_err().kind,
                ErrorKind::Protocol,
                "{text}"
            );
        }
    }

    #[test]
    fn a_taken_port_is_recognised() {
        // What OpenSSH prints when it cannot listen, alone and together, and the Windows wording.
        for text in [
            "bind [127.0.0.1]:50000: Address already in use",
            "channel_setup_fwd_listener_tcpip: cannot listen to port: 50000",
            "Could not request local forwarding.",
            "bind [127.0.0.1]:50000: Permission denied",
            "BIND [127.0.0.1]:50000: ADDRESS ALREADY IN USE",
        ] {
            assert!(port_was_taken(text), "{text}");
        }
        // A refusal to log in, an unreachable computer and a changed host key are final.
        for text in [
            "alice@box.example: Permission denied (publickey).",
            "ssh: connect to host box.example port 22: Connection refused",
            "Host key verification failed.",
            "",
        ] {
            assert!(!port_was_taken(text), "{text}");
        }
    }

    #[test]
    fn remote_paths_are_checked() {
        assert!(valid_remote_path("/run/rex/server.sock").is_some());
        assert!(valid_remote_path("/with space/s.sock").is_some());
        for bad in ["", "relative", "/a:b", "/a\nb", "/a\0b"] {
            assert!(valid_remote_path(bad).is_none(), "{bad:?}");
        }
    }
}

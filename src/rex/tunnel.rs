//! Reaching a Rex server on another computer through the system `ssh` (design section 8).
//!
//! A Rex server listens on a Unix socket, and its own command line and the third-party client rexy reach a remote one
//! the same way: ask that computer where the socket is, then forward it to a local socket and connect to that. One
//! forward serves the control stream and every terminal's data stream, because each of them is a new connection to
//! the local socket.
//!
//! ```text
//! this computer                          the other computer
//!   RexConnection --> local.sock ==ssh== > server.sock (Rex)
//! ```
//!
//! The library starts nothing on the other computer except `rex server status` (read only, with
//! `REX_AUTOSTART=0`, so asking never starts a server) and `cat`, which holds the session open. Starting a Rex
//! server there is a decision of the caller.
//!
//! **No orphans.** The remote `cat` ends when its input ends, and its input is a pipe this process holds. If this
//! process dies the pipe closes, `cat` ends, `ssh` ends and the forward goes with it. The local socket lives in a
//! folder only this user can enter (mode 0700, owner checked by making it fresh), and both are removed when the
//! tunnel is closed or dropped. A process killed hard leaves that one folder behind; nothing else.

use std::ffi::OsString;
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::control::{Dialer, OpenOptions, RexConnection};
use crate::cancel::CancelToken;
use crate::error::{ActionRequired, Error, ErrorKind};
use crate::ssh::{SshOptions, SshTarget, failure};
use crate::transport::{Diagnostics, Transport, UnixTransport};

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
const MAX_SOCKET_PATH: usize = 100;

/// How long the loops that wait for a process sleep between looks.
const POLL: Duration = Duration::from_millis(25);

/// Which Unix socket on the other computer to forward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteSocket {
    /// Ask the other computer's `rex server status --json` where its server listens.
    Discover,
    /// This absolute path, with no colon or control character in it.
    Path(String),
}

/// How a tunnel is opened.
#[derive(Debug, Clone)]
pub struct TunnelOptions {
    /// How `ssh` is run.
    pub ssh: SshOptions,
    /// The folder in which the tunnel makes its own private folder for the local socket. It must exist and its path
    /// must stay short.
    pub socket_dir: PathBuf,
    /// Which socket to forward.
    pub remote: RemoteSocket,
    /// How long the status question may take, from the start of `ssh` to its answer.
    pub discover_timeout: Duration,
    /// How long the forward may take to open (login included), counted after the status question.
    pub open_timeout: Duration,
    /// Stops the wait when cancelled; the attempt then fails with `Cancelled`.
    pub cancel: Option<CancelToken>,
}

impl Default for TunnelOptions {
    /// The user's own `ssh` configuration, the system's temporary folder for the socket, and the remote socket found
    /// by asking.
    fn default() -> Self {
        TunnelOptions {
            ssh: SshOptions::default(),
            socket_dir: std::env::temp_dir(),
            remote: RemoteSocket::Discover,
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

/// A forward of a Rex server's socket to a local one. Dropping it (or [`SshTunnel::close`]) ends the forward and
/// removes the socket and its folder.
// TEST:rex_tunnel[a_failed_login_is_classified, a_slow_login_times_out, a_cancel_stops_the_wait], rex_ssh_live[the_world_through_a_forward]
pub struct SshTunnel {
    /// The running process; `None` once closed.
    live: Mutex<Option<Live>>,
    /// The local socket path.
    local: PathBuf,
    /// The private folder that holds the local socket.
    dir: PathBuf,
    /// The socket on the other computer that this forward reaches.
    remote: String,
}

impl SshTunnel {
    /// Opens the forward: finds the remote socket when asked to, starts `ssh` and waits until the local socket
    /// exists.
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
    // TEST:rex_tunnel[a_failed_login_is_classified, a_slow_login_times_out, a_cancel_stops_the_wait]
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
        let dir = make_private_dir(&options.socket_dir)?;
        let local = dir.join("s");
        // The forward's own syntax is `local:remote`, so a colon in the local path would split it in the wrong place.
        if local.as_os_str().len() > MAX_SOCKET_PATH || local.to_string_lossy().contains(':') {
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
            local.display()
        ))))
        .collect();
        let spawned = options
            .ssh
            .command(target, &extra, Some("cat"))
            .and_then(|mut command| {
                command
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(spawn_error)
            });
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                let _ = std::fs::remove_dir(&dir);
                return Err(error);
            }
        };
        let stderr = child.stderr.take();
        let stdin = child.stdin.take();
        // From here the tunnel owns the process and the folder: any early return drops it, which cleans up.
        let tunnel = SshTunnel {
            live: Mutex::new(Some(Live {
                child,
                _stdin: stdin,
            })),
            local,
            dir,
            remote,
        };
        let diagnostics = match stderr.map(|pipe| Diagnostics::drain(pipe, STDERR_CAP)) {
            Some(Ok(diagnostics)) => diagnostics,
            _ => {
                return Err(Error::new(
                    ErrorKind::Transport,
                    "cannot read the output of ssh",
                ));
            }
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
            // The exit is looked at before the socket: a process that has ended leaves no forward behind, whatever
            // file it made on the way.
            if let Some(status) = tunnel.exit_status() {
                return Err(failure(
                    &diagnostics.text(Duration::from_secs(1)),
                    status.code(),
                ));
            }
            if is_socket(&tunnel.local) {
                return Ok(tunnel);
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

    /// The path of the local socket.
    pub fn local_socket(&self) -> &Path {
        &self.local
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

    /// Ends the forward: closes the remote `cat`'s input, stops `ssh`, and removes the socket and its folder. Does
    /// nothing the second time.
    pub fn close(&self) {
        let taken = self.live.lock().unwrap().take();
        if let Some(Live { mut child, _stdin }) = taken {
            drop(_stdin);
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_file(&self.local);
        let _ = std::fs::remove_dir(&self.dir);
    }

    /// A dialer for the local socket, for [`RexConnection::open`]. It holds the tunnel, so the forward lives as long
    /// as the connection does; it refuses to dial once `ssh` has ended, so a dead forward is an error at once
    /// instead of a connection to a socket nobody serves.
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
        Ok(Box::new(UnixTransport::connect(self.0.local.clone())))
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
fn make_private_dir(base: &Path) -> Result<PathBuf, Error> {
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
    fn remote_paths_are_checked() {
        assert!(valid_remote_path("/run/rex/server.sock").is_some());
        assert!(valid_remote_path("/with space/s.sock").is_some());
        for bad in ["", "relative", "/a:b", "/a\nb", "/a\0b"] {
            assert!(valid_remote_path(bad).is_none(), "{bad:?}");
        }
    }
}

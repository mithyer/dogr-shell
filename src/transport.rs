//! Byte streams under the protocols (design sections 3 and 8): a Unix socket, a loopback TCP port (the local end of
//! an `ssh` forward on a system without Unix sockets), a child process's standard streams, and anything else a caller
//! builds from a reader, a writer and a way to shut them down.
//!
//! A transport only moves bytes. Framing, JSON-RPC and everything above live in the backend modules.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Shuts a transport down so that a blocked read returns. Must be safe to call more than once and from any thread.
pub trait Closer: Send + Sync {
    /// Closes the transport. For a child process: kills it and reaps it.
    fn close(&self);
}

/// The text a child process wrote to its error output, kept up to a cap, for error messages only.
///
/// It is never forwarded to a log as it is: a message built from it must pass the caller's own redaction.
#[derive(Clone, Default)]
pub struct Diagnostics {
    cell: Arc<(Mutex<DiagnosticsState>, Condvar)>,
}

/// What the drain thread has read so far.
#[derive(Default)]
struct DiagnosticsState {
    /// The first bytes of the error output, up to the cap.
    bytes: Vec<u8>,
    /// Whether the error output reached its end (the process closed it or died).
    finished: bool,
}

impl Diagnostics {
    /// Waits for the end of the error output, but not longer than `wait`, and returns what was read.
    ///
    /// # Parameters
    /// - `wait`: the longest time to wait for the end of the output.
    ///
    /// # Returns
    /// The text read so far, with invalid UTF-8 replaced.
    pub fn text(&self, wait: Duration) -> String {
        let (lock, cv) = &*self.cell;
        let deadline = Instant::now() + wait;
        let mut state = lock.lock().unwrap();
        while !state.finished {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = cv.wait_timeout(state, left).unwrap().0;
        }
        String::from_utf8_lossy(&state.bytes).into_owned()
    }

    /// Starts a thread that reads `source` to its end and keeps at most `cap` bytes, so a pipe never fills up.
    ///
    /// # Parameters
    /// - `source`: the child's error output.
    /// - `cap`: how many bytes to keep.
    pub(crate) fn drain(source: impl Read + Send + 'static, cap: usize) -> io::Result<Diagnostics> {
        let diagnostics = Diagnostics::default();
        let cell = diagnostics.cell.clone();
        std::thread::Builder::new()
            .name("dogr-shell-stderr".into())
            .spawn(move || {
                let mut source = source;
                let mut buffer = [0u8; 4096];
                while let Ok(n) = source.read(&mut buffer) {
                    if n == 0 {
                        break;
                    }
                    let mut state = cell.0.lock().unwrap();
                    let room = cap.saturating_sub(state.bytes.len());
                    state.bytes.extend_from_slice(&buffer[..n.min(room)]);
                }
                cell.0.lock().unwrap().finished = true;
                cell.1.notify_all();
            })?;
        Ok(diagnostics)
    }
}

/// What a transport gives the connection: the two directions, the way to shut them down, and any diagnostics.
pub struct TransportParts {
    /// Where bytes from the backend come from.
    pub reader: Box<dyn Read + Send>,
    /// Where bytes to the backend go.
    pub writer: Box<dyn Write + Send>,
    /// Shuts both directions down.
    pub closer: Arc<dyn Closer>,
    /// The error output of a child process, if the transport has one.
    pub diagnostics: Option<Diagnostics>,
}

/// Something that can be opened into a byte stream.
pub trait Transport: Send {
    /// Opens the stream. Called once.
    ///
    /// # Errors
    /// Any I/O error of opening (a refused socket connection, a program that cannot be run).
    fn open(self: Box<Self>) -> io::Result<TransportParts>;
}

/// How a child process is started on each OS. The library only needs a `Command` to add its arguments to; the
/// caller decides the program lookup, the search path and OS flags (a window application hides the console window).
pub trait Spawner: Send + Sync {
    /// Makes the command that runs `program`.
    ///
    /// # Parameters
    /// - `program`: a program name (looked up on `PATH`) or a path.
    fn command(&self, program: &Path) -> Command;
}

/// The plain default: `std::process::Command::new(program)`.
#[derive(Debug, Clone, Copy, Default)]
pub struct StdSpawner;

impl Spawner for StdSpawner {
    fn command(&self, program: &Path) -> Command {
        Command::new(program)
    }
}

/// A program to run and how: no shell is involved, `args` are passed one by one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    /// The program: a name looked up on `PATH`, or a path.
    pub program: PathBuf,
    /// Its arguments.
    pub args: Vec<OsString>,
    /// Variables set on top of the caller's own environment.
    pub env: Vec<(OsString, OsString)>,
}

/// The standard streams of a child process, for example `hc connect` or `ssh host hc connect`.
pub struct ChildTransport {
    /// What to run.
    spec: CommandSpec,
    /// How to start it.
    spawner: Arc<dyn Spawner>,
    /// How much of its error output to keep.
    diagnostic_bytes: usize,
}

impl ChildTransport {
    /// Describes a child transport.
    ///
    /// # Parameters
    /// - `spec`: the program, its arguments and environment.
    /// - `spawner`: how the process is started.
    /// - `diagnostic_bytes`: how much of the error output is kept (`Limits::diagnostic_bytes`).
    pub fn new(spec: CommandSpec, spawner: Arc<dyn Spawner>, diagnostic_bytes: usize) -> Self {
        ChildTransport {
            spec,
            spawner,
            diagnostic_bytes,
        }
    }
}

/// Kills and reaps the child it owns; shared with the connection so that closing really ends the process.
struct ChildCloser(Mutex<Option<Child>>);

impl Closer for ChildCloser {
    fn close(&self) {
        if let Some(mut child) = self.0.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildCloser {
    fn drop(&mut self) {
        self.close();
    }
}

impl Transport for ChildTransport {
    fn open(self: Box<Self>) -> io::Result<TransportParts> {
        let mut command = self.spawner.command(&self.spec.program);
        command.args(&self.spec.args);
        command.envs(self.spec.env.iter().map(|(k, v)| (k, v)));
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other(
                "the child process has no standard streams",
            ));
        };
        let diagnostics = match Diagnostics::drain(stderr, self.diagnostic_bytes) {
            Ok(d) => d,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        Ok(TransportParts {
            reader: Box::new(stdout),
            writer: Box::new(stdin),
            closer: Arc::new(ChildCloser(Mutex::new(Some(child)))),
            diagnostics: Some(diagnostics),
        })
    }
}

/// How long a connection to a loopback port may take. The port is on this computer, so a longer wait means that
/// nothing listens or the listener is stuck.
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// A TCP connection to a port of this computer: the local end of an `ssh -L` forward, on every OS (a Unix socket
/// does not exist on Windows). It refuses an address that is not a loopback one, so the library never speaks
/// plain TCP to another computer.
// TEST:transport_tcp[a_tcp_transport_moves_bytes_and_closes, a_tcp_transport_refuses_a_remote_address, a_closed_port_is_an_error]
pub struct TcpTransport {
    /// The port to connect to.
    addr: SocketAddr,
}

impl TcpTransport {
    /// A transport that connects to `addr` when it opens.
    ///
    /// # Parameters
    /// - `addr`: the address; only a loopback one is accepted, checked when the transport opens.
    pub fn connect(addr: SocketAddr) -> Self {
        TcpTransport { addr }
    }
}

/// Shuts both directions of a TCP stream down, which makes a blocked read on a clone return at once.
struct TcpCloser(TcpStream);

impl Closer for TcpCloser {
    fn close(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

impl Transport for TcpTransport {
    fn open(self: Box<Self>) -> io::Result<TransportParts> {
        if !self.addr.ip().is_loopback() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "only a port of this computer can be used as a transport",
            ));
        }
        let stream = TcpStream::connect_timeout(&self.addr, TCP_CONNECT_TIMEOUT)?;
        // The protocols above send small frames and wait for answers: a delayed send would add its delay to each.
        let _ = stream.set_nodelay(true);
        Ok(TransportParts {
            reader: Box::new(stream.try_clone()?),
            writer: Box::new(stream.try_clone()?),
            closer: Arc::new(TcpCloser(stream)),
            diagnostics: None,
        })
    }
}

/// A Unix domain socket (Unix only; Windows has no Unix socket path to dial, see [`TcpTransport`]).
#[cfg(unix)]
pub struct UnixTransport {
    /// The connected stream, or the path to connect to.
    source: UnixSource,
}

#[cfg(unix)]
enum UnixSource {
    /// Connect to the socket at this path after checking its directory.
    Path(PathBuf),
    /// A stream somebody else connected (tests).
    Stream(std::os::unix::net::UnixStream),
}

#[cfg(unix)]
impl UnixTransport {
    /// A transport that connects to the socket at `path`. The check of the directory happens when it opens.
    ///
    /// # Parameters
    /// - `path`: the socket path.
    pub fn connect(path: impl Into<PathBuf>) -> Self {
        UnixTransport {
            source: UnixSource::Path(path.into()),
        }
    }

    /// A transport over a stream that is already connected (the other end of `UnixStream::pair()` in tests).
    ///
    /// # Parameters
    /// - `stream`: the connected stream.
    pub fn from_stream(stream: std::os::unix::net::UnixStream) -> Self {
        UnixTransport {
            source: UnixSource::Stream(stream),
        }
    }
}

/// Shuts both directions of a socket down, which makes a blocked read on a clone return at once.
#[cfg(unix)]
struct SocketCloser(std::os::unix::net::UnixStream);

#[cfg(unix)]
impl Closer for SocketCloser {
    fn close(&self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}

/// Refuses a socket whose directory another user can write to (design section 8).
///
/// # Parameters
/// - `path`: the socket path.
///
/// # Errors
/// `PermissionDenied` when the directory is writable by its group or by others, `InvalidInput` when the path has
/// no directory or the file is not a socket.
#[cfg(unix)]
pub fn check_socket_path(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the socket path has no directory",
            )
        })?;
    let mode = std::fs::metadata(dir)?.permissions().mode();
    if mode & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the socket's directory can be written by other users",
        ));
    }
    if !std::fs::symlink_metadata(path)?.file_type().is_socket() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path is not a socket",
        ));
    }
    Ok(())
}

#[cfg(unix)]
impl Transport for UnixTransport {
    fn open(self: Box<Self>) -> io::Result<TransportParts> {
        let stream = match self.source {
            UnixSource::Path(path) => {
                check_socket_path(&path)?;
                std::os::unix::net::UnixStream::connect(path)?
            }
            UnixSource::Stream(stream) => stream,
        };
        Ok(TransportParts {
            reader: Box::new(stream.try_clone()?),
            writer: Box::new(stream.try_clone()?),
            closer: Arc::new(SocketCloser(stream)),
            diagnostics: None,
        })
    }
}

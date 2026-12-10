//! A relay that stands between a client and a backend's Unix socket and can cut connections on purpose (design D47,
//! the `reconnect` scenario).
//!
//! The relay listens on a socket of its own and, for every connection it accepts, opens one to the backend and copies
//! the bytes both ways without looking at them (apart from the first line of what the client sends, which tells a Rex
//! data connection from a Rex control connection). [`Relay::cut`] closes the connections it names at once, in both
//! directions, so that each end sees an ordinary close, and can then refuse new connections for a while.
//!
//! What a cut here is not: a silent loss that waits for a timeout. Both ends are told at once, so the time a real
//! network needs to notice that a link is gone is not in any measurement made through it.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What a connection turned out to be, read from the first bytes the client sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Nothing has been sent yet.
    Unknown,
    /// A Rex data connection (`GET /api/data`).
    Data,
    /// A Rex control connection (`GET /api/control`).
    Control,
    /// Anything else: a herdr-core connection, for one.
    Other,
}

impl Kind {
    /// Tells the kind of a connection from the first bytes the client sent on it.
    ///
    /// * `bytes` - the first chunk read from the client.
    // TEST:cut[a_data_cut_leaves_other_connections_alone]
    pub fn of_first_bytes(bytes: &[u8]) -> Kind {
        if bytes.starts_with(b"GET /api/data") {
            Kind::Data
        } else if bytes.starts_with(b"GET /api/control") {
            Kind::Control
        } else {
            Kind::Other
        }
    }
}

/// Which connections a cut closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    /// Every connection.
    All,
    /// Only Rex data connections.
    Data,
}

impl Which {
    /// Whether a connection of this kind is one the cut names.
    ///
    /// * `kind` - the kind of the connection.
    fn takes(self, kind: Kind) -> bool {
        match self {
            Which::All => true,
            Which::Data => kind == Kind::Data,
        }
    }
}

/// One connection the relay holds.
struct Entry {
    /// The kind, known once the client has sent its first bytes.
    kind: Kind,
    /// The client's end, kept to shut it down.
    client: UnixStream,
    /// The backend's end, kept to shut it down.
    backend: UnixStream,
}

/// What the threads of a relay share.
struct State {
    /// The open connections by number.
    conns: HashMap<u64, Entry>,
    /// The refusals in force: connections the cut named are closed until the instant.
    refusals: Vec<(Which, Instant)>,
    /// Set when the relay is being closed.
    stopped: bool,
}

/// The relay's shared part.
struct Shared {
    /// The backend's socket.
    backend: PathBuf,
    /// The state, under one lock held only for short steps.
    state: Mutex<State>,
    /// The number of the next connection.
    next: AtomicU64,
}

impl Shared {
    /// Locks the state; a thread that panicked cannot leave it half changed, so a poisoned lock is still usable.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a connection of this kind is being refused now.
    ///
    /// * `kind` - the kind of the connection; `Unknown` is asked at accept time, when only a refusal of everything
    ///   applies.
    fn refusing(&self, kind: Kind) -> bool {
        let now = Instant::now();
        self.lock()
            .refusals
            .iter()
            .any(|(which, until)| *until > now && which.takes(kind))
    }
}

/// A relay with its listening socket.
///
/// Dropping it closes every connection, stops the threads and removes its socket and folder.
// TEST:cut[bytes_pass_both_ways_and_a_cut_closes_them]
pub struct Relay {
    /// The folder that holds the socket.
    dir: PathBuf,
    /// The socket clients connect to.
    path: PathBuf,
    /// The shared part.
    shared: Arc<Shared>,
    /// The thread that accepts connections.
    accept: Option<JoinHandle<()>>,
}

/// Makes a folder name that is short (a Unix socket path has a small limit) and not used by another relay.
fn fresh_dir() -> PathBuf {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "dgr-cut-{}-{}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::SeqCst)
    ))
}

impl Relay {
    /// Starts a relay in front of a backend's socket.
    ///
    /// * `backend` - the backend's Unix socket.
    ///
    /// Returns the relay, or the error of making its folder or socket.
    pub fn start(backend: &Path) -> std::io::Result<Relay> {
        let dir = fresh_dir();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("r.sock");
        let listener = match UnixListener::bind(&path) {
            Ok(listener) => listener,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(error);
            }
        };
        let shared = Arc::new(Shared {
            backend: backend.to_path_buf(),
            state: Mutex::new(State {
                conns: HashMap::new(),
                refusals: Vec::new(),
                stopped: false,
            }),
            next: AtomicU64::new(0),
        });
        let accept = {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("dgr-cut-accept".into())
                .spawn(move || accept_loop(&listener, &shared))?
        };
        Ok(Relay {
            dir,
            path,
            shared,
            accept: Some(accept),
        })
    }

    /// The socket clients connect to instead of the backend's.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Closes connections now, in both directions, and refuses the ones that follow for a while.
    ///
    /// * `which` - the connections to close, and to refuse afterwards.
    /// * `outage` - how long new connections of that kind are accepted and closed at once; zero lets them through
    ///   straight away.
    ///
    /// Returns the instant the cut began (read before the first connection was closed), and how many connections it
    /// closed.
    // TEST:cut[bytes_pass_both_ways_and_a_cut_closes_them, an_outage_refuses_new_connections_until_it_is_over]
    pub fn cut(&self, which: Which, outage: Duration) -> (Instant, usize) {
        let at = Instant::now();
        let victims: Vec<(UnixStream, UnixStream)> = {
            let mut state = self.shared.lock();
            if !outage.is_zero() {
                state.refusals.push((which, at + outage));
            }
            state
                .conns
                .values()
                .filter(|entry| which.takes(entry.kind))
                .filter_map(|entry| {
                    Some((
                        entry.client.try_clone().ok()?,
                        entry.backend.try_clone().ok()?,
                    ))
                })
                .collect()
        };
        for (client, backend) in &victims {
            let _ = client.shutdown(Shutdown::Both);
            let _ = backend.shutdown(Shutdown::Both);
        }
        (at, victims.len())
    }

    /// How many connections are open now (of every kind).
    pub fn open(&self) -> usize {
        self.shared.lock().conns.len()
    }
}

impl Drop for Relay {
    /// Closes everything the relay holds and removes its socket and folder.
    fn drop(&mut self) {
        let victims: Vec<(UnixStream, UnixStream)> = {
            let mut state = self.shared.lock();
            state.stopped = true;
            state
                .conns
                .values()
                .filter_map(|entry| {
                    Some((
                        entry.client.try_clone().ok()?,
                        entry.backend.try_clone().ok()?,
                    ))
                })
                .collect()
        };
        for (client, backend) in &victims {
            let _ = client.shutdown(Shutdown::Both);
            let _ = backend.shutdown(Shutdown::Both);
        }
        // The accepting thread waits in `accept`; a connection of our own wakes it, and it sees the flag.
        let _ = UnixStream::connect(&self.path);
        if let Some(handle) = self.accept.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Accepts clients until the relay is stopped and gives each its own thread.
///
/// * `listener` - the relay's socket.
/// * `shared` - the shared part.
fn accept_loop(listener: &UnixListener, shared: &Arc<Shared>) {
    for client in listener.incoming() {
        if shared.lock().stopped {
            return;
        }
        let Ok(client) = client else { continue };
        // During an outage of every connection nothing is let through: the client is closed at once.
        if shared.refusing(Kind::Unknown) {
            let _ = client.shutdown(Shutdown::Both);
            continue;
        }
        let shared = Arc::clone(shared);
        let _ = std::thread::Builder::new()
            .name("dgr-cut-conn".into())
            .spawn(move || serve(&shared, client));
    }
}

/// Serves one client: connects to the backend and copies bytes both ways until either side ends.
///
/// * `shared` - the shared part.
/// * `client` - the accepted connection.
fn serve(shared: &Arc<Shared>, client: UnixStream) {
    let Ok(backend) = UnixStream::connect(&shared.backend) else {
        let _ = client.shutdown(Shutdown::Both);
        return;
    };
    let id = shared.next.fetch_add(1, Ordering::SeqCst);
    let (Ok(client_copy), Ok(backend_copy)) = (client.try_clone(), backend.try_clone()) else {
        return;
    };
    shared.lock().conns.insert(
        id,
        Entry {
            kind: Kind::Unknown,
            client: client_copy,
            backend: backend_copy,
        },
    );
    // Client to backend runs on a thread of its own; backend to client runs here. Either end finishing closes both,
    // so the other direction stops as well.
    let up = {
        let (Ok(client), Ok(backend)) = (client.try_clone(), backend.try_clone()) else {
            shared.lock().conns.remove(&id);
            return;
        };
        let shared = Arc::clone(shared);
        std::thread::Builder::new()
            .name("dgr-cut-up".into())
            .spawn(move || upstream(&shared, id, client, backend))
    };
    downstream(&client, &backend);
    let _ = client.shutdown(Shutdown::Both);
    let _ = backend.shutdown(Shutdown::Both);
    if let Ok(up) = up {
        let _ = up.join();
    }
    shared.lock().conns.remove(&id);
}

/// Copies what the backend sends to the client.
///
/// * `client` - the client's end.
/// * `backend` - the backend's end.
fn downstream(client: &UnixStream, backend: &UnixStream) {
    copy(backend, client, |_| true);
}

/// Copies what the client sends to the backend, and sorts the connection by its first bytes.
///
/// * `shared` - the shared part.
/// * `id` - the connection's number.
/// * `client` - the client's end.
/// * `backend` - the backend's end.
fn upstream(shared: &Arc<Shared>, id: u64, client: UnixStream, backend: UnixStream) {
    let mut first = true;
    copy(&client, &backend, |bytes| {
        if first {
            first = false;
            let kind = Kind::of_first_bytes(bytes);
            let refused = shared.refusing(kind);
            if let Some(entry) = shared.lock().conns.get_mut(&id) {
                entry.kind = kind;
            }
            // A connection of a refused kind is closed before anything of it reaches the backend.
            return !refused;
        }
        true
    });
    let _ = client.shutdown(Shutdown::Both);
    let _ = backend.shutdown(Shutdown::Both);
}

/// Copies bytes from one end to the other until a read ends, a write fails, or the filter says stop.
///
/// * `from` - the end to read.
/// * `to` - the end to write.
/// * `allow` - given every chunk before it is written; returning false stops the copy without writing it.
fn copy(from: &UnixStream, to: &UnixStream, mut allow: impl FnMut(&[u8]) -> bool) {
    let (mut from, mut to) = (from, to);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        if !allow(&buf[..n]) || to.write_all(&buf[..n]).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// A backend that sends back what it is sent, on a socket in a folder of its own.
    struct Echo {
        /// The folder, removed at the end.
        dir: PathBuf,
        /// The socket.
        path: PathBuf,
    }

    impl Echo {
        /// Starts the echo server on a thread that lives as long as the process.
        fn start() -> Echo {
            let dir = fresh_dir();
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("e.sock");
            let listener = UnixListener::bind(&path).unwrap();
            std::thread::spawn(move || {
                for conn in listener.incoming().flatten() {
                    std::thread::spawn(move || {
                        let (mut r, mut w) = (&conn, &conn);
                        let mut buf = [0u8; 1024];
                        while let Ok(n) = r.read(&mut buf) {
                            if n == 0 || w.write_all(&buf[..n]).is_err() {
                                return;
                            }
                        }
                    });
                }
            });
            Echo { dir, path }
        }
    }

    impl Drop for Echo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Sends a line and reads it back through the relay.
    ///
    /// * `stream` - a connection to the relay.
    /// * `line` - what to send.
    fn round_trip(stream: &mut UnixStream, line: &[u8]) -> bool {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        if stream.write_all(line).is_err() {
            return false;
        }
        let mut got = vec![0u8; line.len()];
        stream.read_exact(&mut got).is_ok() && got == line
    }

    /// Whether the other end has closed the connection (a read ends with no bytes, or with an error).
    ///
    /// * `stream` - a connection to the relay.
    fn closed(stream: &mut UnixStream) -> bool {
        // macOS answers EINVAL to a timeout set on a socket whose peer is already gone; such a socket reads at once,
        // so the error is no reason to stop.
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut one = [0u8; 1];
        !matches!(stream.read(&mut one), Ok(n) if n > 0) && {
            // A closed connection keeps being closed.
            matches!(stream.read(&mut one), Ok(0) | Err(_))
        }
    }

    /// Bytes go both ways unchanged, and a cut closes the connections at both ends.
    // TEST:cut[bytes_pass_both_ways_and_a_cut_closes_them]
    #[test]
    fn bytes_pass_both_ways_and_a_cut_closes_them() {
        let echo = Echo::start();
        let relay = Relay::start(&echo.path).unwrap();
        let mut a = UnixStream::connect(relay.path()).unwrap();
        let mut b = UnixStream::connect(relay.path()).unwrap();
        assert!(round_trip(&mut a, b"hello\n"));
        assert!(round_trip(&mut b, b"GET /api/control HTTP/1.1\r\n"));
        assert_eq!(relay.open(), 2);
        let (_, closed_count) = relay.cut(Which::All, Duration::ZERO);
        assert_eq!(closed_count, 2);
        assert!(closed(&mut a) && closed(&mut b));
        // With no outage a new connection works at once.
        let mut c = UnixStream::connect(relay.path()).unwrap();
        assert!(round_trip(&mut c, b"again\n"));
    }

    /// A cut of data connections closes those that began like one and leaves the others alone.
    // TEST:cut[a_data_cut_leaves_other_connections_alone]
    #[test]
    fn a_data_cut_leaves_other_connections_alone() {
        let echo = Echo::start();
        let relay = Relay::start(&echo.path).unwrap();
        let mut data = UnixStream::connect(relay.path()).unwrap();
        let mut control = UnixStream::connect(relay.path()).unwrap();
        let mut other = UnixStream::connect(relay.path()).unwrap();
        assert!(round_trip(&mut data, b"GET /api/data HTTP/1.1\r\n"));
        assert!(round_trip(&mut control, b"GET /api/control HTTP/1.1\r\n"));
        assert!(round_trip(&mut other, b"{\"hello\":1}\n"));
        let (_, closed_count) = relay.cut(Which::Data, Duration::ZERO);
        assert_eq!(closed_count, 1);
        assert!(closed(&mut data));
        assert!(round_trip(&mut control, b"still here\n"));
        assert!(round_trip(&mut other, b"and here\n"));
        assert_eq!(Kind::of_first_bytes(b"GET /api/data HTTP/1.1"), Kind::Data);
        assert_eq!(Kind::of_first_bytes(b"x"), Kind::Other);
    }

    /// During an outage new connections are closed at once; after it they work again. An outage of data
    /// connections leaves a new control connection alone.
    // TEST:cut[an_outage_refuses_new_connections_until_it_is_over]
    #[test]
    fn an_outage_refuses_new_connections_until_it_is_over() {
        let echo = Echo::start();
        let relay = Relay::start(&echo.path).unwrap();
        let (at, _) = relay.cut(Which::All, Duration::from_millis(400));
        let mut during = UnixStream::connect(relay.path()).unwrap();
        assert!(closed(&mut during), "refused during the outage");
        std::thread::sleep(
            (at + Duration::from_millis(450)).saturating_duration_since(Instant::now()),
        );
        let mut after = UnixStream::connect(relay.path()).unwrap();
        assert!(round_trip(&mut after, b"back\n"));
        // Only data connections are refused after a data cut.
        let (at, _) = relay.cut(Which::Data, Duration::from_millis(400));
        let mut control = UnixStream::connect(relay.path()).unwrap();
        assert!(round_trip(&mut control, b"GET /api/control HTTP/1.1\r\n"));
        let mut data = UnixStream::connect(relay.path()).unwrap();
        let _ = data.write_all(b"GET /api/data HTTP/1.1\r\n");
        assert!(
            closed(&mut data),
            "a data connection is refused during the outage"
        );
        std::thread::sleep(
            (at + Duration::from_millis(450)).saturating_duration_since(Instant::now()),
        );
        let mut data = UnixStream::connect(relay.path()).unwrap();
        assert!(round_trip(&mut data, b"GET /api/data HTTP/1.1\r\n"));
    }

    /// Dropping the relay closes its connections and removes its socket and folder.
    // TEST:cut[dropping_the_relay_cleans_up]
    #[test]
    fn dropping_the_relay_cleans_up() {
        let echo = Echo::start();
        let relay = Relay::start(&echo.path).unwrap();
        let path = relay.path().to_path_buf();
        let mut a = UnixStream::connect(&path).unwrap();
        assert!(round_trip(&mut a, b"x\n"));
        drop(relay);
        assert!(closed(&mut a));
        assert!(!path.exists() && !path.parent().unwrap().exists());
    }
}

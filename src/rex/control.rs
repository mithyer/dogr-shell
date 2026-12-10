//! The control connection to a Rex server (design sections 3, 7 and 8): the request and response calls, the events
//! of the server, and the lifecycle of one WebSocket on `/api/control`.
//!
//! A connection owns a [`Link`] (two threads) and a table of pending calls. The reader thread routes responses to
//! their callers and events to the subscribers; a caller never touches the transport. Every wait has a limit: a call
//! waits for its deadline or its cancel token, an event stream holds a bounded number of events (a slow reader is told
//! it overflowed and reads the world again), and `close` joins its threads with a bounded wait.
//!
//! DOGR: the protocol is Rex's `rex.control.v1` as documented in the server's own `llms.txt` (API revision 31) and
//! checked live (docs/rex-live-research.md). Nothing here is derived from another project's code.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::errors::rex_error;
use super::ws::{Incoming, Link, LinkConfig, LinkEnd, SendError, WsReader};
use crate::cancel::{CallOptions, CancelToken};
use crate::error::{ActionRequired, Error, ErrorKind};
use crate::limits::{LimitKind, Limits};
use crate::model::{BackendInfo, BackendKind, Capability, CapabilityScope, ScopedCapability};
use crate::transport::Transport;

/// The API revision this library was written for and says in its hello.
pub const API_REVISION: u32 = 31;

/// The WebSocket subprotocol of the control stream.
const CONTROL_SUBPROTOCOL: &str = "rex.control.v1";

/// How often a waiting call looks at its cancel token.
const SLICE: Duration = Duration::from_millis(25);

/// How many event streams one connection serves at the same time.
const MAX_EVENT_STREAMS: usize = 16;

/// Opens byte streams to one Rex server. The control stream and every terminal's data stream are separate
/// connections, so the connection keeps the dialer and asks it for a new transport each time.
pub trait Dialer: Send + Sync {
    /// Makes one new transport to the server. Called from any thread.
    ///
    /// Returns the transport, not yet opened; an I/O error when the address cannot be reached at all.
    fn dial(&self) -> io::Result<Box<dyn Transport>>;
}

impl<F> Dialer for F
where
    F: Fn() -> io::Result<Box<dyn Transport>> + Send + Sync,
{
    fn dial(&self) -> io::Result<Box<dyn Transport>> {
        self()
    }
}

/// Reaches a server by the path of its Unix socket.
#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct UnixDialer {
    /// The socket path.
    path: std::path::PathBuf,
}

#[cfg(unix)]
impl UnixDialer {
    /// Makes a dialer for a socket path.
    ///
    /// # Parameters
    /// - `path`: where the server listens.
    pub fn new(path: impl Into<std::path::PathBuf>) -> Self {
        UnixDialer { path: path.into() }
    }
}

#[cfg(unix)]
impl Dialer for UnixDialer {
    fn dial(&self) -> io::Result<Box<dyn Transport>> {
        Ok(Box::new(crate::transport::UnixTransport::connect(
            self.path.clone(),
        )))
    }
}

/// How a connection is opened.
#[derive(Debug, Clone)]
pub struct OpenOptions {
    /// The limits of the connection.
    pub limits: Limits,
    /// Stops the startup when cancelled; the attempt then fails with `Cancelled`.
    pub cancel: Option<CancelToken>,
    /// The client name in the hello (the server shows it in its client list).
    pub client_name: String,
    /// The client version in the hello.
    pub client_version: String,
}

impl Default for OpenOptions {
    fn default() -> Self {
        OpenOptions {
            limits: Limits::default(),
            cancel: None,
            client_name: "dogr-shell".into(),
            client_version: env!("CARGO_PKG_VERSION").into(),
        }
    }
}

/// Why a connection ended.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CloseReason {
    /// The caller closed it (or dropped the last handle).
    Local,
    /// The line broke under the reader: the server went away.
    Lost,
    /// The server closed the WebSocket with this status and reason.
    ServerClosed {
        /// The close status (1008 event backlog, 1001 keepalive, ...).
        code: u16,
        /// The reason text, capped.
        reason: String,
    },
    /// The server broke the protocol; the text holds no secrets.
    Protocol(String),
    /// A limit was exceeded.
    LimitExceeded(LimitKind),
}

/// Whether a connection can still be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    /// The handshake is done and the connection works.
    Ready,
    /// The connection ended; nothing can be sent.
    Closed(CloseReason),
}

/// What the server said about itself in `server.version` and `server.status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerFacts {
    /// The Rex version, such as `1.0.1`.
    pub rex_version: String,
    /// The platform text, such as `darwin_arm64`.
    pub platform: String,
    /// The API revision the connection works at.
    pub api_revision: u32,
    /// The identity of the host the server runs on. The machine id of this server's own blocks.
    pub host_id: String,
    /// The identity of this run of the server; it changes at every restart.
    pub instance_id: String,
}

/// Which events `session.attach_all` and `session.bootstrap` ask the server to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventScope {
    /// Every session's events except the blocks' own (`block_event`), plus the session list changes.
    Session,
    /// Also the blocks' own events (`block_event`, such as the bell) and the client events. A block's title, folder,
    /// process, status, size and exit have no events at all: they are read with the block's methods (verified on
    /// Rex 1.0.1, see the design document, section 5.4).
    All,
}

impl EventScope {
    /// The word the protocol uses.
    fn word(self) -> &'static str {
        match self {
            EventScope::Session => "session",
            EventScope::All => "all",
        }
    }
}

/// One event of the server, as the control stream delivered it.
#[derive(Debug, Clone, PartialEq)]
pub struct RexEvent {
    /// The number of the event on this connection, counted from 1.
    pub seq: u64,
    /// The event's type word (`session_event`, `block_event`, `hosts_changed`, ...).
    pub name: String,
    /// The event's payload as the server sent it.
    pub payload: Value,
}

/// The answer of one call: the result and the position in the event sequence it was answered at.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    /// The response payload (`null` when it had none).
    pub payload: Value,
    /// The number of the last event queued on this connection before the call started. Events with a number up to
    /// it are already part of the answer; later ones are not.
    pub seq: u64,
}

/// A stream of the server's events with a bounded buffer.
///
/// When the reader of the stream falls behind, events are dropped and `overflowed` turns true; the consumer then
/// reads the world again instead of applying events.
pub struct EventStream {
    /// The events, oldest first.
    rx: Receiver<RexEvent>,
    /// Set when an event was dropped because the buffer was full.
    overflow: Arc<AtomicBool>,
    /// Shows the connection that this stream still exists; the connection holds a `Weak` of it, so a dropped stream
    /// stops counting against the limit at once.
    _alive: Arc<()>,
}

impl EventStream {
    /// Waits for the next event.
    ///
    /// # Parameters
    /// - `timeout`: the longest wait.
    ///
    /// # Returns
    /// The event, `Err(Timeout)` when none came, or `Err(Disconnected)` once the connection ended and the buffer is
    /// empty.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<RexEvent, RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }

    /// Takes an event when one is waiting.
    pub fn try_recv(&self) -> Option<RexEvent> {
        self.rx.try_recv().ok()
    }

    /// Whether an event was dropped since the last call to [`EventStream::take_overflow`].
    pub fn take_overflow(&self) -> bool {
        self.overflow.swap(false, Ordering::SeqCst)
    }
}

/// What the reader gives a waiting call.
enum Reply0 {
    /// The result and the sequence number.
    Done(Value, u64),
    /// The server's error object.
    Error(Value),
    /// The connection ended before the reply.
    Failed(CloseReason),
}

/// One call waiting for its response.
struct Pending {
    /// Where the reader delivers the answer.
    tx: Sender<Reply0>,
}

/// One consumer of the event stream.
struct Subscriber {
    /// The bounded queue of the consumer.
    tx: SyncSender<RexEvent>,
    /// Set when an event had to be dropped.
    overflow: Arc<AtomicBool>,
    /// Whether the consumer's [`EventStream`] still exists.
    alive: Weak<()>,
}

/// The mutable part of what the reader and the callers share.
struct State {
    /// Why the connection ended, once it did.
    closed: Option<CloseReason>,
    /// Calls waiting for a response, by request id.
    pending: HashMap<String, Pending>,
    /// The event streams.
    subscribers: Vec<Subscriber>,
    /// The sessions this connection attached to.
    attached: HashSet<String>,
}

/// What the reader thread and every handle of one connection share.
struct Shared {
    /// The limits.
    limits: Limits,
    /// The mutable part.
    state: Mutex<State>,
    /// Wakes `wait_closed`.
    closed_cv: Condvar,
    /// The number of the next request.
    next_id: AtomicU64,
    /// The number of the last event delivered.
    last_seq: AtomicU64,
}

impl Shared {
    /// Locks the state; a poisoned lock is still usable (a panicking thread cannot leave it half-written).
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ends the connection: the first reason wins, every waiting call is told, every event stream ends.
    ///
    /// # Parameters
    /// - `reason`: why it ended.
    fn fail(&self, reason: CloseReason) {
        let mut state = self.lock();
        if state.closed.is_some() {
            return;
        }
        state.closed = Some(reason.clone());
        for (_, pending) in state.pending.drain() {
            let _ = pending.tx.send(Reply0::Failed(reason.clone()));
        }
        // Dropping the senders ends the streams once their buffers are read.
        state.subscribers.clear();
        drop(state);
        self.closed_cv.notify_all();
    }

    /// Routes one parsed message of the server.
    ///
    /// # Parameters
    /// - `message`: the message.
    ///
    /// # Returns
    /// `Err` with the reason when the message breaks the protocol badly enough to end the connection.
    // TEST:rex_wire[responses_find_their_calls_and_events_their_streams]
    fn route(&self, message: Value) -> Result<(), CloseReason> {
        match message.get("type").and_then(Value::as_str) {
            Some("response") => {
                let id = message
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CloseReason::Protocol("a response has no id".into()))?;
                let seq = message.get("seq").and_then(Value::as_u64).unwrap_or(0);
                let reply = match message.get("error") {
                    Some(error) => Reply0::Error(error.clone()),
                    None => {
                        Reply0::Done(message.get("payload").cloned().unwrap_or(Value::Null), seq)
                    }
                };
                // A response for a call that gave up is dropped.
                if let Some(pending) = self.lock().pending.remove(id) {
                    let _ = pending.tx.send(reply);
                }
                Ok(())
            }
            Some("event") => {
                let seq = message.get("seq").and_then(Value::as_u64).unwrap_or(0);
                let inner = message.get("payload").unwrap_or(&Value::Null);
                let event = RexEvent {
                    seq,
                    name: inner
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    payload: inner.get("payload").cloned().unwrap_or(Value::Null),
                };
                self.last_seq.store(seq, Ordering::SeqCst);
                self.deliver(event);
                Ok(())
            }
            // Other message types are ignored: a newer server may add them.
            _ => Ok(()),
        }
    }

    /// Hands an event to every stream; a stream that is full drops it and is marked, a gone stream is removed.
    ///
    /// # Parameters
    /// - `event`: the event.
    // TEST:rex_wire[a_slow_event_stream_overflows_and_never_blocks_the_connection]
    fn deliver(&self, event: RexEvent) {
        let mut state = self.lock();
        state
            .subscribers
            .retain(|subscriber| match subscriber.tx.try_send(event.clone()) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    subscriber.overflow.store(true, Ordering::SeqCst);
                    true
                }
                Err(TrySendError::Disconnected(_)) => false,
            });
    }
}

/// The error for a connection that ended.
///
/// # Parameters
/// - `reason`: why it ended.
pub(crate) fn closed_error(reason: &CloseReason) -> Error {
    match reason {
        CloseReason::Local => Error::new(ErrorKind::Closed, "the connection was closed"),
        CloseReason::Lost => Error::new(ErrorKind::Closed, "the connection to the server was lost"),
        CloseReason::ServerClosed { code, reason } => Error::new(
            ErrorKind::Closed,
            format!("the server closed the connection ({code}: {reason})"),
        ),
        CloseReason::Protocol(text) => Error::new(ErrorKind::Protocol, text.clone()),
        CloseReason::LimitExceeded(limit) => Error::new(
            ErrorKind::LimitExceeded,
            format!("the connection ended: a limit was exceeded ({limit:?})"),
        ),
    }
}

/// Turns the end of a link into the reason of the connection.
///
/// # Parameters
/// - `end`: how the link's receiving side ended.
fn reason_of(end: LinkEnd) -> CloseReason {
    match end {
        LinkEnd::Closed { code, reason } => CloseReason::ServerClosed { code, reason },
        LinkEnd::Lost(_) => CloseReason::Lost,
        LinkEnd::Protocol(text) => CloseReason::Protocol(text),
        LinkEnd::TooBig => CloseReason::LimitExceeded(LimitKind::FramePayload),
    }
}

/// The reader loop of the control stream, run on the link's reader thread.
///
/// # Parameters
/// - `shared`: what the connection shares.
/// - `welcome`: where the first message goes (the opener checks it) or the reason the stream ended before it.
/// - `reader`: the receiving half of the link.
fn control_reader(
    shared: Arc<Shared>,
    welcome: Sender<Result<Value, CloseReason>>,
    mut reader: WsReader,
) {
    let mut welcomed = false;
    let reason = loop {
        match reader.read() {
            Ok(Incoming::Text(text)) => {
                let message: Value = match serde_json::from_str(&text) {
                    Ok(message) => message,
                    Err(_) => break CloseReason::Protocol("a control message was not JSON".into()),
                };
                if !welcomed {
                    welcomed = true;
                    let _ = welcome.send(Ok(message));
                    continue;
                }
                if let Err(reason) = shared.route(message) {
                    break reason;
                }
            }
            Ok(Incoming::Binary(_)) => {
                break CloseReason::Protocol("the control stream carried a binary message".into());
            }
            Err(end) => break reason_of(end),
        }
    };
    if !welcomed {
        let _ = welcome.send(Err(reason.clone()));
    }
    shared.fail(reason);
}

/// What the connection owns: the link and what was learned at the start.
struct Owner {
    /// What the reader shares.
    shared: Arc<Shared>,
    /// The WebSocket.
    link: Link,
    /// Opens the data streams' transports.
    dialer: Arc<dyn Dialer>,
    /// The API revision the connection works at (known from the welcome).
    revision: u32,
    /// The server's identity; set once by `open` before the connection is handed out.
    facts: OnceLock<ServerFacts>,
    /// The largest message the server accepts from this client.
    max_send: usize,
    /// This connection's client id (`client.id` of the welcome). It is the `owner` the server reports for a block this
    /// connection owns; `None` when the welcome carried none.
    client_id: Option<String>,
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.shared.fail(CloseReason::Local);
        self.link.close();
    }
}

/// One control connection to a Rex server. Cloning shares it; the last handle closes it.
#[derive(Clone)]
pub struct RexConnection {
    /// The shared owner.
    owner: Arc<Owner>,
}

impl RexConnection {
    /// Opens the control stream: connects, upgrades to WebSocket, says hello, checks the welcome and reads the
    /// server's identity.
    ///
    /// # Parameters
    /// - `dialer`: how to reach the server (also used later for the data streams).
    /// - `options`: the limits, the cancel token and the client's name.
    ///
    /// # Errors
    /// `Transport` when the server cannot be reached or refuses the upgrade (`AuthFailed` for 401 and 403),
    /// `Unsupported` with `Incompatible` when the server and this library share no API revision, `Protocol` when the
    /// peer is not a Rex control stream, `Timeout` and `Cancelled` while waiting.
    // TEST:rex_wire[hello_and_welcome, a_wrong_welcome_is_refused, a_missing_revision_is_incompatible]
    pub fn open(dialer: Arc<dyn Dialer>, options: OpenOptions) -> Result<RexConnection, Error> {
        let OpenOptions {
            limits,
            cancel,
            client_name,
            client_version,
        } = options;
        let transport = dialer.dial().map_err(|e| {
            let mut out = Error::new(
                ErrorKind::Transport,
                format!("cannot reach the server: {}", e.kind()),
            );
            out.action = Some(ActionRequired::Unreachable);
            out
        })?;
        let shared = Arc::new(Shared {
            limits: limits.clone(),
            state: Mutex::new(State {
                closed: None,
                pending: HashMap::new(),
                subscribers: Vec::new(),
                attached: HashSet::new(),
            }),
            closed_cv: Condvar::new(),
            next_id: AtomicU64::new(1),
            last_seq: AtomicU64::new(0),
        });
        let (welcome_tx, welcome_rx) = mpsc::channel();
        let for_reader = shared.clone();
        let (link, _diagnostics) = Link::connect(
            transport,
            LinkConfig {
                host: "rex".into(),
                path: "/api/control",
                subprotocol: CONTROL_SUBPROTOCOL,
                max_message: limits.frame_payload,
                queue_bytes: limits.writer_queue_bytes,
                handshake_timeout: limits.handshake_timeout,
                join_wait: limits.join_wait,
                cancel: cancel.clone(),
                thread_name: "dogr-shell-rex-control",
            },
            move |reader| control_reader(for_reader, welcome_tx, reader),
        )?;
        let hello = json!({
            "type": "hello",
            "api_revision": API_REVISION,
            "client": {"kind": "cli", "name": client_name, "version": client_version},
        });
        if link.send_text(&hello.to_string()).is_err() {
            return Err(Error::new(
                ErrorKind::Closed,
                "the connection ended before the hello was sent",
            ));
        }
        let welcome = match wait_welcome(&welcome_rx, limits.handshake_timeout, cancel.as_ref()) {
            Ok(welcome) => welcome,
            Err(error) => {
                shared.fail(CloseReason::Local);
                link.close();
                return Err(error);
            }
        };
        let (max_send, revision) = match check_welcome(&welcome) {
            Ok(checked) => checked,
            Err(error) => {
                shared.fail(CloseReason::Local);
                link.close();
                return Err(error);
            }
        };
        let owner = Arc::new(Owner {
            shared,
            link,
            dialer,
            revision,
            facts: OnceLock::new(),
            max_send: max_send.min(limits.frame_payload),
            client_id: welcome
                .pointer("/client/id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
        });
        // The identity is read with the connection as it is. A failure here drops `connection`, which closes the link.
        let connection = RexConnection { owner };
        let facts = connection.read_facts(&limits)?;
        let _ = connection.owner.facts.set(facts);
        Ok(connection)
    }

    /// Reads `server.version` and `server.status`.
    ///
    /// # Parameters
    /// - `limits`: the limits (the startup timeout bounds each call).
    fn read_facts(&self, limits: &Limits) -> Result<ServerFacts, Error> {
        let options = CallOptions::with_timeout(limits.handshake_timeout);
        let version = self.call("server.version", json!({}), options.clone())?;
        let status = self.call("server.status", json!({}), options)?;
        let text = |value: &Value, name: &str| -> Result<String, Error> {
            value
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| {
                    Error::new(
                        ErrorKind::Protocol,
                        format!("the server's answer has no `{name}`"),
                    )
                })
        };
        Ok(ServerFacts {
            rex_version: text(&version, "rex_version")?,
            platform: text(&version, "platform").unwrap_or_default(),
            api_revision: self.owner.revision,
            host_id: text(&status, "host_id")?,
            instance_id: text(&status, "instance_id").unwrap_or_default(),
        })
    }

    /// What the server told about itself at the start.
    pub fn facts(&self) -> &ServerFacts {
        // `open` sets the facts before it returns a connection, so this is always filled.
        self.owner.facts.get().expect("the facts are set by open")
    }

    /// This connection's client id, as the server names it in a block's `owner` field.
    ///
    /// Returns `None` when the welcome carried none; ownership then cannot be told apart from another client's.
    // TEST:rex_wire[hello_and_welcome]
    pub fn client_id(&self) -> Option<&str> {
        self.owner.client_id.as_deref()
    }

    /// The dialer this connection was opened with; the data streams use it.
    pub(crate) fn dialer(&self) -> &Arc<dyn Dialer> {
        &self.owner.dialer
    }

    /// The largest request the server accepts from this client, in bytes of the whole JSON message. A caller that
    /// splits a long text into several calls keeps each one well below it.
    pub(crate) fn max_send(&self) -> usize {
        self.owner.max_send
    }

    /// The limits of this connection.
    pub fn limits(&self) -> &Limits {
        &self.owner.shared.limits
    }

    /// Whether the connection can still be used.
    pub fn state(&self) -> ConnectionState {
        match &self.owner.shared.lock().closed {
            None => ConnectionState::Ready,
            Some(reason) => ConnectionState::Closed(reason.clone()),
        }
    }

    /// Waits until the connection ended.
    ///
    /// # Parameters
    /// - `timeout`: the longest wait.
    ///
    /// # Returns
    /// The reason when it ended in time, `None` otherwise.
    pub fn wait_closed(&self, timeout: Duration) -> Option<CloseReason> {
        let deadline = Instant::now() + timeout;
        let mut state = self.owner.shared.lock();
        loop {
            if let Some(reason) = &state.closed {
                return Some(reason.clone());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            state = self
                .owner
                .shared
                .closed_cv
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Closes the connection and waits (bounded) for its threads.
    ///
    /// # Returns
    /// Whether both threads ended in time.
    pub fn close(&self) -> bool {
        self.owner.shared.fail(CloseReason::Local);
        self.owner.link.close()
    }

    /// What the server is and what it can do, from what the connection learned.
    ///
    /// The capabilities are the ones this adapter implements on a Rex server of the revision it works at. `BinaryInput`
    /// and `AutomaticReplies` are absent on purpose: Rex's `write` takes UTF-8 text only (design decision D11), and
    /// the server answers terminal queries itself (decision D23), so a client's automatic replies are suppressed.
    // TEST:rex_wire[info_lists_what_rex_can_do]
    pub fn info(&self) -> BackendInfo {
        const SUPPORTED: &[Capability] = &[
            Capability::TerminalAttach,
            Capability::RestoreSnapshot,
            Capability::ObserveOnly,
            Capability::LayoutServerOwned,
            Capability::TerminalAdmin,
            Capability::AgentStatus,
        ];
        BackendInfo {
            kind: BackendKind::Rex,
            version: self.facts().rex_version.clone(),
            generation: None,
            revision: Some(self.owner.revision),
            capabilities: SUPPORTED
                .iter()
                .map(|capability| ScopedCapability {
                    capability: *capability,
                    scope: CapabilityScope::Connection,
                })
                .collect(),
        }
    }

    /// Starts an event stream. Events arrive only for sessions this connection attached to and, after
    /// [`RexConnection::attach_all`], for the whole server.
    ///
    /// # Parameters
    /// - `capacity`: how many events the stream buffers before it drops the next ones.
    ///
    /// # Errors
    /// `LimitExceeded` when the connection already serves the most streams, `Closed` when it ended.
    // TEST:rex_wire[event_streams_are_limited_and_a_dropped_stream_does_not_count]
    pub fn events(&self, capacity: usize) -> Result<EventStream, Error> {
        let (tx, rx) = mpsc::sync_channel(capacity.max(1));
        let overflow = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(());
        let mut state = self.owner.shared.lock();
        if let Some(reason) = &state.closed {
            return Err(closed_error(reason));
        }
        // A stream that was dropped does not count.
        state.subscribers.retain(|s| s.alive.strong_count() > 0);
        if state.subscribers.len() >= MAX_EVENT_STREAMS {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "too many event streams are open on this connection",
            ));
        }
        state.subscribers.push(Subscriber {
            tx,
            overflow: overflow.clone(),
            alive: Arc::downgrade(&alive),
        });
        Ok(EventStream {
            rx,
            overflow,
            _alive: alive,
        })
    }

    /// Attaches to one session: the connection then receives its events and may open data streams to its blocks.
    /// Calling it again is safe and returns a fresh view.
    ///
    /// # Parameters
    /// - `session_id`: the session.
    /// - `options`: the call's deadline and cancel token. The call only reads and attaches, so a lost reply is a
    ///   plain timeout and the call can simply be repeated.
    ///
    /// # Returns
    /// The `session.attach` result (`client_id` and `view`) and the event position it was answered at.
    ///
    /// # Errors
    /// `NotFound` when no session has that id, and the errors of [`RexConnection::call`].
    // TEST:rex_wire[attach_remembers_the_session_and_block_calls_attach_again_on_conflict]
    pub fn attach_session(&self, session_id: &str, options: CallOptions) -> Result<Reply, Error> {
        let reply =
            self.call_with_seq("session.attach", json!({"session_id": session_id}), options)?;
        self.owner
            .shared
            .lock()
            .attached
            .insert(session_id.to_owned());
        Ok(reply)
    }

    /// Attaches to a session unless this connection already did.
    ///
    /// # Parameters
    /// - `session_id`: the session.
    /// - `options`: as for [`RexConnection::attach_session`].
    pub fn ensure_attached(&self, session_id: &str, options: CallOptions) -> Result<(), Error> {
        if self.owner.shared.lock().attached.contains(session_id) {
            return Ok(());
        }
        self.attach_session(session_id, options).map(|_| ())
    }

    /// Whether this connection attached to the session.
    ///
    /// # Parameters
    /// - `session_id`: the session.
    pub fn is_attached(&self, session_id: &str) -> bool {
        self.owner.shared.lock().attached.contains(session_id)
    }

    /// Starts events for the whole server and lists its sessions, without joining any session.
    ///
    /// # Parameters
    /// - `scope`: which events to receive; calling it again replaces the scope.
    /// - `options`: as for [`RexConnection::attach_session`].
    ///
    /// # Returns
    /// The `session.attach_all` result (`sessions`) and the event position it was answered at.
    pub fn attach_all(&self, scope: EventScope, options: CallOptions) -> Result<Reply, Error> {
        self.call_with_seq(
            "session.attach_all",
            json!({"event_scope": scope.word()}),
            options,
        )
    }

    /// Sets up the connection in one call: events for the whole server, the session list, and attachment to the
    /// named sessions (design section 5.4).
    ///
    /// # Parameters
    /// - `scope`: which events to receive.
    /// - `attach`: the sessions to attach to, in order; an empty list attaches none.
    /// - `options`: as for [`RexConnection::attach_session`].
    ///
    /// # Returns
    /// The `session.bootstrap` result (server status, session list and the views of the attached sessions) and the
    /// event position it was answered at.
    // TEST:rex_wire[bootstrap_marks_the_named_sessions_attached]
    pub fn bootstrap(
        &self,
        scope: EventScope,
        attach: &[String],
        options: CallOptions,
    ) -> Result<Reply, Error> {
        let reply = self.call_with_seq(
            "session.bootstrap",
            json!({"event_scope": scope.word(), "attach_session_ids": attach}),
            options,
        )?;
        // The server skips ids it does not know, so only the sessions it returned a view for count as attached.
        let attached: Vec<String> = reply
            .payload
            .get("attached_sessions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.pointer("/session/session_id").and_then(Value::as_str))
            .map(str::to_owned)
            .collect();
        self.owner.shared.lock().attached.extend(attached);
        Ok(reply)
    }

    /// Calls a method of a block (`com.superlogical.terminal.write`, `...resize`, `...process`, ...).
    ///
    /// The connection attaches to the session first when it has not. A `conflict` answer means the request did not
    /// run (the attachment was lost, for example after the session was restored); the call then attaches again and
    /// repeats once, which is safe for a changing call too, because a refused request changed nothing.
    ///
    /// # Parameters
    /// - `session_id`: the session that holds the block.
    /// - `block_id`: the block.
    /// - `method`: the block method's full name.
    /// - `args`: the method's own arguments (they go under `args`).
    /// - `options`: the deadline, the cancel token and whether the call changes something.
    ///
    /// # Errors
    /// As [`RexConnection::call`]; `NotFound` for an unknown session, block or method of the block.
    // TEST:rex_wire[attach_remembers_the_session_and_block_calls_attach_again_on_conflict]
    pub fn block_call(
        &self,
        session_id: &str,
        block_id: &str,
        method: &str,
        args: Value,
        options: CallOptions,
    ) -> Result<Value, Error> {
        let payload = json!({"session_id": session_id, "block_id": block_id, "args": args});
        self.session_call(session_id, method, payload, options)
    }

    /// Calls a control method that needs this connection to be attached to a session (`data.connect`,
    /// `block.event`, and the block methods that [`RexConnection::block_call`] wraps).
    ///
    /// The connection attaches to the session first when it has not. A `conflict` answer means the request did not
    /// run, so the call attaches again and repeats once; that is safe for a changing call too.
    ///
    /// # Parameters
    /// - `session_id`: the session the call needs.
    /// - `method`: the control method's name.
    /// - `payload`: the complete request payload.
    /// - `options`: the deadline, the cancel token and whether the call changes something.
    ///
    /// # Errors
    /// As [`RexConnection::call`].
    // TEST:rex_wire[attach_remembers_the_session_and_block_calls_attach_again_on_conflict]
    pub(crate) fn session_call(
        &self,
        session_id: &str,
        method: &str,
        payload: Value,
        options: CallOptions,
    ) -> Result<Value, Error> {
        let attach_options = CallOptions {
            mutating: false,
            ..options.clone()
        };
        self.ensure_attached(session_id, attach_options.clone())?;
        match self.call(method, payload.clone(), options.clone()) {
            Err(error) if error.kind == ErrorKind::Conflict => {
                self.attach_session(session_id, attach_options)?;
                self.call(method, payload, options)
            }
            other => other,
        }
    }

    /// The number of the last event this connection received.
    pub fn last_event_seq(&self) -> u64 {
        self.owner.shared.last_seq.load(Ordering::SeqCst)
    }

    /// Calls a method and returns its payload.
    ///
    /// # Parameters
    /// - `method`: the method name.
    /// - `payload`: the request payload (an object).
    /// - `options`: the deadline, the cancel token and whether the call changes something. A mutating call whose
    ///   reply is lost fails with `OutcomeUnknown` and is never repeated.
    ///
    /// # Errors
    /// The server's own refusal, mapped to an error kind by the connection, `LimitExceeded` when the request is larger than the server
    /// accepts or too many calls wait, `Timeout`, `Cancelled`, `OutcomeUnknown`, or `Closed` when the connection
    /// ended.
    // TEST:rex_wire[calls_time_out_cancel_and_report_unknown_outcomes, a_server_error_reaches_the_caller]
    pub fn call(&self, method: &str, payload: Value, options: CallOptions) -> Result<Value, Error> {
        self.call_with_seq(method, payload, options)
            .map(|reply| reply.payload)
    }

    /// Like [`RexConnection::call`], and also returns the event sequence position of the answer.
    ///
    /// # Parameters
    /// - `method`: the method name.
    /// - `payload`: the request payload.
    /// - `options`: as for [`RexConnection::call`].
    // TEST:rex_wire[responses_find_their_calls_and_events_their_streams]
    pub fn call_with_seq(
        &self,
        method: &str,
        payload: Value,
        options: CallOptions,
    ) -> Result<Reply, Error> {
        let shared = &self.owner.shared;
        if options.cancelled() {
            return Err(Error::new(
                ErrorKind::Cancelled,
                format!("{method}: cancelled before it was sent"),
            ));
        }
        let id = shared.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let (tx, rx) = mpsc::channel();
        let body =
            json!({"type": "request", "id": id, "method": method, "payload": payload}).to_string();
        if body.len() > self.owner.max_send {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                format!("{method}: the request is larger than the server accepts"),
            ));
        }
        {
            let mut state = shared.lock();
            if let Some(reason) = &state.closed {
                return Err(closed_error(reason));
            }
            if state.pending.len() >= shared.limits.pending_calls {
                return Err(Error::new(
                    ErrorKind::LimitExceeded,
                    "too many calls are waiting for a reply",
                ));
            }
            state.pending.insert(id.clone(), Pending { tx });
        }
        if let Err(error) = self.owner.link.send_text(&body) {
            shared.lock().pending.remove(&id);
            return Err(match error {
                SendError::Full => Error::new(
                    ErrorKind::LimitExceeded,
                    "the writer queue is full; nothing was sent",
                ),
                SendError::Closed => match &shared.lock().closed {
                    Some(reason) => closed_error(reason),
                    None => Error::new(ErrorKind::Closed, "the connection was closed"),
                },
                SendError::Unencodable => Error::new(
                    ErrorKind::Protocol,
                    format!("{method}: the request cannot be encoded"),
                ),
            });
        }
        let deadline = Instant::now() + options.timeout.unwrap_or(shared.limits.call_timeout);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let slice = if options.cancel.is_some() {
                left.min(SLICE)
            } else {
                left
            };
            match rx.recv_timeout(slice) {
                Ok(reply) => return finish(method, &options, reply),
                Err(RecvTimeoutError::Disconnected) => {
                    let reason = shared.lock().closed.clone().unwrap_or(CloseReason::Lost);
                    return Err(closed_error(&reason));
                }
                Err(RecvTimeoutError::Timeout) => {
                    let cancelled = options.cancelled();
                    if !cancelled && Instant::now() < deadline {
                        continue;
                    }
                    return self.give_up(method, &options, &id, &rx, cancelled);
                }
            }
        }
    }

    /// Ends the wait of a call that ran out of time or was cancelled.
    ///
    /// # Parameters
    /// - `method`: the method, for messages.
    /// - `options`: the call's options.
    /// - `id`: the request id.
    /// - `rx`: the receiver of the answer; a reply that was routed while giving up is still taken.
    /// - `cancelled`: whether the cancel token ended the wait.
    fn give_up(
        &self,
        method: &str,
        options: &CallOptions,
        id: &str,
        rx: &Receiver<Reply0>,
        cancelled: bool,
    ) -> Result<Reply, Error> {
        let removed = self.owner.shared.lock().pending.remove(id).is_some();
        if !removed && let Ok(reply) = rx.try_recv() {
            return finish(method, options, reply);
        }
        Err(if options.mutating {
            let how = if cancelled {
                "was cancelled"
            } else {
                "got no reply"
            };
            Error::new(
                ErrorKind::OutcomeUnknown,
                format!("{method}: the call {how}; the request may have been applied"),
            )
        } else if cancelled {
            Error::new(ErrorKind::Cancelled, format!("{method}: cancelled"))
        } else {
            Error::new(
                ErrorKind::Timeout,
                format!("{method}: no reply from the server in time"),
            )
        })
    }
}

/// Turns a reply into the call's result or error.
///
/// # Parameters
/// - `method`: the method, for messages.
/// - `options`: the call's options (a mutating call whose connection ended reports an unknown outcome).
/// - `reply`: what the reader delivered.
fn finish(method: &str, options: &CallOptions, reply: Reply0) -> Result<Reply, Error> {
    match reply {
        Reply0::Done(payload, seq) => Ok(Reply { payload, seq }),
        Reply0::Error(error) => Err(rex_error(method, &error)),
        Reply0::Failed(reason) if options.mutating => Err(Error::new(
            ErrorKind::OutcomeUnknown,
            format!(
                "{method}: the connection ended before the reply ({reason:?}); the request may have been applied"
            ),
        )),
        Reply0::Failed(reason) => Err(closed_error(&reason)),
    }
}

/// Waits for the welcome message.
///
/// # Parameters
/// - `rx`: where the reader sends the first message.
/// - `timeout`: how long to wait.
/// - `cancel`: stops the wait when cancelled.
fn wait_welcome(
    rx: &Receiver<Result<Value, CloseReason>>,
    timeout: Duration,
    cancel: Option<&CancelToken>,
) -> Result<Value, Error> {
    let deadline = Instant::now() + timeout;
    loop {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(Error::new(
                ErrorKind::Cancelled,
                "the connection attempt was cancelled",
            ));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Error::new(
                ErrorKind::Timeout,
                "no welcome from the server in time",
            ));
        }
        match rx.recv_timeout(left.min(SLICE)) {
            Ok(Ok(message)) => return Ok(message),
            Ok(Err(reason)) => return Err(refused(&reason)),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(Error::new(
                    ErrorKind::Closed,
                    "the connection ended before the welcome",
                ));
            }
        }
    }
}

/// Explains why a stream ended before the welcome.
///
/// # Parameters
/// - `reason`: how it ended.
fn refused(reason: &CloseReason) -> Error {
    match reason {
        // The server closes with 1008 when no API revision is common to both sides.
        CloseReason::ServerClosed { code: 1008, reason } => {
            let mut error = Error::new(
                ErrorKind::Unsupported,
                format!("the server and this library share no API revision ({reason})"),
            );
            error.action = Some(ActionRequired::Incompatible);
            error
        }
        other => closed_error(other),
    }
}

/// Checks the welcome message and reads the limits and the revision from it.
///
/// # Parameters
/// - `welcome`: the first message of the server.
///
/// # Returns
/// The largest message the server accepts and the API revision the connection works at.
// TEST:rex_wire[a_wrong_welcome_is_refused, a_missing_revision_is_incompatible]
fn check_welcome(welcome: &Value) -> Result<(usize, u32), Error> {
    if welcome.get("type").and_then(Value::as_str) != Some("welcome")
        || welcome.get("protocol").and_then(Value::as_str) != Some(CONTROL_SUBPROTOCOL)
    {
        return Err(Error::new(
            ErrorKind::Protocol,
            "the peer did not answer as a Rex control stream",
        ));
    }
    let revision = welcome
        .get("api_revision")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| Error::new(ErrorKind::Protocol, "the welcome has no API revision"))?;
    if revision != API_REVISION {
        let mut error = Error::new(
            ErrorKind::Unsupported,
            format!(
                "the server works at API revision {revision}; this library is written for {API_REVISION}"
            ),
        );
        error.action = Some(ActionRequired::Incompatible);
        return Err(error);
    }
    // At least 65536 by the protocol; a smaller or missing number is refused rather than guessed.
    let max = welcome
        .pointer("/limits/max_message_bytes")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n >= 65536)
        .ok_or_else(|| {
            Error::new(
                ErrorKind::Protocol,
                "the welcome has no usable message limit",
            )
        })?;
    Ok((max, revision))
}

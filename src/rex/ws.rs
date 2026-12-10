//! The WebSocket link under Rex's control stream and data streams (design sections 3 and 8).
//!
//! A link owns two threads, like a herdr connection: a writer that drains a bounded queue onto the transport, and a
//! reader that runs the caller's loop over the incoming messages. `tungstenite` only reads and checks the frames of
//! the peer and encodes this side's frames; the library moves the bytes itself, so every wait has a limit and a
//! slow peer can never block a sender (a send is a push into the bounded queue, never a blocking write).
//!
//! The reader thread owns the receiving state of the socket. Its answers to the peer (pongs, the echo of a close)
//! go through the same queue. Frames this side originates (text, binary, close) are encoded by a second,
//! send-only context behind a mutex, so any thread may send while the reader waits.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tungstenite::client::{IntoClientRequest, client_with_config};
use tungstenite::error::{CapacityError, Error as WsError, ProtocolError};
use tungstenite::handshake::HandshakeError;
use tungstenite::http::HeaderValue;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::{
    CloseFrame, Message, Role, WebSocket, WebSocketConfig, WebSocketContext,
};

use crate::cancel::CancelToken;
use crate::error::{ActionRequired, Error, ErrorKind};
use crate::queue::{PushError, WriterQueue, join_bounded};
use crate::transport::{Closer, Diagnostics, Transport, TransportParts};

/// How often a waiting open looks at its cancel token.
const SLICE: Duration = Duration::from_millis(25);

/// How long a graceful close waits for its close frame to leave the queue.
const FLUSH_WAIT: Duration = Duration::from_millis(500);

/// One message of the peer that the adapters use. Pings and pongs are answered inside the reader and never shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Incoming {
    /// A text message (Rex's control stream).
    Text(String),
    /// A binary message (Rex's data streams).
    Binary(Vec<u8>),
}

/// Why the receiving side ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinkEnd {
    /// The peer sent a close frame.
    Closed {
        /// The status code of the frame (1005 when it had none).
        code: u16,
        /// The reason text of the frame, capped.
        reason: String,
    },
    /// The line broke or this side shut it down.
    Lost(String),
    /// The peer broke the WebSocket protocol (bad frame, invalid UTF-8, a binary message on a text stream).
    Protocol(String),
    /// One message was larger than the limit.
    TooBig,
}

/// Why a send failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendError {
    /// The writer queue holds its limit; nothing was queued.
    Full,
    /// The link ended.
    Closed,
    /// The message could not be encoded (larger than the writer queue can ever hold, or an invalid state).
    Unencodable,
}

/// What a link needs to open.
#[derive(Debug, Clone)]
pub(crate) struct LinkConfig {
    /// The `Host` header value (a Unix socket has no host; the server does not look at it).
    pub host: String,
    /// The request path, such as `/api/control`.
    pub path: &'static str,
    /// The WebSocket subprotocol both sides must agree on.
    pub subprotocol: &'static str,
    /// The largest message the reader accepts.
    pub max_message: usize,
    /// How many bytes may wait in the writer queue.
    pub queue_bytes: usize,
    /// How long the upgrade may take.
    pub handshake_timeout: Duration,
    /// How long `close` waits for each thread.
    pub join_wait: Duration,
    /// Stops the open when cancelled.
    pub cancel: Option<CancelToken>,
    /// The name prefix of the threads.
    pub thread_name: &'static str,
}

/// The stream the WebSocket machinery reads and writes: reads come from the transport, writes go into the queue.
struct Duplex {
    /// The transport's read side.
    reader: Box<dyn Read + Send>,
    /// The queue the writer thread drains.
    queue: Arc<WriterQueue>,
}

impl Read for Duplex {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.reader.read(buf)
    }
}

impl Write for Duplex {
    /// Queues the whole slice as one unit, so two frames never interleave. Forced: the answers of the reader (a
    /// pong, a close echo, the upgrade request) are small and bounded by what the peer sent.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.queue
            .push(buf.to_vec(), true)
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A byte sink the send-only context writes its encoded frames into. It never reads.
struct Sink(Vec<u8>);

impl Read for Sink {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// What the two threads and every sender of one link share.
struct LinkShared {
    /// The encoded frames for the writer thread.
    queue: Arc<WriterQueue>,
    /// Encodes the frames this side sends (client role, send only).
    sender: Mutex<WebSocketContext>,
    /// Shuts the transport down, which wakes a blocked read.
    closer: Arc<dyn Closer>,
    /// Set once the link is closed from this side or failed.
    ended: AtomicBool,
    /// How long `close` waits for each thread.
    join_wait: Duration,
}

impl LinkShared {
    /// Ends the link: no more sends, the transport shut down. Safe to call more than once.
    fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
        self.queue.close();
        self.closer.close();
    }
}

/// The receiving half of a link, owned by the reader thread.
pub(crate) struct WsReader {
    /// The socket in the client role, reading from the transport.
    socket: WebSocket<Duplex>,
    /// The state shared with the senders, to end the link when the reader fails.
    shared: Arc<LinkShared>,
}

impl WsReader {
    /// Waits for the next text or binary message.
    ///
    /// Pings are answered and pongs are dropped inside. A close frame ends the read with [`LinkEnd::Closed`] after
    /// its echo was queued.
    ///
    /// # Returns
    /// The message, or why the link ended. After an end the reader must not be used again.
    // TEST:rex_wire[responses_find_their_calls_and_events_their_streams, a_ping_is_answered, a_close_frame_ends_the_connection_and_the_calls_waiting, a_hangup_is_a_lost_connection_and_ends_event_streams]
    pub(crate) fn read(&mut self) -> Result<Incoming, LinkEnd> {
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) => return Ok(Incoming::Text(text.as_str().to_owned())),
                Ok(Message::Binary(bytes)) => return Ok(Incoming::Binary(bytes.to_vec())),
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
                Ok(Message::Close(frame)) => {
                    // Queue the echo of the close, then report it.
                    let _ = self.socket.flush();
                    let (code, reason) = match frame {
                        Some(frame) => (u16::from(frame.code), frame.reason.as_str().to_owned()),
                        None => (1005, String::new()),
                    };
                    return Err(LinkEnd::Closed {
                        code,
                        reason: reason.chars().take(200).collect(),
                    });
                }
                Err(error) => return Err(self.fail(error)),
            }
        }
    }

    /// Turns a socket error into the end of the link.
    ///
    /// # Parameters
    /// - `error`: what the socket said.
    fn fail(&self, error: WsError) -> LinkEnd {
        // A local close reaches the reader as a broken line; it is not a protocol fault.
        let local = self.shared.ended.load(Ordering::SeqCst);
        let end = match error {
            WsError::ConnectionClosed | WsError::AlreadyClosed => {
                LinkEnd::Lost("the connection closed".into())
            }
            // The peer's socket ended without a close frame: the line broke, the peer did not misbehave.
            WsError::Protocol(ProtocolError::ResetWithoutClosingHandshake) => {
                LinkEnd::Lost("the connection ended without a close frame".into())
            }
            WsError::Io(e) => LinkEnd::Lost(format!("the connection broke: {}", e.kind())),
            WsError::Capacity(CapacityError::MessageTooLong { .. }) => LinkEnd::TooBig,
            WsError::Utf8(_) => LinkEnd::Protocol("a text message was not valid UTF-8".into()),
            other => LinkEnd::Protocol(other.to_string().chars().take(200).collect()),
        };
        if !local {
            self.shared.end();
        }
        end
    }
}

/// One open link: the sending half and the lifecycle. Cheap to share by reference; dropping it closes it.
pub(crate) struct Link {
    /// What the threads and senders share.
    shared: Arc<LinkShared>,
    /// The two threads, taken by `close`.
    threads: Mutex<Option<(JoinHandle<()>, JoinHandle<()>)>>,
}

/// What the reader thread reports to the opener.
type Opened = Result<(), Error>;

impl Link {
    /// Opens a link: connects the transport, upgrades to WebSocket and starts the reader loop.
    ///
    /// The upgrade and every later read run on the reader thread, so a peer that never answers can be cut off from
    /// outside (the transport is shut down when the wait ends).
    ///
    /// # Parameters
    /// - `transport`: the byte stream to the peer.
    /// - `config`: the request, the limits and the cancel token.
    /// - `body`: the reader loop. It runs on the reader thread once the upgrade succeeded and gets the receiving
    ///   half; it returns when the link ends.
    ///
    /// # Errors
    /// `Transport` when the transport cannot be opened or the upgrade is refused (with `AuthFailed` for a 401 or
    /// 403 answer), `Timeout` and `Cancelled` while waiting, `Closed` when the line ended during the upgrade.
    // TEST:rex_wire[the_upgrade_needs_the_subprotocol, a_silent_peer_times_out, an_upgrade_can_be_cancelled, a_peer_that_closes_during_the_upgrade_is_closed_not_protocol]
    pub(crate) fn connect<F>(
        transport: Box<dyn Transport>,
        config: LinkConfig,
        body: F,
    ) -> Result<(Link, Option<Diagnostics>), Error>
    where
        F: FnOnce(WsReader) + Send + 'static,
    {
        let TransportParts {
            reader,
            writer,
            closer,
            diagnostics,
        } = transport.open().map_err(|e| open_error(&e))?;
        let queue = Arc::new(WriterQueue::new(config.queue_bytes));
        let sender = WebSocketContext::new(Role::Client, Some(socket_config(config.max_message)));
        let shared = Arc::new(LinkShared {
            queue: queue.clone(),
            sender: Mutex::new(sender),
            closer,
            ended: AtomicBool::new(false),
            join_wait: config.join_wait,
        });
        let request = match build_request(&config) {
            Ok(request) => request,
            Err(error) => {
                shared.end();
                return Err(error);
            }
        };
        let (opened_tx, opened_rx) = mpsc::channel::<Opened>();
        let started = (|| -> io::Result<(JoinHandle<()>, JoinHandle<()>)> {
            let for_writer = shared.clone();
            let writer_thread = std::thread::Builder::new()
                .name(format!("{}-writer", config.thread_name))
                .spawn(move || writer_main(for_writer, writer))?;
            let for_reader = shared.clone();
            let max_message = config.max_message;
            let reader_thread = std::thread::Builder::new()
                .name(format!("{}-reader", config.thread_name))
                .spawn(move || {
                    reader_main(for_reader, reader, request, max_message, opened_tx, body)
                });
            match reader_thread {
                Ok(reader_thread) => Ok((reader_thread, writer_thread)),
                Err(e) => {
                    shared.end();
                    let _ = join_bounded(writer_thread, config.join_wait);
                    Err(e)
                }
            }
        })();
        let threads = match started {
            Ok(threads) => threads,
            Err(e) => {
                shared.end();
                return Err(open_error(&e));
            }
        };
        let link = Link {
            shared: shared.clone(),
            threads: Mutex::new(Some(threads)),
        };
        let deadline = Instant::now() + config.handshake_timeout;
        let outcome = loop {
            if config
                .cancel
                .as_ref()
                .is_some_and(CancelToken::is_cancelled)
            {
                break Err(Error::new(
                    ErrorKind::Cancelled,
                    "the connection attempt was cancelled",
                ));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Err(Error::new(
                    ErrorKind::Timeout,
                    "the peer did not answer the WebSocket upgrade in time",
                ));
            }
            match opened_rx.recv_timeout(left.min(SLICE)) {
                Ok(result) => break result,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    break Err(Error::new(
                        ErrorKind::Closed,
                        "the connection ended during the WebSocket upgrade",
                    ));
                }
            }
        };
        match outcome {
            Ok(()) => Ok((link, diagnostics)),
            Err(mut error) => {
                // Shut the transport first, so the diagnostics of a child end and the reader wakes.
                link.close();
                if let Some(text) = diagnostics
                    .map(|d| d.text(Duration::from_millis(300)))
                    .filter(|t| !t.trim().is_empty())
                    && error.kind == ErrorKind::Closed
                {
                    error = Error::new(ErrorKind::Transport, text.trim().to_owned());
                }
                Err(error)
            }
        }
    }

    /// Queues one text message.
    ///
    /// # Parameters
    /// - `text`: the message.
    ///
    /// # Errors
    /// [`SendError::Full`] when the queue cannot take it (nothing was queued), [`SendError::Closed`] when the link
    /// ended.
    // TEST:rex_wire[responses_find_their_calls_and_events_their_streams, a_full_queue_refuses_a_message_whole]
    pub(crate) fn send_text(&self, text: &str) -> Result<(), SendError> {
        self.send(Message::text(text), false)
    }

    /// Queues one binary message (possibly empty: Rex's data streams end a transfer with an empty message).
    ///
    /// # Parameters
    /// - `bytes`: the message.
    ///
    /// # Errors
    /// As [`Link::send_text`].
    // The data handshake (`src/rex/attachment.rs`) sends the first binary message; `tests/rex_data.rs` runs it.
    pub(crate) fn send_binary(&self, bytes: &[u8]) -> Result<(), SendError> {
        self.send(Message::binary(bytes.to_vec()), false)
    }

    /// Queues a close frame with a status code, best effort and even when the queue is full.
    ///
    /// # Parameters
    /// - `code`: the status code (1000 ends a Rex data stream for good; any other leaves it waiting).
    pub(crate) fn send_close(&self, code: u16) {
        let frame = CloseFrame {
            code: CloseCode::from(code),
            reason: "".into(),
        };
        let _ = self.send(Message::Close(Some(frame)), true);
    }

    /// Encodes a message and queues it.
    ///
    /// # Parameters
    /// - `message`: the message.
    /// - `force`: queue it even when the queue is full.
    fn send(&self, message: Message, force: bool) -> Result<(), SendError> {
        if self.shared.ended.load(Ordering::SeqCst) {
            return Err(SendError::Closed);
        }
        let mut sink = Sink(Vec::new());
        {
            let mut sender = self.shared.sender.lock().unwrap_or_else(|e| e.into_inner());
            sender
                .write(&mut sink, message)
                .and_then(|()| sender.flush(&mut sink))
                .map_err(|_| SendError::Unencodable)?;
        }
        match self.shared.queue.push(sink.0, force) {
            Ok(()) => Ok(()),
            Err(PushError::Full) => Err(SendError::Full),
            Err(PushError::Closed) => Err(SendError::Closed),
        }
    }

    /// Closes the link at once: queued messages are dropped, the transport is shut down and the threads are joined
    /// with a bounded wait.
    ///
    /// # Returns
    /// Whether both threads ended in time. A thread that did not ends by itself once its blocking call returns.
    pub(crate) fn close(&self) -> bool {
        self.shared.end();
        let threads = self
            .threads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        match threads {
            Some((reader, writer)) => {
                let wait = self.shared.join_wait;
                let reader_ok = join_bounded(reader, wait);
                let writer_ok = join_bounded(writer, wait);
                reader_ok && writer_ok
            }
            None => true,
        }
    }

    /// Sends a close frame with status 1000, waits briefly for it to leave, then closes. A Rex data stream ends for
    /// good only when the client closes this way.
    ///
    /// # Returns
    /// As [`Link::close`].
    // TEST:rex_data[detach_closes_the_stream_with_1000]
    pub(crate) fn close_gracefully(&self) -> bool {
        self.send_close(1000);
        let deadline = Instant::now() + FLUSH_WAIT;
        while !self.shared.queue.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        self.close()
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.close();
    }
}

/// The socket configuration of a link: no larger message than the limit, and frames up to the same size.
///
/// # Parameters
/// - `max_message`: the largest message.
fn socket_config(max_message: usize) -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(max_message))
        .max_frame_size(Some(max_message))
}

/// Builds the upgrade request.
///
/// # Parameters
/// - `config`: the link configuration.
fn build_request(config: &LinkConfig) -> Result<tungstenite::handshake::client::Request, Error> {
    let mut request = format!("ws://{}{}", config.host, config.path)
        .into_client_request()
        .map_err(|e| {
            Error::new(
                ErrorKind::Protocol,
                format!("the upgrade request is invalid: {e}"),
            )
        })?;
    request.headers_mut().insert(
        "Sec-WebSocket-Protocol",
        HeaderValue::from_static(config.subprotocol),
    );
    Ok(request)
}

/// Turns a failed upgrade into the error a caller sees.
///
/// # Parameters
/// - `error`: what the handshake said.
fn upgrade_error(error: HandshakeError<tungstenite::ClientHandshake<Duplex>>) -> Error {
    match error {
        HandshakeError::Failure(WsError::Http(response)) => {
            let status = response.status().as_u16();
            let mut out = Error::new(
                ErrorKind::Transport,
                format!("the server refused the WebSocket upgrade (HTTP {status})"),
            );
            if status == 401 || status == 403 {
                out.action = Some(ActionRequired::AuthFailed);
            }
            out.backend_code = Some(i64::from(status));
            out
        }
        HandshakeError::Failure(WsError::Io(e)) => Error::new(
            ErrorKind::Closed,
            format!("the line ended during the WebSocket upgrade: {}", e.kind()),
        ),
        // The peer closed the line before it answered the upgrade (a server that is going away, a relay or a tunnel
        // that cut the connection, a reset in the middle of the handshake). That is the same as an I/O end of the
        // line: it says nothing wrong about the protocol, and a resume that dials again must keep trying.
        HandshakeError::Failure(WsError::Protocol(ProtocolError::HandshakeIncomplete)) => {
            Error::new(
                ErrorKind::Closed,
                "the line ended during the WebSocket upgrade: the peer closed it before it answered",
            )
        }
        HandshakeError::Failure(other) => Error::new(
            ErrorKind::Protocol,
            format!("the WebSocket upgrade failed: {other}"),
        ),
        HandshakeError::Interrupted(_) => {
            Error::new(ErrorKind::Protocol, "the WebSocket upgrade did not finish")
        }
    }
}

/// The reader thread: upgrade, report, then the caller's loop.
///
/// # Parameters
/// - `shared`: the link's shared state.
/// - `reader`: the transport's read side.
/// - `request`: the upgrade request.
/// - `max_message`: the largest accepted message.
/// - `opened`: where the result of the upgrade goes.
/// - `body`: the caller's loop.
fn reader_main<F>(
    shared: Arc<LinkShared>,
    reader: Box<dyn Read + Send>,
    request: tungstenite::handshake::client::Request,
    max_message: usize,
    opened: mpsc::Sender<Opened>,
    body: F,
) where
    F: FnOnce(WsReader),
{
    let duplex = Duplex {
        reader,
        queue: shared.queue.clone(),
    };
    match client_with_config(request, duplex, Some(socket_config(max_message))) {
        Ok((socket, _response)) => {
            if opened.send(Ok(())).is_err() {
                // The opener gave up (timeout or cancel) and already closed the link.
                return;
            }
            body(WsReader {
                socket,
                shared: shared.clone(),
            });
            // Whatever ended the loop, nothing more can be sent.
            shared.end();
        }
        Err(error) => {
            let _ = opened.send(Err(upgrade_error(error)));
            shared.end();
        }
    }
}

/// The writer thread: encoded frames from the queue to the transport, until the queue closes or a write fails.
///
/// # Parameters
/// - `shared`: the link's shared state.
/// - `writer`: the transport's write side.
fn writer_main(shared: Arc<LinkShared>, mut writer: Box<dyn Write + Send>) {
    while let Some(frame) = shared.queue.pop() {
        if writer
            .write_all(&frame)
            .and_then(|()| writer.flush())
            .is_err()
        {
            shared.end();
            return;
        }
    }
}

/// Describes a transport that could not be opened.
///
/// # Parameters
/// - `error`: the I/O error.
fn open_error(error: &io::Error) -> Error {
    let mut out = Error::new(
        ErrorKind::Transport,
        format!("cannot open the connection: {}", error.kind()),
    );
    if error.kind() == io::ErrorKind::NotFound || error.kind() == io::ErrorKind::ConnectionRefused {
        out.action = Some(ActionRequired::Unreachable);
    }
    out
}

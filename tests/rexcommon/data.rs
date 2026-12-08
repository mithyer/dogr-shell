//! A fake Rex that also serves data connections, for the tests of terminal attachments.
//!
//! The first dial of the connection's dialer is the control connection (served by [`FakeRex`]); every later dial is a
//! data connection and takes the next scripted [`DataConn`]. A dial with no script left is refused, which is what a
//! server that went away looks like. The data side speaks real WebSocket through `tungstenite`'s server side and
//! records what the client sent, so the library is checked against an independent peer.
//!
//! Nothing here starts a real Rex, and every id, token and byte is made up.

use std::collections::VecDeque;
use std::io;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dogr_shell::rex::{Dialer, OpenOptions, RexConnection};
use dogr_shell::transport::{Transport, UnixTransport};
use dogr_shell::{Limits, StreamItem};
use serde_json::{Value, json};
use tungstenite::error::Error as WsError;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::{HeaderValue, StatusCode};
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::{Message, accept_hdr};

use super::{Answer, Behavior, FakeRex};

/// The 16 bytes of the ticket the fake hands out.
pub const TICKET_BYTES: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];

/// The session and block every test attaches to.
pub const SESSION: &str = "session:test";
/// The block every test attaches to.
pub const BLOCK: &str = "block:test";

/// Encodes bytes as base64url without padding, the way the server writes a ticket.
///
/// # Parameters
/// - `bytes`: the bytes.
pub fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let mut n = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            n |= u32::from(*b) << (16 - 8 * i);
        }
        for i in 0..=chunk.len() {
            out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// What the data side answers to the first message.
#[derive(Clone)]
pub enum DataReply {
    /// A WELCOME.
    Welcome {
        /// The reconnect token.
        token: [u8; 16],
        /// How long the stream is kept for a resume.
        keep_ms: u32,
        /// The channel nonce.
        nonce: u64,
    },
    /// A REJECT with this reason, then a close with status 1008.
    Reject(u8),
    /// Nothing at all.
    Silent,
}

/// One thing the data side does after its reply.
#[derive(Clone)]
pub enum DataStep {
    /// Send a binary message.
    Send(Vec<u8>),
    /// Send a text message (a protocol violation on a data stream).
    Text(String),
    /// Wait until the test sets the flag.
    Gate(Arc<AtomicBool>),
    /// Send a close frame with this status and reason.
    Close(u16, &'static str),
    /// Drop the socket without a close frame.
    Hangup,
}

/// The script of one data connection.
#[derive(Clone)]
pub struct DataConn {
    /// The answer to the first message.
    pub reply: DataReply,
    /// What follows.
    pub steps: Vec<DataStep>,
}

impl DataConn {
    /// A connection that welcomes the client with a keep time of a minute.
    ///
    /// # Parameters
    /// - `nonce`: the channel nonce.
    /// - `token_byte`: fills the reconnect token, so a test can tell the tokens of two WELCOMEs apart.
    /// - `steps`: what follows the WELCOME.
    pub fn welcome(nonce: u64, token_byte: u8, steps: Vec<DataStep>) -> DataConn {
        DataConn {
            reply: DataReply::Welcome {
                token: [token_byte; 16],
                keep_ms: 60_000,
                nonce,
            },
            steps,
        }
    }
}

/// What the data side saw of one connection.
#[derive(Clone, Default)]
pub struct DataRecord {
    /// The first message the client sent (HELLO or RESUME).
    pub first: Vec<u8>,
    /// The status of the close frame the client sent, once it did.
    pub client_close: Option<u16>,
    /// Messages the client sent after the first one (there must be none).
    pub extra: usize,
}

/// The data side: scripts in, records out.
pub struct DataSide {
    /// The scripts of the connections still to come.
    scripts: Mutex<VecDeque<DataConn>>,
    /// One record per data dial, in order.
    pub records: Mutex<Vec<DataRecord>>,
    /// How many scripted messages were sent in all (a `Send` step that went out counts).
    pub sent: AtomicUsize,
    /// Ends every loop of the data side.
    stop: AtomicBool,
    /// The threads.
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl DataSide {
    /// Serves one more data dial.
    fn dial(self: &Arc<DataSide>) -> io::Result<Box<dyn Transport>> {
        let Some(script) = self.scripts.lock().unwrap().pop_front() else {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "no data connection is scripted",
            ));
        };
        let (client, server) = UnixStream::pair()?;
        let index = {
            let mut records = self.records.lock().unwrap();
            records.push(DataRecord::default());
            records.len() - 1
        };
        let side = self.clone();
        let handle = std::thread::spawn(move || serve_data(server, script, side, index));
        self.threads.lock().unwrap().push(handle);
        Ok(Box::new(UnixTransport::from_stream(client)))
    }

    /// The record of data dial `index`.
    ///
    /// # Parameters
    /// - `index`: the dial, counted from 0.
    pub fn record(&self, index: usize) -> DataRecord {
        self.records.lock().unwrap()[index].clone()
    }
}

/// A fake Rex with a control side and a data side.
pub struct FakeServer {
    /// The control side: its requests are the calls the library made.
    pub control: FakeRex,
    /// The data side.
    pub data: Arc<DataSide>,
    /// Give it to `RexConnection::open`.
    pub dialer: Arc<dyn Dialer>,
}

/// The standard control answers of a server that knows the block: `session.attach` and `data.connect` work.
///
/// # Parameters
/// - `method`: the request's method.
pub fn block_answer(method: &str) -> Answer {
    match method {
        "session.attach" => Answer::Ok(json!({"client_id": "client:test", "view": {}})),
        "data.connect" => {
            Answer::Ok(json!({"ticket": base64url(&TICKET_BYTES), "expires_in_ms": 60000}))
        }
        _ => Answer::Ok(json!({})),
    }
}

impl FakeServer {
    /// Starts a server and opens a connection to it.
    ///
    /// # Parameters
    /// - `scripts`: the data connections, in the order the client will dial them.
    /// - `limits`: the connection's limits.
    /// - `answer`: the control side's answers; the method and payload go in, and `None` falls back to
    ///   [`block_answer`].
    pub fn open<A>(
        scripts: Vec<DataConn>,
        limits: Limits,
        mut answer: A,
    ) -> (RexConnection, FakeServer)
    where
        A: FnMut(&str, &Value) -> Option<Answer> + Send + 'static,
    {
        let control = FakeRex::start(Behavior::default(), move |m: &str, p: &Value| match m {
            "server.version" | "server.status" => super::std_answer(m, p),
            _ => answer(m, p).unwrap_or_else(|| block_answer(m)),
        });
        let data = Arc::new(DataSide {
            scripts: Mutex::new(scripts.into()),
            records: Mutex::new(Vec::new()),
            sent: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            threads: Mutex::new(Vec::new()),
        });
        let control_dialer = control.dialer.clone();
        let for_dialer = data.clone();
        let dials = AtomicUsize::new(0);
        let dialer: Arc<dyn Dialer> = Arc::new(move || -> io::Result<Box<dyn Transport>> {
            // The first dial is the control connection, every later one is a data connection.
            if dials.fetch_add(1, Ordering::SeqCst) == 0 {
                return control_dialer.dial();
            }
            for_dialer.dial()
        });
        let connection = RexConnection::open(
            dialer.clone(),
            OpenOptions {
                limits,
                ..OpenOptions::default()
            },
        )
        .expect("open");
        (
            connection,
            FakeServer {
                control,
                data,
                dialer,
            },
        )
    }

    /// The requests of one method that the control side received, with their payloads.
    ///
    /// # Parameters
    /// - `method`: the method.
    pub fn requests_of(&self, method: &str) -> Vec<Value> {
        self.control
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| p.clone())
            .collect()
    }

    /// Waits until a condition holds or five seconds are up.
    ///
    /// # Parameters
    /// - `what`: the condition's name, for the failure message.
    /// - `condition`: the condition.
    pub fn wait_for(&self, what: &str, condition: impl FnMut() -> bool) {
        self.control.wait_for(what, condition);
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.data.stop.store(true, Ordering::SeqCst);
        let handles: Vec<_> = self.data.threads.lock().unwrap().drain(..).collect();
        for handle in handles {
            let _ = handle.join();
        }
    }
}

/// Whether a read error only means that nothing came within the poll interval.
fn is_idle(error: &WsError) -> bool {
    matches!(error, WsError::Io(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut))
}

/// The data side's loop for one connection.
///
/// # Parameters
/// - `stream`: the server's end of the socket pair.
/// - `script`: what to do.
/// - `side`: the shared records.
/// - `index`: this connection's record.
fn serve_data(stream: UnixStream, script: DataConn, side: Arc<DataSide>, index: usize) {
    let callback = |request: &Request, mut response: Response| -> Result<Response, ErrorResponse> {
        let offered = request
            .headers()
            .get("Sec-WebSocket-Protocol")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        if request.uri().path() != "/api/data"
            || !offered
                .split(',')
                .any(|p| p.trim() == "rex.data.terminal.v1")
        {
            let mut refusal = ErrorResponse::new(Some("not a data request".to_owned()));
            *refusal.status_mut() = StatusCode::BAD_REQUEST;
            return Err(refusal);
        }
        response.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static("rex.data.terminal.v1"),
        );
        Ok(response)
    };
    let Ok(mut socket) = accept_hdr(stream.try_clone().expect("clone"), callback) else {
        return;
    };
    stream
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    // The first message: the client's HELLO or RESUME.
    let first = loop {
        if side.stop.load(Ordering::SeqCst) {
            return;
        }
        match socket.read() {
            Ok(Message::Binary(bytes)) => break bytes.to_vec(),
            Ok(_) => {}
            Err(e) if is_idle(&e) => {}
            Err(_) => return,
        }
    };
    side.records.lock().unwrap()[index].first = first;
    match script.reply {
        DataReply::Welcome {
            token,
            keep_ms,
            nonce,
        } => {
            let mut welcome = vec![0x81];
            welcome.extend_from_slice(&token);
            welcome.extend_from_slice(&[0, 0, 0]);
            welcome.extend_from_slice(&keep_ms.to_le_bytes());
            welcome.extend_from_slice(&nonce.to_le_bytes());
            if socket.send(Message::binary(welcome)).is_err() {
                return;
            }
        }
        DataReply::Reject(reason) => {
            let _ = socket.send(Message::binary(vec![0x82, reason]));
            let _ = socket.close(Some(CloseFrame {
                code: CloseCode::from(1008),
                reason: "data handshake rejected".into(),
            }));
        }
        DataReply::Silent => {}
    }
    for step in script.steps {
        match step {
            DataStep::Send(bytes) => {
                if socket.send(Message::binary(bytes)).is_err() {
                    return;
                }
                side.sent.fetch_add(1, Ordering::SeqCst);
            }
            DataStep::Text(text) => {
                if socket.send(Message::text(text)).is_err() {
                    return;
                }
            }
            DataStep::Gate(flag) => {
                while !flag.load(Ordering::SeqCst) && !side.stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            DataStep::Close(code, reason) => {
                let _ = socket.close(Some(CloseFrame {
                    code: CloseCode::from(code),
                    reason: reason.into(),
                }));
            }
            DataStep::Hangup => return,
        }
    }
    // Wait for the client: its close status is what the tests look at.
    loop {
        if side.stop.load(Ordering::SeqCst) {
            return;
        }
        match socket.read() {
            Ok(Message::Close(frame)) => {
                side.records.lock().unwrap()[index].client_close =
                    Some(frame.map_or(1005, |f| u16::from(f.code)));
                let _ = socket.flush();
                return;
            }
            Ok(Message::Binary(_) | Message::Text(_)) => {
                side.records.lock().unwrap()[index].extra += 1;
            }
            Ok(_) => {}
            Err(e) if is_idle(&e) => {}
            Err(_) => return,
        }
    }
}

/// The CRC32C of a snapshot record.
fn crc32c(head: &[u8], tail: &[u8]) -> u32 {
    let mut state = 0xFFFF_FFFFu32;
    for &byte in head.iter().chain(tail) {
        state ^= u32::from(byte);
        for _ in 0..8 {
            state = if state & 1 == 1 {
                (state >> 1) ^ 0x82F6_3B78
            } else {
                state >> 1
            };
        }
    }
    !state
}

/// One snapshot record.
fn record(tag: u16, payload: &[u8]) -> Vec<u8> {
    let mut bytes = tag.to_le_bytes().to_vec();
    bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    let crc = crc32c(&bytes, payload);
    bytes.extend_from_slice(&crc.to_le_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

/// A small whole snapshot: the header, one record, `READY` and the end record.
pub fn snapshot() -> Vec<u8> {
    let mut bytes = b"GHOSTSNP".to_vec();
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend(record(1, &[1; 20]));
    bytes.extend(record(5, &[]));
    bytes.extend(record(6, &[]));
    bytes
}

/// The first half of a snapshot: a stream that never gets to its end.
pub fn partial_snapshot() -> Vec<u8> {
    let mut bytes = b"GHOSTSNP".to_vec();
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend(record(1, &[1; 20]));
    bytes
}

/// A Rex message as the server writes it into a stream.
///
/// # Parameters
/// - `nonce`: the channel nonce.
/// - `json`: the message's JSON text.
pub fn message(nonce: u64, json: &str) -> Vec<u8> {
    let mut bytes = format!("\x1b_rex1;{nonce};").into_bytes();
    bytes.extend_from_slice(json.as_bytes());
    bytes.extend_from_slice(b"\x1b\\");
    bytes
}

/// Joins adjacent `Output` items, which the library may cut anywhere.
///
/// # Parameters
/// - `items`: what the stream gave.
pub fn joined(items: Vec<StreamItem>) -> Vec<StreamItem> {
    let mut out: Vec<StreamItem> = Vec::new();
    for item in items {
        match (out.last_mut(), item) {
            (Some(StreamItem::Output(last)), StreamItem::Output(more)) => last.extend(more),
            (_, item) => out.push(item),
        }
    }
    out
}

/// Takes items until `Ended` (inclusive) or until five seconds are up.
///
/// # Parameters
/// - `attachment`: the stream.
pub fn drain(attachment: &mut dogr_shell::Attachment) -> Vec<StreamItem> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut items = Vec::new();
    while Instant::now() < deadline {
        match attachment.recv_timeout(Duration::from_millis(100)) {
            Ok(item) => {
                let ended = matches!(item, StreamItem::Ended(_));
                items.push(item);
                if ended {
                    return items;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return items,
        }
    }
    panic!("the stream did not end in time; got {items:?}");
}

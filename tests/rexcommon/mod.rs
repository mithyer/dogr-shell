//! Helpers shared by the Rex tests: a fake Rex control server at the other end of a socket pair that speaks real
//! WebSocket (the `tungstenite` server side), so the library's client is checked against an independent peer.
//!
//! Nothing here starts a real Rex, and every id and name is made up.
#![cfg(unix)]
#![allow(dead_code)]

pub mod isolated;
pub mod live;
pub mod sshd;

use std::io;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dogr_shell::rex::{Dialer, OpenOptions, RexConnection};
use dogr_shell::transport::{Transport, UnixTransport};
use dogr_shell::{Error, Limits};
use serde_json::{Value, json};
use tungstenite::error::Error as WsError;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::{HeaderValue, StatusCode};
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::{Message, accept_hdr};

// The fake that also serves data connections (terminal attachments).
pub mod data;

/// What the fake answers to one request.
pub enum Answer {
    /// A result payload.
    Ok(Value),
    /// An error object in Rex's shape.
    Err {
        /// The HTTP-like status.
        status: u16,
        /// The code word.
        code: &'static str,
        /// The message text.
        message: &'static str,
    },
    /// No answer at all (the call must time out or be cancelled).
    Silent,
    /// Close the WebSocket with this status instead of answering.
    Close(u16),
}

/// Something the test makes the fake send on its own.
pub enum Push {
    /// An event message: `{"type":"event","seq":N,"payload":{"type":KIND,"payload":...}}`.
    Event {
        /// The event number.
        seq: u64,
        /// The event's type word.
        kind: &'static str,
        /// The event's payload.
        payload: Value,
    },
    /// A raw text message.
    Text(String),
    /// A WebSocket ping.
    Ping,
    /// A close frame with this status and reason.
    Close(u16, &'static str),
    /// Drop the socket without a close frame.
    Hangup,
}

/// How the fake behaves at the start.
#[derive(Clone)]
pub struct Behavior {
    /// The welcome message; `None` sends the standard one.
    pub welcome: Option<Value>,
    /// Refuse the upgrade with this HTTP status.
    pub refuse: Option<u16>,
    /// The subprotocol the fake echoes; `None` echoes none.
    pub subprotocol: Option<&'static str>,
    /// Accept the upgrade and then never send a welcome.
    pub silent: bool,
    /// Answer the hello with a close frame of this status instead of a welcome (a server that shares no API
    /// revision does this with 1008).
    pub close_instead: Option<u16>,
}

impl Default for Behavior {
    fn default() -> Self {
        Behavior {
            welcome: None,
            refuse: None,
            subprotocol: Some("rex.control.v1"),
            silent: false,
            close_instead: None,
        }
    }
}

/// The standard welcome of a server at API revision 31.
pub fn std_welcome() -> Value {
    json!({
        "type": "welcome", "protocol": "rex.control.v1", "api_revision": 31, "api_server_revision": 31,
        "limits": {"max_message_bytes": 1048576},
        "client": {"id": "client:00000000-0000-0000-0000-000000000001", "reconnect_token": "made-up-token"}
    })
}

/// The standard answers: the two calls `open` makes, and `{}` for anything else.
pub fn std_answer(method: &str, _payload: &Value) -> Answer {
    match method {
        "server.version" => Answer::Ok(json!({
            "rex_version": "9.9.9", "platform": "test_platform", "api_revision": 31
        })),
        "server.status" => Answer::Ok(json!({
            "instance_id": "instance-1", "host_id": "host-1", "api_revision": 31
        })),
        _ => Answer::Ok(json!({})),
    }
}

/// The fake and what the test can see of it.
pub struct FakeRex {
    /// Hands out transports to the fake; give it to `RexConnection::open`.
    pub dialer: Arc<dyn Dialer>,
    /// Every request the fake received, in order: the method and the payload.
    pub requests: Arc<Mutex<Vec<(String, Value)>>>,
    /// The hello message the client sent.
    pub hello: Arc<Mutex<Option<Value>>>,
    /// How many pongs the client sent.
    pub pongs: Arc<AtomicUsize>,
    /// The status of the close frame the client sent, once it did.
    pub client_close: Arc<Mutex<Option<u16>>>,
    /// Set when the fake's loop ended.
    pub finished: Arc<AtomicBool>,
    /// While true the fake stops reading (a peer that does not keep up), but still sends what the test pushes.
    pub pause_reading: Arc<AtomicBool>,
    /// Where the test pushes what the fake sends on its own.
    push: Sender<Push>,
    /// The fake's threads.
    threads: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl FakeRex {
    /// Starts a fake with the standard welcome and standard answers.
    pub fn standard() -> FakeRex {
        FakeRex::start(Behavior::default(), std_answer)
    }

    /// Starts a fake.
    ///
    /// # Parameters
    /// - `behavior`: how the fake starts.
    /// - `answer`: what the fake answers to each request after the hello.
    pub fn start<A>(behavior: Behavior, answer: A) -> FakeRex
    where
        A: FnMut(&str, &Value) -> Answer + Send + 'static,
    {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let hello = Arc::new(Mutex::new(None));
        let pongs = Arc::new(AtomicUsize::new(0));
        let client_close = Arc::new(Mutex::new(None));
        let finished = Arc::new(AtomicBool::new(false));
        let pause_reading = Arc::new(AtomicBool::new(false));
        let threads = Arc::new(Mutex::new(Vec::new()));
        let (push_tx, push_rx) = mpsc::channel();
        // The fake serves one connection; the closure takes its parts out on the first dial.
        let parts = Mutex::new(Some((answer, push_rx)));
        let (r, h, p, c, f, t, z) = (
            requests.clone(),
            hello.clone(),
            pongs.clone(),
            client_close.clone(),
            finished.clone(),
            threads.clone(),
            pause_reading.clone(),
        );
        let dialer = move || -> io::Result<Box<dyn Transport>> {
            let Some((answer, push_rx)) = parts.lock().unwrap().take() else {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "the fake serves one connection",
                ));
            };
            let (client, server) = UnixStream::pair()?;
            let (behavior, r, h, p, c, f, z) = (
                behavior.clone(),
                r.clone(),
                h.clone(),
                p.clone(),
                c.clone(),
                f.clone(),
                z.clone(),
            );
            let handle = std::thread::spawn(move || {
                serve(server, behavior, answer, push_rx, r, h, p, c, z);
                f.store(true, Ordering::SeqCst);
            });
            t.lock().unwrap().push(handle);
            Ok(Box::new(UnixTransport::from_stream(client)))
        };
        FakeRex {
            dialer: Arc::new(dialer),
            requests,
            hello,
            pongs,
            client_close,
            finished,
            pause_reading,
            push: push_tx,
            threads,
        }
    }

    /// Makes the fake send something on its own.
    ///
    /// # Parameters
    /// - `push`: what to send.
    pub fn push(&self, push: Push) {
        let _ = self.push.send(push);
    }

    /// The methods the fake received so far.
    pub fn methods(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|(m, _)| m.clone())
            .collect()
    }

    /// Waits until a condition holds or the time is up.
    ///
    /// # Parameters
    /// - `what`: the condition's name, for the failure message.
    /// - `condition`: the condition.
    pub fn wait_for(&self, what: &str, mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for FakeRex {
    fn drop(&mut self) {
        let handles: Vec<_> = self.threads.lock().unwrap().drain(..).collect();
        // The fake's loop ends when its socket closes or the push channel is gone.
        let _ = self.push.send(Push::Hangup);
        for handle in handles {
            let _ = handle.join();
        }
    }
}

/// Opens a connection to a standard fake.
pub fn open_standard() -> (RexConnection, FakeRex) {
    let fake = FakeRex::standard();
    let connection =
        RexConnection::open(fake.dialer.clone(), OpenOptions::default()).expect("open");
    (connection, fake)
}

/// Opens a connection to a fake with these answers and limits.
///
/// # Parameters
/// - `answer`: the fake's answers.
/// - `limits`: the connection's limits.
pub fn open_with<A>(mut answer: A, limits: Limits) -> (RexConnection, FakeRex)
where
    A: FnMut(&str, &Value) -> Answer + Send + 'static,
{
    let fake = FakeRex::start(Behavior::default(), move |m: &str, p: &Value| match m {
        "server.version" | "server.status" => std_answer(m, p),
        _ => (answer)(m, p),
    });
    let options = OpenOptions {
        limits,
        ..OpenOptions::default()
    };
    let connection = RexConnection::open(fake.dialer.clone(), options).expect("open");
    (connection, fake)
}

/// Opens against a fake with this behavior and returns what `open` returned.
///
/// # Parameters
/// - `behavior`: how the fake starts.
/// - `options`: the open options.
pub fn try_open(
    behavior: Behavior,
    options: OpenOptions,
) -> (Result<RexConnection, Error>, FakeRex) {
    let fake = FakeRex::start(behavior, std_answer);
    let result = RexConnection::open(fake.dialer.clone(), options);
    (result, fake)
}

/// The fake's loop: upgrade, hello, then answer requests and send what the test pushes.
#[allow(clippy::too_many_arguments)]
fn serve<A>(
    stream: UnixStream,
    behavior: Behavior,
    mut answer: A,
    push_rx: Receiver<Push>,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
    hello: Arc<Mutex<Option<Value>>>,
    pongs: Arc<AtomicUsize>,
    client_close: Arc<Mutex<Option<u16>>>,
    pause_reading: Arc<AtomicBool>,
) where
    A: FnMut(&str, &Value) -> Answer,
{
    let echo = behavior.subprotocol;
    let refuse = behavior.refuse;
    let callback =
        move |request: &Request, mut response: Response| -> Result<Response, ErrorResponse> {
            if let Some(status) = refuse {
                let mut refusal = ErrorResponse::new(Some("refused".to_owned()));
                *refusal.status_mut() = StatusCode::from_u16(status).unwrap();
                return Err(refusal);
            }
            // The client must offer the subprotocol the fake echoes.
            if let Some(protocol) = echo {
                let offered = request
                    .headers()
                    .get("Sec-WebSocket-Protocol")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default();
                if !offered.split(',').any(|p| p.trim() == protocol) {
                    let mut refusal = ErrorResponse::new(Some("subprotocol missing".to_owned()));
                    *refusal.status_mut() = StatusCode::BAD_REQUEST;
                    return Err(refusal);
                }
                response
                    .headers_mut()
                    .insert("Sec-WebSocket-Protocol", HeaderValue::from_static(protocol));
            }
            Ok(response)
        };
    let Ok(mut socket) = accept_hdr(stream.try_clone().expect("clone"), callback) else {
        return;
    };
    // After the upgrade, poll: a read returns every 20 ms so pushes are sent promptly (a timed-out read keeps the
    // partly read frame).
    stream
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    let mut seq = 0u64;
    let mut welcomed = false;
    loop {
        while let Ok(push) = push_rx.try_recv() {
            let sent = match push {
                Push::Event {
                    seq: n,
                    kind,
                    payload,
                } => {
                    seq = n;
                    let body = json!({"type": "event", "seq": n, "payload": {"type": kind, "payload": payload}});
                    socket.send(Message::text(body.to_string()))
                }
                Push::Text(text) => socket.send(Message::text(text)),
                Push::Ping => socket.send(Message::Ping(vec![1, 2, 3].into())),
                Push::Close(code, reason) => socket.close(Some(CloseFrame {
                    code: CloseCode::from(code),
                    reason: reason.into(),
                })),
                Push::Hangup => return,
            };
            if sent.is_err() {
                return;
            }
        }
        if pause_reading.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                let message: Value =
                    serde_json::from_str(text.as_str()).expect("the client sends JSON");
                if !welcomed {
                    welcomed = true;
                    *hello.lock().unwrap() = Some(message);
                    if behavior.silent {
                        continue;
                    }
                    if let Some(code) = behavior.close_instead {
                        let _ = socket.close(Some(CloseFrame {
                            code: CloseCode::from(code),
                            reason: "no common API revision".into(),
                        }));
                        continue;
                    }
                    let welcome = behavior.welcome.clone().unwrap_or_else(std_welcome);
                    if socket.send(Message::text(welcome.to_string())).is_err() {
                        return;
                    }
                    continue;
                }
                let id = message["id"].as_str().expect("a request id").to_owned();
                let method = message["method"].as_str().expect("a method").to_owned();
                let payload = message["payload"].clone();
                requests
                    .lock()
                    .unwrap()
                    .push((method.clone(), payload.clone()));
                let body = match answer(&method, &payload) {
                    Answer::Ok(result) => {
                        json!({"type": "response", "id": id, "seq": seq, "payload": result})
                    }
                    Answer::Err {
                        status,
                        code,
                        message,
                    } => json!({
                        "type": "response", "id": id, "seq": seq,
                        "error": {"code": code, "message": message, "status": status}
                    }),
                    Answer::Silent => continue,
                    Answer::Close(code) => {
                        let _ = socket.close(Some(CloseFrame {
                            code: CloseCode::from(code),
                            reason: "closed by the fake".into(),
                        }));
                        continue;
                    }
                };
                if socket.send(Message::text(body.to_string())).is_err() {
                    return;
                }
            }
            Ok(Message::Pong(_)) => {
                pongs.fetch_add(1, Ordering::SeqCst);
            }
            Ok(Message::Close(frame)) => {
                *client_close.lock().unwrap() = Some(frame.map_or(1005, |f| u16::from(f.code)));
                // Let the library's close echo finish, then end.
                let _ = socket.flush();
                return;
            }
            Ok(_) => {}
            Err(WsError::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return,
        }
    }
}

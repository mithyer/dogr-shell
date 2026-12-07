//! The wire layer of the herdr-core adapter against a fake core (design sections 3, 6 and 7, decision D12).
//!
//! The fake core is a thread at the other end of a socket pair that speaks the real framing. Nothing here starts a
//! real herdr-core, and every name and id is made up.
#![cfg(unix)]

use std::io::{self, BufReader, Cursor, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dogr_shell::herdr::errors::rpc_error;
use dogr_shell::herdr::frame::{self, Frame, FrameError, kind};
use dogr_shell::herdr::{
    AckMode, ChannelConfig, ChannelEnd, ChannelItem, CloseReason, Connection, ConnectionState,
    OpenOptions,
};
use dogr_shell::transport::{
    ChildTransport, Closer, CommandSpec, StdSpawner, Transport, TransportParts, UnixTransport,
    check_socket_path,
};
use dogr_shell::{
    ActionRequired, CallOptions, CancelToken, Capability, CapabilityScope, ErrorKind, LimitKind,
    Limits,
};
use serde_json::{Value, json};

/// A hello result like the one a current core sends.
fn std_hello() -> Value {
    json!({
        "framed": true, "generation": 1, "version": "9.9.9",
        "core": {"id": "core-1", "name": "fake"},
        "methods": ["hello", "terminal.run", "terminal.list", "terminal.attach", "terminal.put_begin", "doc.get",
                    "doc.set", "events.subscribe", "machine.add", "machine.exec"],
        "features": ["automatic_input", "resize_notifications"]
    })
}

/// The hello reply line a core writes in plain mode.
fn hello_line(result: Value) -> Vec<u8> {
    format!("{}\n", json!({"jsonrpc": "2.0", "id": 0, "result": result})).into_bytes()
}

/// The other end of a connection: reads and writes real frames.
struct FakeCore {
    /// What the library wrote.
    reader: BufReader<UnixStream>,
    /// Where the fake core writes.
    writer: UnixStream,
}

impl FakeCore {
    /// Reads the hello line and answers it like a current core.
    fn handshake(&mut self) {
        let line = frame::read_line(&mut self.reader, 4096)
            .unwrap()
            .expect("a hello line");
        let hello: Value = serde_json::from_slice(&line).unwrap();
        assert_eq!(hello["method"], "hello");
        assert_eq!(hello["params"]["framed"], true);
        self.writer.write_all(&hello_line(std_hello())).unwrap();
    }

    /// Reads the next frame, `None` when the connection is gone.
    fn next_frame(&mut self) -> Option<Frame> {
        frame::read_frame(&mut self.reader, 16 << 20).ok().flatten()
    }

    /// Reads the next request of channel 0.
    ///
    /// Returns the request id, the method and the parameters.
    fn request(&mut self) -> (u64, String, Value) {
        let frame = self.next_frame().expect("a request");
        assert_eq!((frame.channel, frame.kind), (0, kind::DATA));
        let message: Value = serde_json::from_slice(&frame.payload).unwrap();
        (
            message["id"].as_u64().unwrap(),
            message["method"].as_str().unwrap().to_owned(),
            message["params"].clone(),
        )
    }

    /// Writes one frame.
    fn send(&mut self, channel: u32, kind: u8, payload: &[u8]) {
        let bytes = frame::encode(channel, kind, payload, 16 << 20).unwrap();
        self.writer.write_all(&bytes).unwrap();
    }

    /// Answers a request with a result.
    fn reply(&mut self, id: u64, result: Value) {
        let body = json!({"jsonrpc": "2.0", "id": id, "result": result});
        self.send(0, kind::DATA, body.to_string().as_bytes());
    }

    /// Answers a request with an error object.
    fn reply_error(&mut self, id: u64, error: Value) {
        let body = json!({"jsonrpc": "2.0", "id": id, "error": error});
        self.send(0, kind::DATA, body.to_string().as_bytes());
    }

    /// Answers an attach request with a channel number.
    fn attach_reply(&mut self, id: u64, channel: u32) {
        self.reply(
            id,
            json!({"channel": channel, "terminal": {"id": "t1"}, "automatic_input": true}),
        );
    }

    /// Reads frames until the connection ends.
    fn drain(&mut self) {
        while self.next_frame().is_some() {}
    }
}

/// Starts a fake core running `script` and returns the transport that reaches it.
fn start(
    script: impl FnOnce(&mut FakeCore) + Send + 'static,
) -> (Box<dyn Transport>, JoinHandle<()>) {
    let (near, far) = UnixStream::pair().unwrap();
    let handle = std::thread::spawn(move || {
        let mut core = FakeCore {
            reader: BufReader::new(far.try_clone().unwrap()),
            writer: far,
        };
        script(&mut core);
    });
    (Box::new(UnixTransport::from_stream(near)), handle)
}

/// Opens a connection to a fake core with the default limits.
fn connect(script: impl FnOnce(&mut FakeCore) + Send + 'static) -> (Connection, JoinHandle<()>) {
    connect_with(Limits::default(), script)
}

/// Opens a connection to a fake core with these limits.
fn connect_with(
    limits: Limits,
    script: impl FnOnce(&mut FakeCore) + Send + 'static,
) -> (Connection, JoinHandle<()>) {
    let (transport, handle) = start(script);
    let connection = Connection::open(
        transport,
        OpenOptions {
            limits,
            cancel: None,
        },
    )
    .expect("connect");
    (connection, handle)
}

/// A transport built from scripted bytes, for the cases a real socket cannot make.
struct Scripted {
    /// What the reader returns first (the hello reply).
    reply: Vec<u8>,
    /// The reader blocks on this after `reply` until the sender is dropped, then it ends.
    gate: Receiver<()>,
    /// Where the library's writes go.
    writer: Box<dyn Write + Send>,
    /// Set when the library closes the transport (a real transport would unblock its reader here).
    closed: Arc<AtomicBool>,
}

/// The reader of a [`Scripted`] transport.
struct ScriptedReader {
    /// The scripted bytes.
    data: Cursor<Vec<u8>>,
    /// Blocks the reader once the bytes are used up.
    gate: Receiver<()>,
}

impl Read for ScriptedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.data.position() as usize) < self.data.get_ref().len() {
            return self.data.read(buf);
        }
        let _ = self.gate.recv();
        Ok(0)
    }
}

/// Records that it was closed and nothing more.
struct FlagCloser(Arc<AtomicBool>);

impl Closer for FlagCloser {
    fn close(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Transport for Scripted {
    fn open(self: Box<Self>) -> io::Result<TransportParts> {
        Ok(TransportParts {
            reader: Box::new(ScriptedReader {
                data: Cursor::new(self.reply),
                gate: self.gate,
            }),
            writer: self.writer,
            closer: Arc::new(FlagCloser(self.closed)),
            diagnostics: None,
        })
    }
}

/// Makes a scripted transport that writes into the void. Dropping the returned sender releases its reader.
fn scripted(reply: Vec<u8>) -> (Box<dyn Transport>, Sender<()>, Arc<AtomicBool>) {
    scripted_with_writer(reply, Box::new(io::sink()))
}

/// Makes a scripted transport with a chosen writer.
fn scripted_with_writer(
    reply: Vec<u8>,
    writer: Box<dyn Write + Send>,
) -> (Box<dyn Transport>, Sender<()>, Arc<AtomicBool>) {
    let (release, gate) = mpsc::channel();
    let closed = Arc::new(AtomicBool::new(false));
    let transport = Scripted {
        reply,
        gate,
        writer,
        closed: closed.clone(),
    };
    (Box::new(transport), release, closed)
}

/// Short limits for the cases that wait for something that never comes.
fn quick_limits() -> Limits {
    Limits {
        handshake_timeout: Duration::from_millis(300),
        join_wait: Duration::from_millis(100),
        ..Limits::default()
    }
}

/// A scratch folder under the system's temporary folder, removed by the caller.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dogr-shell-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// A reader that gives one byte per call, to prove that frames survive any split of the stream.
struct OneByte<R>(R);

impl<R: Read> Read for OneByte<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(1);
        self.0.read(&mut buf[..n])
    }
}

/// Frames are written and read back, and a frame over the limit is refused in both directions.
// TEST:herdr_wire[frames_round_trip_and_refuse_oversize]
#[test]
fn frames_round_trip_and_refuse_oversize() {
    let bytes = frame::encode(7, kind::DATA, b"hello", 16).unwrap();
    assert_eq!(bytes.len(), frame::HEADER + 5);
    assert_eq!(&bytes[..4], &7u32.to_le_bytes());
    let expected = Frame {
        channel: 7,
        kind: kind::DATA,
        payload: b"hello".to_vec(),
    };
    assert_eq!(
        frame::read_frame(&mut &bytes[..], 16).unwrap().unwrap(),
        expected
    );
    // Any split of the stream gives the same frame.
    assert_eq!(
        frame::read_frame(&mut OneByte(&bytes[..]), 16)
            .unwrap()
            .unwrap(),
        expected
    );
    assert!(matches!(
        frame::encode(1, 0, &[0; 17], 16),
        Err(FrameError::TooLarge { len: 17 })
    ));
    let big = frame::encode(1, 0, &[0; 17], 64).unwrap();
    assert!(matches!(
        frame::read_frame(&mut &big[..], 16),
        Err(FrameError::TooLarge { len: 17 })
    ));
    // A clean end is not an error; an end inside a frame is.
    assert!(frame::read_frame(&mut &[][..], 16).unwrap().is_none());
    assert!(matches!(
        frame::read_frame(&mut &bytes[..4], 16),
        Err(FrameError::Truncated)
    ));
    assert!(matches!(
        frame::read_frame(&mut &bytes[..bytes.len() - 1], 16),
        Err(FrameError::Truncated)
    ));
}

/// A header that promises 4 GiB is refused before anything is allocated.
// TEST:herdr_wire[limits_are_checked_before_allocating]
#[test]
fn limits_are_checked_before_allocating() {
    let mut header = vec![1, 0, 0, 0, kind::DATA];
    header.extend_from_slice(&u32::MAX.to_le_bytes());
    let result = frame::read_frame(&mut &header[..], 16 << 20);
    assert!(matches!(result, Err(FrameError::TooLarge { len }) if len == u64::from(u32::MAX)));
    // A header that promises more than the stream holds is a truncated frame, not a large allocation.
    let mut promise = vec![1, 0, 0, 0, kind::DATA];
    promise.extend_from_slice(&(8u32 << 20).to_le_bytes());
    assert!(matches!(
        frame::read_frame(&mut &promise[..], 16 << 20),
        Err(FrameError::Truncated)
    ));
}

/// The hello line is read up to its limit, without its line break, and what follows stays in the reader.
// TEST:herdr_wire[hello_line_is_read_with_a_limit]
#[test]
fn hello_line_is_read_with_a_limit() {
    let mut input = BufReader::new(&b"{\"a\":1}\r\nrest"[..]);
    assert_eq!(
        frame::read_line(&mut input, 64).unwrap().unwrap(),
        b"{\"a\":1}"
    );
    let mut left = Vec::new();
    input.read_to_end(&mut left).unwrap();
    assert_eq!(left, b"rest");
    let mut long = BufReader::new(&[b'x'; 100][..]);
    assert!(matches!(
        frame::read_line(&mut long, 64),
        Err(FrameError::TooLarge { .. })
    ));
    let mut open = BufReader::new(&b"no line break"[..]);
    assert!(matches!(
        frame::read_line(&mut open, 64),
        Err(FrameError::Truncated)
    ));
    assert!(
        frame::read_line(&mut BufReader::new(&b""[..]), 64)
            .unwrap()
            .is_none()
    );
    // A line that is exactly at the limit is accepted.
    let mut exact = BufReader::new(&b"abcd\n"[..]);
    assert_eq!(frame::read_line(&mut exact, 4).unwrap().unwrap(), b"abcd");
}

/// Core error objects become typed errors that keep the core's own words.
// TEST:herdr_wire[core_errors_map_to_typed_errors]
#[test]
fn core_errors_map_to_typed_errors() {
    let cases = [
        ("not_found", ErrorKind::NotFound, None),
        ("machine_unknown", ErrorKind::NotFound, None),
        ("conflict", ErrorKind::Conflict, None),
        (
            "name_taken",
            ErrorKind::Conflict,
            Some(ActionRequired::NameTaken),
        ),
        (
            "already_added",
            ErrorKind::Conflict,
            Some(ActionRequired::AlreadyAdded),
        ),
        (
            "hc_missing",
            ErrorKind::Unsupported,
            Some(ActionRequired::BackendMissing),
        ),
        (
            "incompatible",
            ErrorKind::Unsupported,
            Some(ActionRequired::Incompatible),
        ),
        (
            "invalid_params",
            ErrorKind::Protocol,
            Some(ActionRequired::InvalidInput),
        ),
        (
            "login_needed",
            ErrorKind::Transport,
            Some(ActionRequired::LoginNeeded),
        ),
        (
            "auth_failed",
            ErrorKind::Transport,
            Some(ActionRequired::AuthFailed),
        ),
        (
            "host_key",
            ErrorKind::Transport,
            Some(ActionRequired::HostKey),
        ),
        (
            "unreachable",
            ErrorKind::Transport,
            Some(ActionRequired::Unreachable),
        ),
        ("something_new", ErrorKind::Protocol, None),
    ];
    for (text, kind, action) in cases {
        let error = rpc_error(
            "m",
            &json!({"code": -32000, "message": "words", "data": {"kind": text}}),
        );
        assert_eq!((error.kind, error.action.clone()), (kind, action), "{text}");
        assert_eq!(error.backend_kind.as_deref(), Some(text));
        assert_eq!(error.backend_code, Some(-32000));
    }
    let hinted = rpc_error(
        "m",
        &json!({"code": -32000, "message": "no terminal t9", "data": {"kind": "not_found", "hint": "run list"}}),
    );
    assert_eq!(hinted.message, "no terminal t9 (run list)");
    // JSON-RPC's own codes, and an error with no message at all.
    assert_eq!(
        rpc_error("m", &json!({"code": -32601, "message": "x"})).kind,
        ErrorKind::Unsupported
    );
    assert_eq!(
        rpc_error("m", &json!({"code": -32602, "message": "x"})).action,
        Some(ActionRequired::InvalidInput)
    );
    assert_eq!(
        rpc_error("terminal.kill", &json!({})).message,
        "terminal.kill failed"
    );
}

/// A good hello gives the version and the capabilities, with attachment-only features kept apart.
// TEST:herdr_wire[hello_handshake_and_refusals]
#[test]
fn hello_reply_gives_info() {
    let (conn, core) = connect(|core| {
        core.handshake();
        core.drain();
    });
    assert_eq!(conn.state(), ConnectionState::Ready);
    assert_eq!(conn.hello()["core"]["id"], "core-1");
    assert!(conn.has_method("terminal.attach") && !conn.has_method("terminal.nothing"));
    assert!(conn.has_feature("automatic_input") && !conn.has_feature("nothing"));
    let info = conn.info();
    assert_eq!(info.version, "9.9.9");
    assert_eq!(info.generation, Some(1));
    assert!(info.supports(Capability::TerminalAttach) && info.supports(Capability::Documents));
    assert!(info.supports(Capability::MachineExec) && info.supports(Capability::FileTransfer));
    assert!(!info.supports(Capability::LayoutServerOwned));
    // Confirmed only for one attachment: never a property of the whole connection.
    assert!(!info.supports(Capability::AutomaticReplies));
    assert!(info.confirmed(Capability::AutomaticReplies, &CapabilityScope::Attachment));
    assert!(info.confirmed(
        Capability::ResizeNotifications,
        &CapabilityScope::Attachment
    ));
    conn.close();
    core.join().unwrap();
}

/// Every way a hello can go wrong gives a typed error, and the transport is closed.
// TEST:herdr_wire[hello_handshake_and_refusals]
#[test]
fn hello_refusals_are_typed() {
    let refused = br#"{"jsonrpc":"2.0","id":0,"error":{"code":-32000,"message":"too old","data":{"kind":"incompatible"}}}"#;
    let not_framed = hello_line(json!({"framed": false, "version": "1"}));
    let no_result = b"{\"jsonrpc\":\"2.0\",\"id\":0}\n".to_vec();
    let cases: Vec<(&str, Vec<u8>, ErrorKind)> = vec![
        (
            "refused",
            [&refused[..], b"\n"].concat(),
            ErrorKind::Unsupported,
        ),
        ("not framed", not_framed, ErrorKind::Protocol),
        ("no result", no_result, ErrorKind::Protocol),
        ("not json", b"hello there\n".to_vec(), ErrorKind::Protocol),
        ("line too long", vec![b'x'; 5000], ErrorKind::LimitExceeded),
        ("ends at once", Vec::new(), ErrorKind::Closed),
    ];
    for (name, reply, expected) in cases {
        let (transport, release, closed) = scripted(reply);
        drop(release);
        let limits = Limits {
            line_bytes: 1024,
            ..quick_limits()
        };
        let error = Connection::open(
            transport,
            OpenOptions {
                limits,
                cancel: None,
            },
        )
        .err()
        .expect(name);
        assert_eq!(error.kind, expected, "{name}: {error}");
        assert!(
            closed.load(Ordering::SeqCst),
            "{name}: the transport was not closed"
        );
    }
    let (transport, release, _) = scripted([&refused[..], b"\n"].concat());
    drop(release);
    let error = Connection::open(
        transport,
        OpenOptions {
            limits: quick_limits(),
            cancel: None,
        },
    )
    .err()
    .unwrap();
    assert_eq!(error.action, Some(ActionRequired::Incompatible));
}

/// A core that never answers ends the startup at the deadline, and a cancel ends it sooner.
// TEST:herdr_wire[hello_handshake_and_refusals]
#[test]
fn silent_core_times_out_and_startup_can_be_cancelled() {
    let (transport, release, closed) = scripted(Vec::new());
    let started = Instant::now();
    let error = Connection::open(
        transport,
        OpenOptions {
            limits: quick_limits(),
            cancel: None,
        },
    )
    .err()
    .unwrap();
    assert_eq!(error.kind, ErrorKind::Timeout);
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(closed.load(Ordering::SeqCst));
    drop(release);

    let (transport, release, _) = scripted(Vec::new());
    let token = CancelToken::new();
    let limits = Limits {
        handshake_timeout: Duration::from_secs(30),
        ..quick_limits()
    };
    let for_thread = token.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        for_thread.cancel();
    });
    let started = Instant::now();
    let error = Connection::open(
        transport,
        OpenOptions {
            limits,
            cancel: Some(token),
        },
    )
    .err()
    .unwrap();
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(3));
    canceller.join().unwrap();
    drop(release);
}

/// The core's own startup message and hint survive, whatever the child prints besides.
// TEST:herdr_wire[startup_errors_keep_the_cores_message_and_hint]
#[test]
fn startup_errors_keep_the_cores_message_and_hint() {
    let text = json!({"error": {"kind": "unavailable", "message": "the core pipe cannot be accessed", "hint": "stop it first"}});
    let spec = |stderr: &str| CommandSpec {
        program: "sh".into(),
        args: vec![
            "-c".into(),
            "printf '%s' \"$1\" >&2; exit 1".into(),
            "sh".into(),
            stderr.into(),
        ],
        env: Vec::new(),
    };
    let child = |stderr: &str| ChildTransport::new(spec(stderr), Arc::new(StdSpawner), 64 << 10);
    let error = Connection::open(Box::new(child(&text.to_string())), OpenOptions::default())
        .err()
        .unwrap();
    assert_eq!(error.kind, ErrorKind::Transport);
    assert_eq!(
        error.message,
        "the core pipe cannot be accessed\n\nstop it first"
    );
    assert_eq!(error.backend_kind.as_deref(), Some("unavailable"));
    // Any other text on the error output is not shown as the reason; the plain failure is.
    let error = Connection::open(Box::new(child("not json")), OpenOptions::default())
        .err()
        .unwrap();
    assert_eq!(error.kind, ErrorKind::Closed);
    assert!(!error.message.contains("not json"));
}

/// A program that does not exist is reported as a missing backend.
#[test]
fn missing_program_is_reported_as_backend_missing() {
    let spec = CommandSpec {
        program: "/nonexistent/dogr-shell-test-hc".into(),
        args: Vec::new(),
        env: Vec::new(),
    };
    let transport = ChildTransport::new(spec, Arc::new(StdSpawner), 1024);
    let error = Connection::open(Box::new(transport), OpenOptions::default())
        .err()
        .unwrap();
    assert_eq!(error.kind, ErrorKind::Transport);
    assert_eq!(error.action, Some(ActionRequired::BackendMissing));
    assert!(
        !error.message.contains("nonexistent"),
        "the path stays out of the message"
    );
}

/// Closing the connection kills and reaps the child process.
// TEST:herdr_wire[close_is_idempotent_and_bounded]
#[test]
fn child_process_is_killed_on_close() {
    let dir = scratch("child");
    let pid_file = dir.join("pid");
    let hello_file = dir.join("hello");
    std::fs::write(&hello_file, hello_line(std_hello())).unwrap();
    let spec = CommandSpec {
        program: "sh".into(),
        args: vec![
            "-c".into(),
            "echo $$ > \"$1\"; cat \"$2\"; exec sleep 60".into(),
            "sh".into(),
            pid_file.clone().into(),
            hello_file.into(),
        ],
        env: Vec::new(),
    };
    let transport = ChildTransport::new(spec, Arc::new(StdSpawner), 1024);
    let conn = Connection::open(Box::new(transport), OpenOptions::default())
        .expect("connect to the child");
    let pid = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .to_owned();
    let alive = |pid: &str| {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(alive(&pid), "the child runs while the connection is open");
    let report = conn.close();
    assert!(report.reader_joined && report.writer_joined);
    assert!(!alive(&pid), "the child is gone after close");
    let _ = std::fs::remove_dir_all(dir);
}

/// A call that gets no reply times out, is told apart when it changes something, and a late reply does no harm.
// TEST:herdr_wire[calls_time_out_cancel_and_report_unknown_outcomes]
#[test]
fn calls_time_out_cancel_and_report_unknown_outcomes() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let (late, method, _) = core.request();
        assert_eq!(method, "read.slow");
        assert_eq!(core.request().1, "write.slow");
        assert_eq!(core.request().1, "read.cancel");
        // The call that was cancelled before it was sent never arrives: the next request is the good one.
        let (good, method, _) = core.request();
        assert_eq!(method, "read.ok");
        core.reply(late, json!("late reply of a call that gave up"));
        core.reply(good, json!({"ok": true}));
        core.drain();
    });
    let short = || CallOptions::with_timeout(Duration::from_millis(100));
    assert_eq!(
        conn.call("read.slow", json!({}), short()).unwrap_err().kind,
        ErrorKind::Timeout
    );
    let unknown = conn
        .call("write.slow", json!({}), short().mutating())
        .unwrap_err();
    assert_eq!(unknown.kind, ErrorKind::OutcomeUnknown);
    assert!(unknown.message.contains("may have been applied"));

    let token = CancelToken::new();
    let for_thread = token.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        for_thread.cancel();
    });
    let started = Instant::now();
    let options = CallOptions::with_timeout(Duration::from_secs(30)).with_cancel(token.clone());
    assert_eq!(
        conn.call("read.cancel", json!({}), options)
            .unwrap_err()
            .kind,
        ErrorKind::Cancelled
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    canceller.join().unwrap();

    // The token stays cancelled: this call is refused before it is sent.
    let options = CallOptions::default().with_cancel(token);
    assert_eq!(
        conn.call("never.sent", json!({}), options)
            .unwrap_err()
            .kind,
        ErrorKind::Cancelled
    );
    assert_eq!(
        conn.call("read.ok", json!({}), CallOptions::default())
            .unwrap(),
        json!({"ok": true})
    );
    conn.close();
    core.join().unwrap();
}

/// A core error reaches the caller typed, and the connection goes on.
#[test]
fn core_error_reply_reaches_the_caller() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let (id, _, _) = core.request();
        core.reply_error(
            id,
            json!({"code": -32000, "message": "no terminal t9", "data": {"kind": "not_found"}}),
        );
        let (id, _, _) = core.request();
        core.reply(id, json!(1));
        core.drain();
    });
    let error = conn
        .call(
            "terminal.get",
            json!({"terminal": "t9"}),
            CallOptions::default(),
        )
        .unwrap_err();
    assert_eq!(
        (error.kind, error.backend_kind.as_deref()),
        (ErrorKind::NotFound, Some("not_found"))
    );
    assert_eq!(
        conn.call("terminal.list", json!({}), CallOptions::default())
            .unwrap(),
        json!(1)
    );
    conn.close();
    core.join().unwrap();
}

/// A connection that drops mid-call fails the call by its kind: closed for a read, unknown outcome for a write.
// TEST:herdr_wire[calls_time_out_cancel_and_report_unknown_outcomes]
#[test]
fn a_lost_connection_fails_calls_by_their_kind() {
    for (mutating, expected) in [
        (false, ErrorKind::Closed),
        (true, ErrorKind::OutcomeUnknown),
    ] {
        let (conn, core) = connect(|core| {
            core.handshake();
            let _ = core.request();
        });
        let options = if mutating {
            CallOptions::default().mutating()
        } else {
            CallOptions::default()
        };
        let error = conn.call("any", json!({}), options).unwrap_err();
        assert_eq!(error.kind, expected);
        assert_eq!(
            conn.wait_closed(Duration::from_secs(2)),
            Some(CloseReason::Lost)
        );
        assert_eq!(conn.state(), ConnectionState::Closed(CloseReason::Lost));
        // A call on a closed connection fails at once, whatever its kind.
        let again = conn
            .call("any", json!({}), CallOptions::default())
            .unwrap_err();
        assert_eq!(again.kind, ErrorKind::Closed);
        core.join().unwrap();
    }
}

/// Calls waiting for a reply are limited; the next one is refused, and closing frees the waiting ones.
#[test]
fn waiting_calls_are_limited() {
    let (ready_tx, ready) = mpsc::channel();
    let limits = Limits {
        pending_calls: 2,
        ..Limits::default()
    };
    let (conn, core) = connect_with(limits, move |core| {
        core.handshake();
        core.request();
        core.request();
        ready_tx.send(()).unwrap();
        core.drain();
    });
    let waiting: Vec<_> = (0..2)
        .map(|_| {
            let conn = conn.clone();
            std::thread::spawn(move || {
                conn.call(
                    "wait",
                    json!({}),
                    CallOptions::with_timeout(Duration::from_secs(30)),
                )
            })
        })
        .collect();
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let refused = conn
        .call("third", json!({}), CallOptions::default())
        .unwrap_err();
    assert_eq!(refused.kind, ErrorKind::LimitExceeded);
    conn.close();
    for call in waiting {
        assert_eq!(call.join().unwrap().unwrap_err().kind, ErrorKind::Closed);
    }
    core.join().unwrap();
}

/// A payload over the frame limit is refused before it is queued; a full writer queue refuses ordinary frames.
// TEST:herdr_wire[limits_are_checked_before_allocating]
#[test]
fn oversize_frames_and_a_full_queue_are_refused() {
    let (transport, release, _) = scripted(hello_line(std_hello()));
    let limits = Limits {
        frame_payload: 1024,
        ..Limits::default()
    };
    let conn = Connection::open(
        transport,
        OpenOptions {
            limits,
            cancel: None,
        },
    )
    .unwrap();
    let big = json!({"data": "a".repeat(2000)});
    let error = conn.call("x", big, CallOptions::default()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::LimitExceeded);
    conn.close();
    drop(release);

    // A writer that does not write: the first frame is held by the writer thread, the rest wait in the queue.
    let (hold, gate) = mpsc::channel::<()>();
    struct Stuck(Receiver<()>);
    impl Write for Stuck {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let _ = self.0.recv();
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let (transport, release, _) =
        scripted_with_writer(hello_line(std_hello()), Box::new(Stuck(gate)));
    let limits = Limits {
        writer_queue_bytes: 1000,
        join_wait: Duration::from_millis(100),
        ..Limits::default()
    };
    let conn = Connection::open(
        transport,
        OpenOptions {
            limits,
            cancel: None,
        },
    )
    .unwrap();
    let payload = json!({"data": "b".repeat(300)});
    let first = conn.call(
        "fill",
        payload.clone(),
        CallOptions::with_timeout(Duration::from_millis(50)),
    );
    let second = conn.call(
        "fill",
        payload.clone(),
        CallOptions::with_timeout(Duration::from_millis(50)),
    );
    let third = conn.call(
        "fill",
        payload,
        CallOptions::with_timeout(Duration::from_millis(50)),
    );
    // The first two fit in the queue and then wait for a reply that never comes; the third does not fit.
    assert_eq!(first.unwrap_err().kind, ErrorKind::Timeout);
    assert_eq!(second.unwrap_err().kind, ErrorKind::Timeout);
    assert_eq!(third.unwrap_err().kind, ErrorKind::LimitExceeded);
    drop(hold);
    conn.close();
    drop(release);
}

/// When the writer fails, waiting calls and open streams are told at once.
// TEST:herdr_wire[writer_failure_fails_waiting_calls_and_streams]
#[test]
fn writer_failure_fails_waiting_calls_and_streams() {
    /// Accepts a number of writes, then fails.
    struct FailAfter {
        inner: UnixStream,
        left: usize,
    }
    impl Write for FailAfter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.left == 0 {
                return Err(io::Error::from(io::ErrorKind::BrokenPipe));
            }
            self.left -= 1;
            self.inner.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush()
        }
    }
    /// Shuts a socket down.
    struct SocketCloser(UnixStream);
    impl Closer for SocketCloser {
        fn close(&self) {
            let _ = self.0.shutdown(std::net::Shutdown::Both);
        }
    }
    struct Fragile(UnixStream);
    impl Transport for Fragile {
        fn open(self: Box<Self>) -> io::Result<TransportParts> {
            let Fragile(stream) = *self;
            Ok(TransportParts {
                reader: Box::new(stream.try_clone()?),
                // The hello and the attach request go out; the third write fails.
                writer: Box::new(FailAfter {
                    inner: stream.try_clone()?,
                    left: 2,
                }),
                closer: Arc::new(SocketCloser(stream)),
                diagnostics: None,
            })
        }
    }
    let (near, far) = UnixStream::pair().unwrap();
    let core = std::thread::spawn(move || {
        let mut core = FakeCore {
            reader: BufReader::new(far.try_clone().unwrap()),
            writer: far,
        };
        core.handshake();
        let (id, _, _) = core.request();
        core.attach_reply(id, 3);
        core.drain();
    });
    let conn = Connection::open(Box::new(Fragile(near)), OpenOptions::default()).unwrap();
    let channel = conn
        .open_channel(
            "terminal.attach",
            json!({"terminal": "t1"}),
            CallOptions::default(),
            ChannelConfig::default(),
        )
        .unwrap();
    let error = conn
        .call("write.now", json!({}), CallOptions::default().mutating())
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::OutcomeUnknown);
    assert_eq!(
        conn.wait_closed(Duration::from_secs(2)),
        Some(CloseReason::WriterFailed)
    );
    assert_eq!(
        channel.recv_timeout(Duration::from_secs(2)).unwrap(),
        ChannelItem::End(ChannelEnd::Lost)
    );
    assert_eq!(
        channel.handle().send_data(b"x").unwrap_err().kind,
        ErrorKind::Closed
    );
    core.join().unwrap();
}

/// Everything a viewer sends reaches the core in the right frame, and everything the core sends comes out in order.
// TEST:herdr_wire[channel_frames_in_and_out]
#[test]
fn channel_frames_in_and_out() {
    let (seen_tx, seen) = mpsc::channel();
    let (conn, core) = connect(move |core| {
        core.handshake();
        let (id, method, params) = core.request();
        assert_eq!(
            (method.as_str(), params["terminal"].as_str()),
            ("terminal.attach", Some("t1"))
        );
        core.attach_reply(id, 4);
        // The extra credit comes first, then what the viewer types.
        for _ in 0..6 {
            let frame = core.next_frame().unwrap();
            seen_tx.send(frame).unwrap();
        }
        core.send(4, kind::DATA, b"ab");
        core.send(4, kind::RESIZE, &[100, 0, 30, 0]);
        core.send(4, kind::DATA, b"cd");
        core.send(4, kind::CLOSE, br#"{"reason":"exited"}"#);
        core.drain();
    });
    let config = ChannelConfig {
        extra_credit: 4096,
        ack: AckMode::OnTake,
    };
    let channel = conn
        .open_channel(
            "terminal.attach",
            json!({"terminal": "t1"}),
            CallOptions::default(),
            config,
        )
        .unwrap();
    assert_eq!(channel.reply()["terminal"]["id"], "t1");
    let handle = channel.handle();
    assert_eq!(handle.id(), 4);
    handle.send_data(b"ls\r").unwrap();
    handle.send_data(b"").unwrap();
    handle.resize(120, 40).unwrap();
    handle.focus(true).unwrap();
    handle.facts(&json!({"fg": "#ffffff"})).unwrap();
    handle.send_automatic(b"\x1b[0n").unwrap();
    let frames: Vec<Frame> = (0..6)
        .map(|_| seen.recv_timeout(Duration::from_secs(5)).unwrap())
        .collect();
    let expected: Vec<(u8, Vec<u8>)> = vec![
        (kind::CREDIT, 4096u32.to_le_bytes().to_vec()),
        (kind::DATA, b"ls\r".to_vec()),
        (kind::RESIZE, vec![120, 0, 40, 0]),
        (kind::FOCUS, vec![1]),
        (kind::FACTS, br##"{"fg":"#ffffff"}"##.to_vec()),
        (kind::AUTOMATIC_INPUT, b"\x1b[0n".to_vec()),
    ];
    for (frame, (want_kind, want_payload)) in frames.iter().zip(expected) {
        assert_eq!(
            (frame.channel, frame.kind, &frame.payload),
            (4, want_kind, &want_payload)
        );
    }
    let next = || channel.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(next(), ChannelItem::Data(b"ab".to_vec()));
    assert_eq!(
        next(),
        ChannelItem::Resize {
            cols: 100,
            rows: 30
        }
    );
    assert_eq!(next(), ChannelItem::Data(b"cd".to_vec()));
    assert_eq!(
        next(),
        ChannelItem::End(ChannelEnd::Closed(json!({"reason": "exited"})))
    );
    // Nothing follows the end; the channel refuses input and the connection stays up.
    assert!(channel.recv().is_none());
    assert_eq!(handle.send_data(b"x").unwrap_err().kind, ErrorKind::Closed);
    assert_eq!(handle.in_flight(), 0);
    assert_eq!(conn.state(), ConnectionState::Ready);
    conn.close();
    core.join().unwrap();
}

/// Dropping a channel tells the core, and frames that arrive afterwards are ignored.
#[test]
fn dropping_a_channel_tells_the_core() {
    let (closed_tx, closed) = mpsc::channel();
    let (conn, core) = connect(move |core| {
        core.handshake();
        let (id, _, _) = core.request();
        core.attach_reply(id, 5);
        let frame = core.next_frame().unwrap();
        closed_tx.send(frame).unwrap();
        core.send(5, kind::DATA, b"after the detach");
        core.send(5, kind::CLOSE, b"");
        let (id, _, _) = core.request();
        core.reply(id, json!("still fine"));
        core.drain();
    });
    let channel = conn
        .open_channel(
            "terminal.attach",
            json!({}),
            CallOptions::default(),
            ChannelConfig::default(),
        )
        .unwrap();
    drop(channel);
    let frame = closed.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        (frame.channel, frame.kind, frame.payload.len()),
        (5, kind::CLOSE, 0)
    );
    assert_eq!(
        conn.call("after", json!({}), CallOptions::default())
            .unwrap(),
        json!("still fine")
    );
    conn.close();
    core.join().unwrap();
}

/// An attach reply with no usable channel number is a protocol error for that call only.
#[test]
fn attach_reply_without_a_usable_channel_is_a_protocol_error() {
    let (conn, core) = connect(|core| {
        core.handshake();
        for reply in [
            json!({"terminal": {}}),
            json!({"channel": 0}),
            json!({"channel": 9}),
            json!({"channel": 9}),
        ] {
            let (id, _, _) = core.request();
            core.reply(id, reply);
        }
        core.drain();
    });
    let open = || {
        conn.open_channel(
            "terminal.attach",
            json!({}),
            CallOptions::default(),
            ChannelConfig::default(),
        )
    };
    assert_eq!(open().err().unwrap().kind, ErrorKind::Protocol);
    assert_eq!(open().err().unwrap().kind, ErrorKind::Protocol);
    let first = open().unwrap();
    // The core hands out a channel that is already open: refused, and the first one is not disturbed.
    assert_eq!(open().err().unwrap().kind, ErrorKind::Protocol);
    assert_eq!(first.handle().id(), 9);
    assert_eq!(conn.state(), ConnectionState::Ready);
    conn.close();
    core.join().unwrap();
}

/// A reply that comes after the caller gave up closes the channel it opened.
// TEST:herdr_wire[a_late_attach_reply_closes_its_channel]
#[test]
fn a_late_attach_reply_closes_its_channel() {
    let (go_tx, go) = mpsc::channel::<()>();
    let (seen_tx, seen) = mpsc::channel();
    let (conn, core) = connect(move |core| {
        core.handshake();
        let (id, _, _) = core.request();
        go.recv_timeout(Duration::from_secs(10)).unwrap();
        core.attach_reply(id, 6);
        seen_tx.send(core.next_frame().unwrap()).unwrap();
        core.drain();
    });
    let options = CallOptions::with_timeout(Duration::from_millis(100));
    let error = conn
        .open_channel(
            "terminal.attach",
            json!({}),
            options,
            ChannelConfig::default(),
        )
        .err()
        .unwrap();
    assert_eq!(error.kind, ErrorKind::Timeout);
    go_tx.send(()).unwrap();
    let frame = seen.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!((frame.channel, frame.kind), (6, kind::CLOSE));
    conn.close();
    core.join().unwrap();
}

/// The pattern the fake core sends: byte `i` of the stream is `i % 251`.
fn pattern(from: usize, len: usize) -> Vec<u8> {
    (from..from + len).map(|i| (i % 251) as u8).collect()
}

/// A fake core that obeys credit: it sends `total` bytes of the pattern on channel 3 and waits for credit when it
/// has none. `progress` counts the bytes sent.
fn credit_obeying_core(
    total: usize,
    progress: Arc<AtomicUsize>,
) -> impl FnOnce(&mut FakeCore) + Send + 'static {
    move |core| {
        core.handshake();
        let (id, _, _) = core.request();
        core.attach_reply(id, 3);
        let mut credit = 256usize << 10;
        let mut sent = 0usize;
        while sent < total {
            if credit == 0 {
                match core.next_frame() {
                    Some(f) if f.kind == kind::CREDIT => {
                        credit += u32::from_le_bytes(f.payload[..4].try_into().unwrap()) as usize;
                    }
                    Some(_) => {}
                    None => return,
                }
                continue;
            }
            let n = credit.min(64 << 10).min(total - sent);
            core.send(3, kind::DATA, &pattern(sent, n));
            sent += n;
            credit -= n;
            progress.store(sent, Ordering::SeqCst);
        }
        core.drain();
    }
}

/// Waits until `progress` reaches `want` and stays there for a moment; returns the final value.
fn wait_for_progress(progress: &AtomicUsize, want: usize) -> usize {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last = usize::MAX;
    let mut steady = 0;
    while Instant::now() < deadline {
        let now = progress.load(Ordering::SeqCst);
        steady = if now > 0 && now == last {
            steady + 1
        } else {
            0
        };
        if now >= want || steady >= 15 {
            return now;
        }
        last = now;
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the core made no progress");
}

/// Waits until a channel holds `want` unacknowledged bytes (the reader thread may lag the core by a moment).
fn wait_in_flight(handle: &dogr_shell::herdr::ChannelHandle, want: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while handle.in_flight() != want {
        assert!(
            Instant::now() < deadline,
            "in flight is {} and not {want}",
            handle.in_flight()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// With no acknowledgement the core is held at its credit; acknowledging lets the rest through, in order.
// TEST:herdr_wire[a_burst_is_held_back_until_acknowledged]
#[test]
fn a_burst_is_held_back_until_acknowledged() {
    const TOTAL: usize = 8 << 20;
    const EXTRA: usize = 1 << 20;
    let progress = Arc::new(AtomicUsize::new(0));
    let (conn, core) = connect(credit_obeying_core(TOTAL, progress.clone()));
    let config = ChannelConfig {
        extra_credit: EXTRA,
        ack: AckMode::Explicit,
    };
    let channel = conn
        .open_channel("terminal.attach", json!({}), CallOptions::default(), config)
        .unwrap();
    // The core's own 256 KiB plus the extra credit, and not a byte more, while nobody acknowledges.
    let held = wait_for_progress(&progress, TOTAL);
    assert_eq!(held, (256 << 10) + EXTRA);
    let budget = (256 << 10) + EXTRA + (64 << 10);
    let handle = channel.handle();
    wait_in_flight(&handle, held); // everything sent waits in the viewer's queue
    // Now take and acknowledge: the core sends the rest.
    let (mut received, mut peak) = (0usize, 0usize);
    while received < TOTAL {
        let ChannelItem::Data(bytes) = channel.recv_timeout(Duration::from_secs(10)).expect("data")
        else {
            panic!("data")
        };
        peak = peak.max(handle.in_flight());
        assert_eq!(
            bytes,
            pattern(received, bytes.len()),
            "bytes arrive in order and intact"
        );
        received += bytes.len();
        handle.acknowledge(bytes.len());
    }
    assert!(
        peak <= budget,
        "in flight {peak} went past the budget {budget}"
    );
    assert_eq!(handle.in_flight(), 0);
    // Acknowledging more than was received neither underflows nor invents credit.
    handle.acknowledge(1 << 20);
    assert_eq!(handle.in_flight(), 0);
    conn.close();
    core.join().unwrap();
}

/// A core that ignores credit loses its stream at the budget; the connection survives and the core is told.
// TEST:herdr_wire[a_core_that_ignores_credit_loses_its_stream]
#[test]
fn a_core_that_ignores_credit_loses_its_stream() {
    let (closed_tx, closed) = mpsc::channel();
    let (conn, core) = connect(move |core| {
        core.handshake();
        let (id, _, _) = core.request();
        core.attach_reply(id, 3);
        for _ in 0..16 {
            core.send(3, kind::DATA, &[7u8; 64 << 10]);
        }
        loop {
            let frame = core.next_frame().unwrap();
            if frame.channel == 3 && frame.kind == kind::CLOSE {
                closed_tx.send(()).unwrap();
                break;
            }
        }
        let (id, _, _) = core.request();
        core.reply(id, json!("alive"));
        core.drain();
    });
    let config = ChannelConfig {
        extra_credit: 0,
        ack: AckMode::Explicit,
    };
    let channel = conn
        .open_channel("terminal.attach", json!({}), CallOptions::default(), config)
        .unwrap();
    let mut got = 0usize;
    let end = loop {
        match channel.recv_timeout(Duration::from_secs(10)).unwrap() {
            ChannelItem::Data(bytes) => got += bytes.len(),
            other => break other,
        }
    };
    assert_eq!(
        end,
        ChannelItem::End(ChannelEnd::LimitExceeded(LimitKind::InFlightBytes))
    );
    assert!(
        got <= (256 << 10) + (64 << 10),
        "no more than the budget was handed over ({got})"
    );
    closed
        .recv_timeout(Duration::from_secs(5))
        .expect("the core was told to close the channel");
    assert_eq!(
        conn.call("after", json!({}), CallOptions::default())
            .unwrap(),
        json!("alive")
    );
    conn.close();
    core.join().unwrap();
}

/// Decision D12: with the desktop's credit, a 32 MiB burst waits in the viewer's queue, intact and bounded.
// TEST:herdr_wire[a_32_mib_burst_waits_in_the_viewers_queue]
#[test]
fn a_32_mib_burst_waits_in_the_viewers_queue() {
    const TOTAL: usize = 32 << 20;
    const EXTRA: usize = 32 << 20;
    let progress = Arc::new(AtomicUsize::new(0));
    let (conn, core) = connect(credit_obeying_core(TOTAL, progress.clone()));
    let config = ChannelConfig {
        extra_credit: EXTRA,
        ack: AckMode::Explicit,
    };
    let channel = conn
        .open_channel("terminal.attach", json!({}), CallOptions::default(), config)
        .unwrap();
    // The viewer does nothing while the whole burst arrives (a parser that is busy with the first screen).
    assert_eq!(wait_for_progress(&progress, TOTAL), TOTAL);
    let handle = channel.handle();
    let budget = (256 << 10) + EXTRA + (64 << 10);
    wait_in_flight(&handle, TOTAL);
    assert!(TOTAL <= budget);
    let mut received = 0usize;
    while received < TOTAL {
        let ChannelItem::Data(bytes) = channel.recv_timeout(Duration::from_secs(10)).expect("data")
        else {
            panic!("data")
        };
        assert_eq!(bytes, pattern(received, bytes.len()));
        received += bytes.len();
        handle.acknowledge(bytes.len());
    }
    assert_eq!(handle.in_flight(), 0);
    assert_eq!(conn.state(), ConnectionState::Ready);
    conn.close();
    core.join().unwrap();
}

/// In the default mode the credit goes back when an item is taken.
#[test]
fn credit_goes_back_when_an_item_is_taken() {
    const TOTAL: usize = 2 << 20;
    let progress = Arc::new(AtomicUsize::new(0));
    let (conn, core) = connect(credit_obeying_core(TOTAL, progress.clone()));
    let channel = conn
        .open_channel(
            "terminal.attach",
            json!({}),
            CallOptions::default(),
            ChannelConfig::default(),
        )
        .unwrap();
    // 256 KiB of credit only: the rest needs the credit that taking gives back.
    let mut received = 0usize;
    while received < TOTAL {
        let ChannelItem::Data(bytes) = channel.recv_timeout(Duration::from_secs(10)).expect("data")
        else {
            panic!("data")
        };
        assert_eq!(bytes, pattern(received, bytes.len()));
        received += bytes.len();
    }
    assert_eq!(progress.load(Ordering::SeqCst), TOTAL);
    assert_eq!(channel.handle().in_flight(), 0);
    conn.close();
    core.join().unwrap();
}

/// Closing is harmless to repeat, ends everything, and does not wait for a thread that cannot end.
// TEST:herdr_wire[close_is_idempotent_and_bounded]
#[test]
fn close_is_idempotent_and_bounded() {
    let (conn, core) = connect(|core| {
        core.handshake();
        core.drain();
    });
    let first = conn.close();
    assert!(first.reader_joined && first.writer_joined);
    let second = conn.close();
    assert!(second.reader_joined && second.writer_joined);
    assert_eq!(conn.state(), ConnectionState::Closed(CloseReason::Local));
    assert_eq!(
        conn.call("any", json!({}), CallOptions::default())
            .unwrap_err()
            .kind,
        ErrorKind::Closed
    );
    core.join().unwrap();

    // A transport whose close does not unblock the reader: close gives up after the limit and says so.
    let (transport, release, closed) = scripted(hello_line(std_hello()));
    let limits = Limits {
        join_wait: Duration::from_millis(100),
        ..Limits::default()
    };
    let conn = Connection::open(
        transport,
        OpenOptions {
            limits,
            cancel: None,
        },
    )
    .unwrap();
    let started = Instant::now();
    let report = conn.close();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(!report.reader_joined, "the reader is stuck in its read");
    assert!(
        report.writer_joined,
        "the writer leaves when its queue closes"
    );
    assert!(closed.load(Ordering::SeqCst));
    drop(release);
}

/// Dropping the last handle closes the connection, which ends the channels that were on it.
#[test]
fn dropping_the_connection_ends_its_channels() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let (id, _, _) = core.request();
        core.attach_reply(id, 3);
        core.drain();
    });
    let channel = conn
        .open_channel(
            "terminal.attach",
            json!({}),
            CallOptions::default(),
            ChannelConfig::default(),
        )
        .unwrap();
    drop(conn);
    // The channel's handle still holds the connection, so it works until the channel itself is gone.
    assert_eq!(channel.handle().send_data(b"x"), Ok(()));
    let handle = channel.handle();
    drop(channel);
    assert_eq!(handle.send_data(b"x").unwrap_err().kind, ErrorKind::Closed);
    drop(handle);
    core.join().unwrap();
}

/// Sockets are only used from a directory nobody else can write to, and only when the path is a socket.
// TEST:herdr_wire[unix_socket_paths_are_checked]
#[test]
fn unix_socket_paths_are_checked() {
    let dir = scratch("socket");
    let path = dir.join("core.sock");
    let listener = UnixListener::bind(&path).unwrap();
    check_socket_path(&path).expect("a socket in a private folder");
    let transport: Box<dyn Transport> = Box::new(UnixTransport::connect(&path));
    transport.open().expect("connects");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(
        check_socket_path(&path).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    let transport: Box<dyn Transport> = Box::new(UnixTransport::connect(&path));
    assert!(
        transport.open().is_err(),
        "an unsafe folder is refused before connecting"
    );
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let plain = dir.join("plain");
    std::fs::write(&plain, b"x").unwrap();
    assert_eq!(
        check_socket_path(&plain).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(
        check_socket_path(std::path::Path::new("core.sock"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    drop(listener);
    let _ = std::fs::remove_dir_all(dir);
}

/// Two calls from different threads get their own replies, whatever the order of the answers.
#[test]
fn replies_find_their_own_calls() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let (first, _, p1) = core.request();
        let (second, _, p2) = core.request();
        // Answer in the opposite order.
        core.reply(second, json!({"echo": p2}));
        core.reply(first, json!({"echo": p1}));
        core.drain();
    });
    let shared = Arc::new(Mutex::new(Vec::new()));
    let threads: Vec<_> = ["one", "two"]
        .into_iter()
        .map(|name| {
            let (conn, shared) = (conn.clone(), shared.clone());
            std::thread::spawn(move || {
                let value = conn
                    .call("echo", json!({"name": name}), CallOptions::default())
                    .unwrap();
                shared
                    .lock()
                    .unwrap()
                    .push((name, value["echo"]["name"].as_str().unwrap().to_owned()));
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    for (asked, answered) in shared.lock().unwrap().iter() {
        assert_eq!(asked, answered);
    }
    conn.close();
    core.join().unwrap();
}

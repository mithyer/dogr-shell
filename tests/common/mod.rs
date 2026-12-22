//! Helpers shared by the herdr-core tests: a fake core at the other end of a socket pair that speaks the real framing.
//!
//! Nothing here starts a real herdr-core, and every name and id is made up.
#![cfg(unix)]
#![allow(dead_code)]

pub mod isolated;

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::thread::JoinHandle;
use std::time::Duration;

use dogr_shell::herdr::frame::{self, Frame, kind};
use dogr_shell::herdr::{Connection, OpenOptions};
use dogr_shell::transport::{Transport, UnixTransport};
use dogr_shell::{BackendKind, Limits};
use serde_json::{Value, json};

/// A hello result like the one a current core sends.
pub fn std_hello() -> Value {
    json!({
        "framed": true, "generation": 1, "version": "9.9.9",
        "core": {"id": "core-1", "name": "fake"},
        "methods": ["hello", "terminal.run", "terminal.list", "terminal.attach", "terminal.put", "terminal.kill",
                    "terminal.label", "doc.get", "doc.set", "events.subscribe", "machine.add", "machine.exec",
                    "machine.list", "machine.connect", "machine.rm", "machine.rename"],
        "features": ["automatic_input", "resize_notifications"]
    })
}

/// A hello result like the one dogr-backend sends: the herdr-core methods plus the paged history calls and the
/// features that announce them.
pub fn dogr_hello() -> Value {
    let mut hello = std_hello();
    hello["version"] = json!("0.1.23-d1");
    let methods = hello["methods"].as_array_mut().unwrap();
    for method in [
        "terminal.history.metrics",
        "terminal.history.fetch",
        "terminal.history.copy",
        "terminal.history.search",
    ] {
        methods.push(json!(method));
    }
    let features = hello["features"].as_array_mut().unwrap();
    for feature in ["paged_history", "disk_search", "regex_search"] {
        features.push(json!(feature));
    }
    hello
}

/// A hello result like the one a dogr-backend sends when it runs from its app on a Mac: the dogr-backend hello plus
/// `server.status` and the feature `folder_access` that announces the report of the folder questions (design D59).
pub fn dogr_mac_hello() -> Value {
    let mut hello = dogr_hello();
    hello["methods"]
        .as_array_mut()
        .unwrap()
        .push(json!("server.status"));
    hello["features"]
        .as_array_mut()
        .unwrap()
        .push(json!("folder_access"));
    hello
}

/// A hello result like the one a dogr-backend from 0.1.23-d5 on sends: the dogr-backend hello plus
/// `terminal.resume_args` (design D60).
pub fn dogr_resume_hello() -> Value {
    let mut hello = dogr_hello();
    hello["methods"]
        .as_array_mut()
        .unwrap()
        .push(json!("terminal.resume_args"));
    hello
}

/// The hello reply line a core writes in plain mode.
pub fn hello_line(result: Value) -> Vec<u8> {
    format!("{}\n", json!({"jsonrpc": "2.0", "id": 0, "result": result})).into_bytes()
}

/// How long the fake core sleeps in one read before it looks again (see [`FakeCore::next_frame`]).
const POLL: Duration = Duration::from_millis(100);

/// The other end of a connection: reads and writes real frames.
pub struct FakeCore {
    /// What the library wrote.
    pub reader: BufReader<UnixStream>,
    /// Where the fake core writes.
    pub writer: UnixStream,
}

impl FakeCore {
    /// Reads the hello line and answers it like a current core.
    pub fn handshake(&mut self) {
        self.handshake_with(std_hello());
    }

    /// Reads the hello line and answers it with this result.
    ///
    /// * `result` - the hello result the fake core sends back.
    pub fn handshake_with(&mut self, result: Value) {
        assert!(self.wait_readable(), "the library sent no hello line");
        let line = frame::read_line(&mut self.reader, 4096)
            .unwrap()
            .expect("a hello line");
        let hello: Value = serde_json::from_slice(&line).unwrap();
        assert_eq!(hello["method"], "hello");
        assert_eq!(hello["params"]["framed"], true);
        self.writer.write_all(&hello_line(result)).unwrap();
    }

    /// Reads the next frame, `None` when the connection is gone.
    pub fn next_frame(&mut self) -> Option<Frame> {
        if !self.wait_readable() {
            return None;
        }
        frame::read_frame(&mut self.reader, 16 << 20).ok().flatten()
    }

    /// Waits until a byte can be read or the other end is gone.
    ///
    /// The wait is made of short reads that are tried again. macOS sometimes does not wake a thread that sleeps in
    /// `recv` when the other end of the socket pair is shut down: the end of the stream is there, but the sleeper
    /// is not told (seen in about 1 run in 100 under load, where `drain` then hung for good; a second read right
    /// after a timeout returns the end at once). A wait that polls costs at most one poll instead of a hang. Only
    /// the wait for the first byte polls: a frame that has begun is read with no timeout, so a slow writer cannot
    /// cut it in two.
    ///
    /// Returns `false` when the stream ended or failed.
    fn wait_readable(&mut self) -> bool {
        let stream = self.reader.get_ref().try_clone().expect("clone the stream");
        stream
            .set_read_timeout(Some(POLL))
            .expect("set the read timeout");
        let readable = loop {
            match self.reader.fill_buf() {
                Ok(buffered) => break !buffered.is_empty(),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => break false,
            }
        };
        // macOS answers `EINVAL` to a socket option on a socket whose other end has been shut down (seen in about 1 run
        // in 8 of `dropping_the_connection_ends_its_channels`). The stream has ended then and nothing is read from it
        // again, so only a stream that is still readable must have its timeout cleared.
        let cleared = stream.set_read_timeout(None);
        if readable {
            cleared.expect("clear the timeout");
        }
        readable
    }

    /// Reads the next request of channel 0.
    ///
    /// Returns the request id, the method and the parameters.
    pub fn request(&mut self) -> (u64, String, Value) {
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
    pub fn send(&mut self, channel: u32, kind: u8, payload: &[u8]) {
        let bytes = frame::encode(channel, kind, payload, 16 << 20).unwrap();
        self.writer.write_all(&bytes).unwrap();
    }

    /// Answers a request with a result.
    pub fn reply(&mut self, id: u64, result: Value) {
        let body = json!({"jsonrpc": "2.0", "id": id, "result": result});
        self.send(0, kind::DATA, body.to_string().as_bytes());
    }

    /// Answers a request with an error object.
    pub fn reply_error(&mut self, id: u64, error: Value) {
        let body = json!({"jsonrpc": "2.0", "id": id, "error": error});
        self.send(0, kind::DATA, body.to_string().as_bytes());
    }

    /// Answers an attach request with a channel number.
    pub fn attach_reply(&mut self, id: u64, channel: u32) {
        self.reply(
            id,
            json!({"channel": channel, "terminal": {"id": "t1"}, "automatic_input": true}),
        );
    }

    /// Reads frames until the connection ends.
    pub fn drain(&mut self) {
        while self.next_frame().is_some() {}
    }
}

/// Starts a fake core running `script` and returns the transport that reaches it.
pub fn start(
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
pub fn connect(
    script: impl FnOnce(&mut FakeCore) + Send + 'static,
) -> (Connection, JoinHandle<()>) {
    connect_with(Limits::default(), script)
}

/// Opens a connection to a fake core with these limits.
pub fn connect_with(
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

/// Opens a connection to a fake backend of the herdr family, named `kind`.
///
/// * `kind` - the backend the connection is opened as.
/// * `script` - what the fake backend does; it starts with `handshake` or `handshake_with`.
pub fn connect_as(
    kind: BackendKind,
    script: impl FnOnce(&mut FakeCore) + Send + 'static,
) -> (Connection, JoinHandle<()>) {
    let (transport, handle) = start(script);
    let connection = Connection::open_as(
        transport,
        OpenOptions {
            limits: Limits::default(),
            cancel: None,
        },
        kind,
    )
    .expect("connect");
    (connection, handle)
}

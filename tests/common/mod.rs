//! Helpers shared by the herdr-core tests: a fake core at the other end of a socket pair that speaks the real framing.
//!
//! Nothing here starts a real herdr-core, and every name and id is made up.
#![cfg(unix)]
#![allow(dead_code)]

pub mod isolated;

use std::io::{BufReader, Write};
use std::os::unix::net::UnixStream;
use std::thread::JoinHandle;

use dogr_shell::Limits;
use dogr_shell::herdr::frame::{self, Frame, kind};
use dogr_shell::herdr::{Connection, OpenOptions};
use dogr_shell::transport::{Transport, UnixTransport};
use serde_json::{Value, json};

/// A hello result like the one a current core sends.
pub fn std_hello() -> Value {
    json!({
        "framed": true, "generation": 1, "version": "9.9.9",
        "core": {"id": "core-1", "name": "fake"},
        "methods": ["hello", "terminal.run", "terminal.list", "terminal.attach", "terminal.put", "terminal.kill",
                    "terminal.label", "doc.get", "doc.set", "events.subscribe", "machine.add", "machine.exec",
                    "machine.list", "machine.connect", "machine.rm"],
        "features": ["automatic_input", "resize_notifications"]
    })
}

/// The hello reply line a core writes in plain mode.
pub fn hello_line(result: Value) -> Vec<u8> {
    format!("{}\n", json!({"jsonrpc": "2.0", "id": 0, "result": result})).into_bytes()
}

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
        frame::read_frame(&mut self.reader, 16 << 20).ok().flatten()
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

//! The TCP transport (`transport::TcpTransport`): bytes both ways, a close that wakes a blocked read, and the refusal
//! of an address that is not on this computer. It runs on every system; it is the local end of the forward that
//! Windows uses (no Unix sockets there).

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::time::{Duration, Instant};

use dogr_shell::transport::{TcpTransport, Transport};

#[test]
fn a_tcp_transport_moves_bytes_and_closes() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    // The other end echoes what it reads, until the connection ends.
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0u8; 64];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) | Err(_) => return,
                Ok(n) => stream.write_all(&buffer[..n]).unwrap(),
            }
        }
    });

    let transport: Box<dyn Transport> = Box::new(TcpTransport::connect(addr));
    let mut parts = transport.open().expect("connect to the listener");
    parts.writer.write_all(b"ping").unwrap();
    parts.writer.flush().unwrap();
    let mut answer = [0u8; 4];
    parts.reader.read_exact(&mut answer).unwrap();
    assert_eq!(&answer, b"ping");

    // A read that is blocked on another thread returns when the transport is closed, and a second close is harmless.
    let mut reader = parts.reader;
    let blocked = std::thread::spawn(move || {
        let mut byte = [0u8; 1];
        reader.read(&mut byte)
    });
    std::thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    parts.closer.close();
    parts.closer.close();
    let result = blocked.join().unwrap();
    assert!(matches!(result, Ok(0) | Err(_)), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
    server.join().unwrap();
}

#[test]
fn a_tcp_transport_refuses_a_remote_address() {
    // Documentation addresses (RFC 5737, RFC 3849): never routed, so the refusal must come before any connection.
    for text in ["192.0.2.1:7000", "[2001:db8::1]:7000", "0.0.0.0:7000"] {
        let addr: SocketAddr = text.parse().unwrap();
        let transport: Box<dyn Transport> = Box::new(TcpTransport::connect(addr));
        let started = Instant::now();
        let error = transport.open().err().expect(text);
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{text}");
        assert!(started.elapsed() < Duration::from_secs(1), "{text}");
    }
}

#[test]
fn a_closed_port_is_an_error() {
    // A port that was free a moment ago and has no listener now: the connection is refused.
    let addr = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap();
    let transport: Box<dyn Transport> = Box::new(TcpTransport::connect(addr));
    assert!(transport.open().is_err());
}

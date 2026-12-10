//! The wire layer of the Rex adapter against a fake Rex server (design sections 3, 7 and 8).
//!
//! The fake speaks real WebSocket through `tungstenite`'s server side, so the library's client is checked against
//! an independent peer. Nothing here starts a real Rex, and every id and name is made up.
#![cfg(unix)]

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use dogr_shell::rex::{CloseReason, ConnectionState, EventScope, OpenOptions, RexConnection};
use dogr_shell::{
    ActionRequired, BackendKind, CallOptions, CancelToken, Capability, ErrorKind, LimitKind, Limits,
};
use serde_json::{Value, json};

mod rexcommon;
use rexcommon::{
    Answer, Behavior, FakeRex, Push, open_standard, open_with, std_answer, std_welcome, try_open,
};

/// A short call deadline for the cases that expect no reply.
const SHORT: Duration = Duration::from_millis(150);

#[test]
fn hello_and_welcome() {
    let (connection, fake) = open_standard();
    let hello = fake.hello.lock().unwrap().clone().expect("a hello");
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["api_revision"], 31);
    assert_eq!(hello["client"]["kind"], "cli");
    assert_eq!(hello["client"]["name"], "dogr-shell");
    let facts = connection.facts();
    assert_eq!(facts.rex_version, "9.9.9");
    assert_eq!(facts.platform, "test_platform");
    assert_eq!(facts.api_revision, 31);
    assert_eq!(facts.host_id, "host-1");
    assert_eq!(facts.instance_id, "instance-1");
    // The client id of the welcome is what the server calls this connection in a block's `owner`.
    assert_eq!(
        connection.client_id(),
        Some("client:00000000-0000-0000-0000-000000000001")
    );
    assert_eq!(fake.methods(), ["server.version", "server.status"]);
    assert_eq!(connection.state(), ConnectionState::Ready);
    assert!(connection.close());
    assert_eq!(
        connection.state(),
        ConnectionState::Closed(CloseReason::Local)
    );
}

#[test]
fn a_wrong_welcome_is_refused() {
    for welcome in [
        json!({"type": "ready", "protocol": "rex.control.v1", "api_revision": 31, "limits": {"max_message_bytes": 1048576}}),
        json!({"type": "welcome", "protocol": "something.else", "api_revision": 31, "limits": {"max_message_bytes": 1048576}}),
        // A limit below the protocol's smallest message is not trusted.
        json!({"type": "welcome", "protocol": "rex.control.v1", "api_revision": 31, "limits": {"max_message_bytes": 100}}),
        json!({"type": "welcome", "protocol": "rex.control.v1", "api_revision": 31}),
    ] {
        let behavior = Behavior {
            welcome: Some(welcome.clone()),
            ..Behavior::default()
        };
        let (result, _fake) = try_open(behavior, OpenOptions::default());
        let error = result
            .err()
            .unwrap_or_else(|| panic!("{welcome} was accepted"));
        assert_eq!(error.kind, ErrorKind::Protocol, "{welcome}");
    }
}

#[test]
fn a_missing_revision_is_incompatible() {
    // A server at another revision.
    let mut welcome = std_welcome();
    welcome["api_revision"] = json!(30);
    let (result, _fake) = try_open(
        Behavior {
            welcome: Some(welcome),
            ..Behavior::default()
        },
        OpenOptions::default(),
    );
    let error = result.err().expect("refused");
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert_eq!(error.action, Some(ActionRequired::Incompatible));

    // A server that shares no revision closes the stream with 1008 instead of answering the hello.
    let (result, _fake) = try_open(
        Behavior {
            close_instead: Some(1008),
            ..Behavior::default()
        },
        OpenOptions::default(),
    );
    let error = result.err().expect("refused");
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert_eq!(error.action, Some(ActionRequired::Incompatible));

    // A welcome with no revision at all is a broken peer, not an old one.
    let mut welcome = std_welcome();
    welcome.as_object_mut().unwrap().remove("api_revision");
    let (result, _fake) = try_open(
        Behavior {
            welcome: Some(welcome),
            ..Behavior::default()
        },
        OpenOptions::default(),
    );
    assert_eq!(result.err().expect("refused").kind, ErrorKind::Protocol);
}

#[test]
fn the_upgrade_needs_the_subprotocol() {
    // The fake echoes no subprotocol: the client must not take that as a Rex control stream.
    let (result, _fake) = try_open(
        Behavior {
            subprotocol: None,
            ..Behavior::default()
        },
        OpenOptions::default(),
    );
    assert!(
        result.is_err(),
        "a server that echoes no subprotocol was accepted"
    );

    // A refused upgrade names the HTTP status; 401 and 403 ask for a login.
    for (status, action) in [
        (401, Some(ActionRequired::AuthFailed)),
        (403, Some(ActionRequired::AuthFailed)),
        (500, None),
    ] {
        let (result, _fake) = try_open(
            Behavior {
                refuse: Some(status),
                ..Behavior::default()
            },
            OpenOptions::default(),
        );
        let error = result.err().expect("refused");
        assert_eq!(error.kind, ErrorKind::Transport, "status {status}");
        assert_eq!(error.action, action, "status {status}");
        assert_eq!(error.backend_code, Some(i64::from(status)));
    }
}

#[test]
fn an_unreachable_address_asks_for_a_look_at_the_network() {
    let dialer = || -> io::Result<Box<dyn dogr_shell::transport::Transport>> {
        Err(io::Error::from(io::ErrorKind::ConnectionRefused))
    };
    let error = RexConnection::open(std::sync::Arc::new(dialer), OpenOptions::default())
        .err()
        .expect("unreachable");
    assert_eq!(error.kind, ErrorKind::Transport);
    assert_eq!(error.action, Some(ActionRequired::Unreachable));
}

#[test]
fn a_silent_peer_times_out() {
    let started = Instant::now();
    let (result, _fake) = try_open(
        Behavior {
            silent: true,
            ..Behavior::default()
        },
        OpenOptions {
            limits: Limits {
                handshake_timeout: Duration::from_millis(250),
                ..Limits::default()
            },
            ..OpenOptions::default()
        },
    );
    assert_eq!(result.err().expect("timeout").kind, ErrorKind::Timeout);
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn a_peer_that_closes_during_the_upgrade_is_closed_not_protocol() {
    // A peer that accepts the connection and closes it before it answers the upgrade (a relay or tunnel that cuts
    // the line, a server going away). A resume dials again only for `Closed`, `Transport` and `Timeout`, so this
    // must not be reported as a protocol fault.
    let dialer = || -> io::Result<Box<dyn dogr_shell::transport::Transport>> {
        let (client, server) = std::os::unix::net::UnixStream::pair()?;
        drop(server);
        Ok(Box::new(dogr_shell::transport::UnixTransport::from_stream(
            client,
        )))
    };
    let error = RexConnection::open(std::sync::Arc::new(dialer), OpenOptions::default())
        .err()
        .expect("closed");
    assert_eq!(error.kind, ErrorKind::Closed, "{}", error.message);
}

#[test]
fn an_upgrade_can_be_cancelled() {
    let token = CancelToken::new();
    let later = token.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        later.cancel();
    });
    let started = Instant::now();
    let (result, _fake) = try_open(
        Behavior {
            silent: true,
            ..Behavior::default()
        },
        OpenOptions {
            cancel: Some(token),
            ..OpenOptions::default()
        },
    );
    canceller.join().unwrap();
    assert_eq!(result.err().expect("cancelled").kind, ErrorKind::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn info_lists_what_rex_can_do() {
    let (connection, _fake) = open_standard();
    let info = connection.info();
    assert_eq!(info.kind, BackendKind::Rex);
    assert_eq!(info.version, "9.9.9");
    assert_eq!(info.revision, Some(31));
    let has = |capability| info.capabilities.iter().any(|c| c.capability == capability);
    for capability in [
        Capability::TerminalAttach,
        Capability::RestoreSnapshot,
        Capability::ObserveOnly,
        Capability::LayoutServerOwned,
        Capability::TerminalAdmin,
        Capability::AgentStatus,
    ] {
        assert!(has(capability), "{capability:?} is missing");
    }
    // Rex's `write` takes UTF-8 text only (D11), and the server answers terminal queries itself (D23).
    for capability in [
        Capability::BinaryInput,
        Capability::AutomaticReplies,
        Capability::FileTransfer,
    ] {
        assert!(!has(capability), "{capability:?} must not be offered");
    }
}

#[test]
fn a_server_error_reaches_the_caller() {
    let (connection, _fake) = open_with(
        |_, _| Answer::Err {
            status: 404,
            code: "not_found",
            message: "no such block",
        },
        Limits::default(),
    );
    let error = connection
        .call(
            "session.get_block",
            json!({"id": "b1"}),
            CallOptions::default(),
        )
        .expect_err("an error");
    assert_eq!(error.kind, ErrorKind::NotFound);
    assert_eq!(error.backend_code, Some(404));
    assert_eq!(error.backend_kind.as_deref(), Some("not_found"));
    // Rex's own words are kept.
    assert_eq!(error.message, "no such block");
    // A refusal does not end the connection.
    assert_eq!(connection.state(), ConnectionState::Ready);
}

#[test]
fn rex_errors_map_to_typed_errors() {
    let table: [(&'static str, u16, ErrorKind, Option<ActionRequired>); 12] = [
        ("session_not_found", 404, ErrorKind::NotFound, None),
        ("method_not_found", 404, ErrorKind::Unsupported, None),
        ("not_supported", 400, ErrorKind::Unsupported, None),
        ("conflict", 409, ErrorKind::Conflict, None),
        ("client_unavailable", 409, ErrorKind::Conflict, None),
        (
            "bad_request",
            400,
            ErrorKind::Protocol,
            Some(ActionRequired::InvalidInput),
        ),
        ("too_large", 413, ErrorKind::LimitExceeded, None),
        (
            "revision_too_low",
            400,
            ErrorKind::Unsupported,
            Some(ActionRequired::Incompatible),
        ),
        ("timeout", 504, ErrorKind::Timeout, None),
        ("refused", 403, ErrorKind::Protocol, None),
        // A code this library does not know is classified by its status.
        ("brand_new_code", 409, ErrorKind::Conflict, None),
        ("another_new_code", 500, ErrorKind::Protocol, None),
    ];
    let (connection, _fake) = open_with(
        |method, _| {
            // The fake looks the code up from the method name: "t.<index>".
            let index: usize = method.trim_start_matches("t.").parse().unwrap();
            let (code, status, _, _) = [
                ("session_not_found", 404u16),
                ("method_not_found", 404),
                ("not_supported", 400),
                ("conflict", 409),
                ("client_unavailable", 409),
                ("bad_request", 400),
                ("too_large", 413),
                ("revision_too_low", 400),
                ("timeout", 504),
                ("refused", 403),
                ("brand_new_code", 409),
                ("another_new_code", 500),
            ]
            .map(|(c, s)| (c, s, 0, 0))[index];
            Answer::Err {
                status,
                code,
                message: "made-up refusal",
            }
        },
        Limits::default(),
    );
    for (index, (code, status, kind, action)) in table.into_iter().enumerate() {
        let error = connection
            .call(&format!("t.{index}"), json!({}), CallOptions::default())
            .expect_err("an error");
        assert_eq!(error.kind, kind, "{code}");
        assert_eq!(error.action, action, "{code}");
        assert_eq!(error.backend_code, Some(i64::from(status)), "{code}");
        assert_eq!(error.backend_kind.as_deref(), Some(code));
    }
}

#[test]
fn calls_time_out_cancel_and_report_unknown_outcomes() {
    let (connection, fake) = open_with(
        |method, _| {
            if method == "quiet" {
                Answer::Silent
            } else {
                Answer::Ok(json!({"ok": true}))
            }
        },
        Limits::default(),
    );
    // A call that reads gets a plain timeout.
    let error = connection
        .call("quiet", json!({}), CallOptions::with_timeout(SHORT))
        .expect_err("timeout");
    assert_eq!(error.kind, ErrorKind::Timeout);
    // A call that changes something does not know what happened, and says so.
    let error = connection
        .call(
            "quiet",
            json!({}),
            CallOptions::with_timeout(SHORT).mutating(),
        )
        .expect_err("unknown");
    assert_eq!(error.kind, ErrorKind::OutcomeUnknown);

    // A token cancelled before the call stops it before anything is sent.
    let sent = fake.requests.lock().unwrap().len();
    let token = CancelToken::new();
    token.cancel();
    let error = connection
        .call(
            "quiet",
            json!({}),
            CallOptions::default().with_cancel(token),
        )
        .expect_err("cancelled");
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert_eq!(fake.requests.lock().unwrap().len(), sent);

    // A token cancelled while the call waits ends the wait quickly: Cancelled for a read, OutcomeUnknown for a write.
    for (mutating, kind) in [
        (false, ErrorKind::Cancelled),
        (true, ErrorKind::OutcomeUnknown),
    ] {
        let token = CancelToken::new();
        let later = token.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            later.cancel();
        });
        let mut options = CallOptions::with_timeout(Duration::from_secs(10)).with_cancel(token);
        options.mutating = mutating;
        let started = Instant::now();
        let error = connection
            .call("quiet", json!({}), options)
            .expect_err("cancelled");
        canceller.join().unwrap();
        assert_eq!(error.kind, kind);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    // The connection still works, and the answers of the calls that gave up never reach a later call.
    let reply = connection
        .call("fine", json!({}), CallOptions::default())
        .expect("a reply");
    assert_eq!(reply, json!({"ok": true}));
}

#[test]
fn responses_find_their_calls_and_events_their_streams() {
    let (connection, fake) = open_with(
        |_, payload| Answer::Ok(json!({"echo": payload})),
        Limits::default(),
    );
    let first = connection.events(8).unwrap();
    let second = connection.events(8).unwrap();
    fake.push(Push::Event {
        seq: 5,
        kind: "block_event",
        payload: json!({"block_id": "b1", "event": {"type": "title_changed"}}),
    });
    // The fake answers with the number of the last event it sent, so the call returns after the event.
    fake.wait_for("the event to be sent", || {
        connection
            .call_with_seq("noop", json!({}), CallOptions::default())
            .map(|reply| reply.seq == 5)
            .unwrap_or(false)
    });
    let reply = connection
        .call_with_seq("echo", json!({"n": 1}), CallOptions::default())
        .unwrap();
    assert_eq!(reply.payload, json!({"echo": {"n": 1}}));
    assert_eq!(reply.seq, 5);
    for stream in [&first, &second] {
        let event = stream
            .recv_timeout(Duration::from_secs(2))
            .expect("an event");
        assert_eq!(event.seq, 5);
        assert_eq!(event.name, "block_event");
        assert_eq!(event.payload["block_id"], "b1");
    }
    assert_eq!(connection.last_event_seq(), 5);

    // Messages of a type this library does not know are ignored, not fatal.
    fake.push(Push::Text(r#"{"type":"from_the_future","x":1}"#.into()));
    connection
        .call("still_works", json!({}), CallOptions::default())
        .unwrap();
    assert_eq!(connection.state(), ConnectionState::Ready);
}

#[test]
fn a_slow_event_stream_overflows_and_never_blocks_the_connection() {
    let (connection, fake) = open_with(|_, _| Answer::Ok(json!({})), Limits::default());
    let slow = connection.events(2).unwrap();
    for seq in 1..=10 {
        fake.push(Push::Event {
            seq,
            kind: "hosts_changed",
            payload: json!({}),
        });
    }
    fake.wait_for("every event to arrive", || {
        connection.last_event_seq() == 10
    });
    assert!(slow.take_overflow(), "events were dropped without a note");
    assert!(!slow.take_overflow(), "the note is taken once");
    // The buffer kept the oldest two; the consumer reads the world again instead of applying events.
    assert_eq!(slow.try_recv().map(|e| e.seq), Some(1));
    assert_eq!(slow.try_recv().map(|e| e.seq), Some(2));
    assert!(slow.try_recv().is_none());
    // The connection itself was never slowed down.
    connection
        .call("fine", json!({}), CallOptions::default())
        .unwrap();
}

#[test]
fn event_streams_are_limited_and_a_dropped_stream_does_not_count() {
    let (connection, _fake) = open_standard();
    for _ in 0..40 {
        drop(connection.events(1).unwrap());
    }
    let mut held = Vec::new();
    let error = loop {
        match connection.events(1) {
            Ok(stream) => held.push(stream),
            Err(error) => break error,
        }
        assert!(held.len() <= 64, "no limit");
    };
    assert_eq!(error.kind, ErrorKind::LimitExceeded);
    // Dropping one makes room again.
    held.pop();
    assert!(connection.events(1).is_ok());
}

#[test]
fn a_ping_is_answered() {
    let (connection, fake) = open_standard();
    fake.push(Push::Ping);
    fake.wait_for("the pong", || fake.pongs.load(Ordering::SeqCst) == 1);
    assert_eq!(connection.state(), ConnectionState::Ready);
    connection
        .call("fine", json!({}), CallOptions::default())
        .unwrap();
}

#[test]
fn a_close_frame_ends_the_connection_and_the_calls_waiting() {
    let (connection, fake) = open_with(
        |method, _| {
            if method == "quiet" {
                Answer::Silent
            } else {
                Answer::Ok(json!({}))
            }
        },
        Limits::default(),
    );
    let waiting = {
        let connection = connection.clone();
        std::thread::spawn(move || {
            connection.call(
                "quiet",
                json!({}),
                CallOptions::with_timeout(Duration::from_secs(10)),
            )
        })
    };
    let writing = {
        let connection = connection.clone();
        std::thread::spawn(move || {
            connection.call(
                "quiet",
                json!({}),
                CallOptions::with_timeout(Duration::from_secs(10)).mutating(),
            )
        })
    };
    fake.wait_for("both calls to arrive", || {
        fake.methods().iter().filter(|m| *m == "quiet").count() == 2
    });
    // 1008 is what Rex sends to a client that fell behind on events.
    fake.push(Push::Close(1008, "event backlog"));
    let reason = connection
        .wait_closed(Duration::from_secs(3))
        .expect("the connection ends");
    assert_eq!(
        reason,
        CloseReason::ServerClosed {
            code: 1008,
            reason: "event backlog".into()
        }
    );
    // A read that was waiting learns the connection ended; a write cannot know whether it was applied.
    assert_eq!(
        waiting.join().unwrap().expect_err("closed").kind,
        ErrorKind::Closed
    );
    assert_eq!(
        writing.join().unwrap().expect_err("unknown").kind,
        ErrorKind::OutcomeUnknown
    );
    // Nothing can be sent afterwards, and the event streams end.
    assert_eq!(
        connection
            .call("fine", json!({}), CallOptions::default())
            .expect_err("closed")
            .kind,
        ErrorKind::Closed
    );
    assert_eq!(
        connection.events(1).err().expect("closed").kind,
        ErrorKind::Closed
    );
}

#[test]
fn a_hangup_is_a_lost_connection_and_ends_event_streams() {
    let (connection, fake) = open_standard();
    let stream = connection.events(4).unwrap();
    fake.push(Push::Hangup);
    assert_eq!(
        connection.wait_closed(Duration::from_secs(3)),
        Some(CloseReason::Lost)
    );
    assert!(matches!(
        stream.recv_timeout(Duration::from_secs(1)),
        Err(RecvTimeoutError::Disconnected)
    ));
}

#[test]
fn bad_messages_end_the_connection_with_a_protocol_reason() {
    let (connection, fake) = open_standard();
    fake.push(Push::Text("this is not JSON".into()));
    let reason = connection
        .wait_closed(Duration::from_secs(3))
        .expect("ends");
    assert!(matches!(reason, CloseReason::Protocol(_)), "{reason:?}");

    let (connection, fake) = open_standard();
    // A response without an id cannot be routed.
    fake.push(Push::Text(r#"{"type":"response","payload":{}}"#.into()));
    let reason = connection
        .wait_closed(Duration::from_secs(3))
        .expect("ends");
    assert!(matches!(reason, CloseReason::Protocol(_)), "{reason:?}");
}

#[test]
fn a_message_that_is_too_big_is_refused_before_it_is_sent() {
    let (connection, fake) = open_standard();
    let sent = fake.requests.lock().unwrap().len();
    // The welcome allows 1 MiB; the request is larger.
    let big = "x".repeat(2 << 20);
    let error = connection
        .call("big", json!({"data": big}), CallOptions::default())
        .expect_err("refused");
    assert_eq!(error.kind, ErrorKind::LimitExceeded);
    assert_eq!(fake.requests.lock().unwrap().len(), sent);
    assert_eq!(connection.state(), ConnectionState::Ready);
}

#[test]
fn too_many_waiting_calls_are_refused() {
    let limits = Limits {
        pending_calls: 2,
        ..Limits::default()
    };
    let (connection, fake) = open_with(|_, _| Answer::Silent, limits);
    let mut waiting = Vec::new();
    for _ in 0..2 {
        let connection = connection.clone();
        waiting.push(std::thread::spawn(move || {
            connection.call(
                "quiet",
                json!({}),
                CallOptions::with_timeout(Duration::from_millis(600)),
            )
        }));
    }
    fake.wait_for("two waiting calls", || {
        fake.methods().iter().filter(|m| *m == "quiet").count() == 2
    });
    let error = connection
        .call("quiet", json!({}), CallOptions::with_timeout(SHORT))
        .expect_err("refused");
    assert_eq!(error.kind, ErrorKind::LimitExceeded);
    let _ = LimitKind::PendingCalls;
    for handle in waiting {
        assert_eq!(
            handle.join().unwrap().expect_err("timeout").kind,
            ErrorKind::Timeout
        );
    }
}

#[test]
fn a_full_queue_refuses_a_message_whole() {
    // A peer that stops reading fills the socket, then the writer queue. A message that does not fit is refused
    // whole: nothing of it is queued, so the peer never sees half of it.
    let limits = Limits {
        writer_queue_bytes: 300 * 1024,
        ..Limits::default()
    };
    let (connection, fake) = open_with(|_, _| Answer::Silent, limits);
    fake.pause_reading.store(true, Ordering::SeqCst);
    let blob = "y".repeat(200 * 1024);
    let (mut queued, mut refused) = (0, 0);
    for _ in 0..8 {
        let result = connection.call(
            "quiet",
            json!({"data": blob}),
            CallOptions::with_timeout(Duration::from_millis(30)),
        );
        match result {
            Err(error) if error.kind == ErrorKind::LimitExceeded => {
                assert!(error.message.contains("queue"), "{}", error.message);
                refused += 1;
            }
            Err(error) => {
                assert_eq!(error.kind, ErrorKind::Timeout);
                queued += 1;
            }
            Ok(_) => panic!("a silent fake answered"),
        }
    }
    assert!(refused > 0, "the queue never filled");
    assert!(queued > 0, "nothing was queued");
    // Let the peer read again: it sees exactly the messages that were queued, each whole.
    fake.pause_reading.store(false, Ordering::SeqCst);
    fake.wait_for("every queued message to arrive", || {
        fake.methods().iter().filter(|m| *m == "quiet").count() == queued
    });
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        fake.methods().iter().filter(|m| *m == "quiet").count(),
        queued
    );
    assert_eq!(connection.state(), ConnectionState::Ready);
}

#[test]
fn the_standard_answers_are_what_open_needs() {
    // A guard for the helper itself: the two calls `open` makes are answered with what it reads.
    assert!(matches!(
        std_answer("server.version", &Value::Null),
        Answer::Ok(_)
    ));
    assert!(matches!(
        std_answer("server.status", &Value::Null),
        Answer::Ok(_)
    ));
    let _ = FakeRex::standard();
}

#[test]
fn attach_remembers_the_session_and_block_calls_attach_again_on_conflict() {
    // The fake refuses block calls with `conflict` while the connection is not attached, like the real server.
    let attached = Arc::new(AtomicBool::new(false));
    let flag = attached.clone();
    let (connection, fake) = open_with(
        move |method, _| match method {
            "session.attach" => {
                flag.store(true, Ordering::SeqCst);
                Answer::Ok(
                    json!({"client_id": "client:1", "view": {"revision": 3, "session_id": "s1"}}),
                )
            }
            "com.superlogical.terminal.write" if !flag.load(Ordering::SeqCst) => Answer::Err {
                status: 409,
                code: "conflict",
                message: "the connection is not attached to the session",
            },
            "com.superlogical.terminal.write" => Answer::Ok(json!({"bytes_written": 2})),
            "always_conflict" => Answer::Err {
                status: 409,
                code: "conflict",
                message: "a limit was reached",
            },
            _ => Answer::Ok(json!({})),
        },
        Limits::default(),
    );
    let attaches = || {
        fake.methods()
            .iter()
            .filter(|m| *m == "session.attach")
            .count()
    };
    assert!(!connection.is_attached("s1"));

    // The first block call attaches by itself, once.
    let result = connection
        .block_call(
            "s1",
            "b1",
            "com.superlogical.terminal.write",
            json!({"data": "ls"}),
            CallOptions::default().mutating(),
        )
        .unwrap();
    assert_eq!(result["bytes_written"], 2);
    assert!(connection.is_attached("s1"));
    assert_eq!(attaches(), 1);
    // The block call's shape: the session and block ids beside the method's own arguments under `args`.
    let sent = fake.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(sent.0, "com.superlogical.terminal.write");
    assert_eq!(
        sent.1,
        json!({"session_id": "s1", "block_id": "b1", "args": {"data": "ls"}})
    );

    // A later call does not attach again.
    connection
        .block_call(
            "s1",
            "b1",
            "com.superlogical.terminal.write",
            json!({"data": "x"}),
            CallOptions::default().mutating(),
        )
        .unwrap();
    assert_eq!(attaches(), 1);

    // The server lost the attachment (a restored session): `conflict`, one new attach, one repeat, success.
    attached.store(false, Ordering::SeqCst);
    connection
        .block_call(
            "s1",
            "b1",
            "com.superlogical.terminal.write",
            json!({"data": "y"}),
            CallOptions::default().mutating(),
        )
        .unwrap();
    assert_eq!(attaches(), 2);

    // A conflict that attaching does not cure comes back to the caller after one repeat, not in a loop.
    let before = fake
        .methods()
        .iter()
        .filter(|m| *m == "always_conflict")
        .count();
    let error = connection
        .block_call(
            "s1",
            "b1",
            "always_conflict",
            json!({}),
            CallOptions::default(),
        )
        .expect_err("conflict");
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(
        fake.methods()
            .iter()
            .filter(|m| *m == "always_conflict")
            .count()
            - before,
        2
    );
}

#[test]
fn an_unknown_session_is_not_remembered() {
    let (connection, _fake) = open_with(
        |method, _| match method {
            "session.attach" => Answer::Err {
                status: 404,
                code: "session_not_found",
                message: "no such session",
            },
            _ => Answer::Ok(json!({})),
        },
        Limits::default(),
    );
    let error = connection
        .attach_session("ghost", CallOptions::default())
        .expect_err("not found");
    assert_eq!(error.kind, ErrorKind::NotFound);
    assert!(!connection.is_attached("ghost"));
    let error = connection
        .block_call(
            "ghost",
            "b1",
            "com.superlogical.terminal.write",
            json!({}),
            CallOptions::default(),
        )
        .expect_err("not found");
    assert_eq!(error.kind, ErrorKind::NotFound);
}

#[test]
fn bootstrap_marks_the_named_sessions_attached() {
    let (connection, fake) = open_with(
        |method, payload| match method {
            "session.bootstrap" => {
                // The fake skips ids it does not know, as the server does.
                let known: Vec<&Value> = payload["attach_session_ids"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|id| id.as_str() != Some("gone"))
                    .collect();
                let attached: Vec<Value> = known
                    .iter()
                    .map(|id| json!({"session": {"session_id": id, "label": "x"}, "view": {"revision": 1}}))
                    .collect();
                Answer::Ok(
                    json!({"client_id": "client:1", "attached_sessions": attached, "attach_all": {"sessions": []}}),
                )
            }
            _ => Answer::Ok(json!({})),
        },
        Limits::default(),
    );
    let reply = connection
        .bootstrap(
            EventScope::All,
            &["s1".to_owned(), "gone".to_owned(), "s2".to_owned()],
            CallOptions::default(),
        )
        .unwrap();
    assert_eq!(reply.payload["client_id"], "client:1");
    assert!(connection.is_attached("s1"));
    assert!(connection.is_attached("s2"));
    assert!(!connection.is_attached("gone"));
    let sent = fake.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(sent.1["event_scope"], "all");
    // `attach_all` sends the scope word too and joins no session.
    connection
        .attach_all(EventScope::Session, CallOptions::default())
        .unwrap();
    let sent = fake.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(sent.0, "session.attach_all");
    assert_eq!(sent.1["event_scope"], "session");
}

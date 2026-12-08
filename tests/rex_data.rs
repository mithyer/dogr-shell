//! Terminal attachments of the Rex adapter against a fake Rex server that serves data connections too
//! (design sections 6 and 8, decisions D12 to D15, D22 and D23).
//!
//! The fake speaks real WebSocket through `tungstenite`'s server side, so the library's client is checked against an
//! independent peer. Nothing here starts a real Rex, and every id, token and byte is made up.
#![cfg(unix)]

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use dogr_shell::rex::RexConnection;
use dogr_shell::{
    AckMode, ActionRequired, AttachMode, AttachOptions, Attachment, AutomaticOutcome, CallOptions,
    Capability, ColorScheme, DisplayFacts, EndReason, ErrorKind, Input, InputError, LimitKind,
    Limits, OwnershipOutcome, ResizeOutcome, Restore, RestoreFormat, Size, SizeClaim, StreamItem,
    Theme, Ticket,
};
use serde_json::{Value, json};

mod rexcommon;
use rexcommon::Answer;
use rexcommon::data::{
    BLOCK, DataConn, DataReply, DataStep, FakeServer, SESSION, TICKET_BYTES, drain, joined,
    message, partial_snapshot, snapshot,
};

/// How long a test waits for something that must happen.
const WAIT: Duration = Duration::from_secs(5);

/// The method of a terminal write.
const WRITE: &str = "com.superlogical.terminal.write";
/// The method of a terminal resize.
const RESIZE: &str = "com.superlogical.terminal.resize";
/// The session method that claims blocks for the calling client.
const OWN: &str = "session.own_block";
/// The session method that gives up the claim.
const DISOWN: &str = "session.disown_block";

/// The size every test attaches with.
fn size() -> Size {
    Size {
        cols: 100,
        rows: 30,
    }
}

/// Opens a connection to a fake server whose control side answers everything with the standard answers.
///
/// # Parameters
/// - `scripts`: the data connections, in the order the client dials them.
fn open(scripts: Vec<DataConn>) -> (RexConnection, FakeServer) {
    FakeServer::open(scripts, Limits::default(), |_, _| None)
}

/// Attaches to the test block with the usual deadline.
///
/// # Parameters
/// - `conn`: the connection.
/// - `options`: how to attach.
fn attach(conn: &RexConnection, options: &AttachOptions) -> Attachment {
    conn.attach_block(
        SESSION,
        BLOCK,
        size(),
        options,
        CallOptions::with_timeout(WAIT),
    )
    .expect("the attach works")
}

/// An observer's options.
fn observer() -> AttachOptions {
    AttachOptions {
        mode: AttachMode::Observe,
        ..AttachOptions::default()
    }
}

/// The HELLO a client sends with the fake's ticket.
fn hello_bytes() -> Vec<u8> {
    let mut bytes = vec![0x01];
    bytes.extend_from_slice(&TICKET_BYTES);
    bytes
}

/// A connection that sends the snapshot and then waits for the client.
///
/// # Parameters
/// - `nonce`: the channel nonce.
fn idle(nonce: u64) -> DataConn {
    DataConn::welcome(nonce, 1, vec![DataStep::Send(snapshot())])
}

/// Takes items until the first `Restore` and returns it.
///
/// # Parameters
/// - `attachment`: the stream.
fn expect_restore(attachment: &mut Attachment) -> Restore {
    match attachment.recv_timeout(WAIT) {
        Ok(StreamItem::Restore(restore)) => restore,
        other => panic!("expected the restore first, got {other:?}"),
    }
}

/// Takes items until the stream ended and returns how it ended.
///
/// # Parameters
/// - `attachment`: the stream.
fn end_reason(attachment: &mut Attachment) -> EndReason {
    match drain(attachment).pop() {
        Some(StreamItem::Ended(reason)) => reason,
        other => panic!("expected the end last, got {other:?}"),
    }
}

/// The payloads of the control requests of one method.
///
/// # Parameters
/// - `server`: the fake.
/// - `method`: the method.
fn requests(server: &FakeServer, method: &str) -> Vec<Value> {
    server.requests_of(method)
}

/// The block-call payload the library sends for a method's arguments.
///
/// # Parameters
/// - `args`: the arguments.
fn block_args(args: Value) -> Value {
    json!({"session_id": SESSION, "block_id": BLOCK, "args": args})
}

/// A control answer that makes the first call of `method` last `delay` before it is answered like the others.
///
/// # Parameters
/// - `method`: the method that is slow once.
/// - `delay`: how long.
fn slow_once(method: &'static str, delay: Duration) -> impl FnMut(&str, &Value) -> Option<Answer> {
    let mut slow = true;
    move |m, _| {
        if m == method && slow {
            slow = false;
            std::thread::sleep(delay);
        }
        None
    }
}

#[test]
fn the_handshake_sends_hello_and_reads_the_welcome() {
    let (conn, server) = open(vec![DataConn::welcome(
        7,
        1,
        vec![
            DataStep::Send(snapshot()),
            DataStep::Send(b"hello".to_vec()),
            DataStep::Close(1000, "done"),
        ],
    )]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    assert_eq!(attachment.capabilities(), [Capability::ResizeNotifications]);
    let items = joined(drain(&mut attachment));
    assert_eq!(items.len(), 3, "{items:?}");
    match &items[0] {
        StreamItem::Restore(restore) => {
            assert_eq!(
                restore.format,
                RestoreFormat::GhosttySnapshot { version: 1 }
            );
            assert_eq!(restore.bytes, snapshot());
        }
        other => panic!("expected a restore, got {other:?}"),
    }
    assert_eq!(items[1], StreamItem::Output(b"hello".to_vec()));
    assert_eq!(items[2], StreamItem::Ended(EndReason::StreamEnded));
    assert!(attachment.recv().is_none(), "nothing follows the end item");
    // The HELLO carries the ticket's bytes, and the control side was asked for the stream exactly once.
    assert_eq!(server.data.record(0).first, hello_bytes());
    assert_eq!(server.requests_of("session.attach").len(), 1);
    assert_eq!(
        requests(&server, "data.connect"),
        vec![json!({
            "session_id": SESSION, "block_id": BLOCK,
            "data_ref_id": "terminal", "subprotocol": "rex.data.terminal.v1",
        })]
    );
}

#[test]
fn attach_sends_the_size_before_asking_for_the_stream() {
    let (conn, server) = open(vec![idle(7)]);
    let options = AttachOptions {
        display: DisplayFacts {
            cell_px: Some((8, 16)),
            ..DisplayFacts::default()
        },
        ..AttachOptions::default()
    };
    let mut attachment = attach(&conn, &options);
    expect_restore(&mut attachment);
    let order: Vec<String> = server
        .control
        .methods()
        .into_iter()
        .filter(|m| ["session.attach", RESIZE, "data.connect"].contains(&m.as_str()))
        .collect();
    assert_eq!(order, ["session.attach", RESIZE, "data.connect"]);
    assert_eq!(
        requests(&server, RESIZE),
        vec![block_args(json!({
            "columns": 100, "rows": 30, "cell_width_px": 8, "cell_height_px": 16,
        }))]
    );
}

#[test]
fn a_size_without_columns_or_rows_is_refused_before_anything_is_sent() {
    let (conn, server) = open(vec![idle(7)]);
    for bad in [Size { cols: 0, rows: 30 }, Size { cols: 100, rows: 0 }] {
        let error = conn
            .attach_block(
                SESSION,
                BLOCK,
                bad,
                &AttachOptions::default(),
                CallOptions::with_timeout(WAIT),
            )
            .err()
            .expect("a size of zero is refused");
        assert_eq!(error.kind, ErrorKind::Protocol);
        assert_eq!(error.action, Some(ActionRequired::InvalidInput));
    }
    let methods = server.control.methods();
    for sent in ["session.attach", RESIZE, "data.connect"] {
        assert!(!methods.iter().any(|m| m == sent), "{sent} was sent");
    }
}

#[test]
fn a_reject_is_an_error() {
    // The reason byte decides the kind (Rex's "Handshake Messages" table).
    for (reason, kind) in [
        (1u8, ErrorKind::NotFound),
        (2, ErrorKind::Conflict),
        (4, ErrorKind::LimitExceeded),
        (7, ErrorKind::Unsupported),
    ] {
        let (conn, _server) = open(vec![DataConn {
            reply: DataReply::Reject(reason),
            steps: vec![],
        }]);
        let error = conn
            .attach_block(
                SESSION,
                BLOCK,
                size(),
                &AttachOptions::default(),
                CallOptions::with_timeout(WAIT),
            )
            .err()
            .expect("a REJECT is an error");
        assert_eq!(error.kind, kind, "reason {reason}");
        assert_eq!(error.backend_code, Some(i64::from(reason)));
    }
}

#[test]
fn a_ticket_that_is_not_a_ticket_is_a_protocol_error() {
    let (conn, server) = FakeServer::open(vec![], Limits::default(), |method, _| {
        (method == "data.connect")
            .then(|| Answer::Ok(json!({"ticket": "short", "expires_in_ms": 1000})))
    });
    let error = conn
        .attach_block(
            SESSION,
            BLOCK,
            size(),
            &AttachOptions::default(),
            CallOptions::with_timeout(WAIT),
        )
        .err()
        .expect("a bad ticket is an error");
    assert_eq!(error.kind, ErrorKind::Protocol);
    // No data connection was dialed for it.
    assert!(server.data.records.lock().unwrap().is_empty());
}

#[test]
fn a_server_that_cannot_be_reached_is_unreachable() {
    // No data connection is scripted, so the fake refuses the dial.
    let (conn, _server) = open(vec![]);
    let error = conn
        .attach_block(
            SESSION,
            BLOCK,
            size(),
            &AttachOptions::default(),
            CallOptions::with_timeout(WAIT),
        )
        .err()
        .expect("the dial fails");
    assert_eq!(error.kind, ErrorKind::Transport);
    assert_eq!(error.action, Some(ActionRequired::Unreachable));
}

#[test]
fn a_silent_server_times_out() {
    let (conn, _server) = open(vec![DataConn {
        reply: DataReply::Silent,
        steps: vec![],
    }]);
    let started = Instant::now();
    let error = conn
        .attach_block(
            SESSION,
            BLOCK,
            size(),
            &AttachOptions::default(),
            CallOptions::with_timeout(Duration::from_millis(400)),
        )
        .err()
        .expect("no WELCOME is an error");
    assert_eq!(error.kind, ErrorKind::Timeout);
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn output_resize_and_the_end_arrive_in_order() {
    let nonce = 9;
    let (conn, _server) = open(vec![DataConn::welcome(
        nonce,
        1,
        vec![
            DataStep::Send(snapshot()),
            DataStep::Send(message(
                nonce,
                r#"{"type":"resize","cols":100,"rows":30,"cell_width_px":8,"cell_height_px":16}"#,
            )),
            DataStep::Send(message(
                nonce,
                r##"{"type":"theme","background":"#000000","scheme":"dark"}"##,
            )),
            DataStep::Send(b"$ ls\r\n".to_vec()),
            DataStep::Send(message(nonce, r#"{"type":"child_exited","exit_code":0}"#)),
            DataStep::Close(1000, "done"),
        ],
    )]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    let items = joined(drain(&mut attachment));
    assert_eq!(items.len(), 6, "{items:?}");
    assert!(matches!(items[0], StreamItem::Restore(_)));
    assert_eq!(
        items[1],
        StreamItem::Resize {
            cols: 100,
            rows: 30,
            cell_px: Some((8, 16)),
        }
    );
    assert_eq!(
        items[2],
        StreamItem::Theme(Theme {
            background: Some([0, 0, 0]),
            scheme: Some(ColorScheme::Dark),
            ..Theme::default()
        })
    );
    assert_eq!(items[3], StreamItem::Output(b"$ ls\r\n".to_vec()));
    assert_eq!(
        items[4],
        StreamItem::Exited {
            exit_code: Some(0),
            signal: None,
        }
    );
    assert_eq!(items[5], StreamItem::Ended(EndReason::StreamEnded));
    assert!(attachment.recv().is_none());
}

/// A script of `count` messages of 8 KiB each, whose bytes cycle through the letters by message.
///
/// # Parameters
/// - `count`: how many messages.
fn burst(count: usize) -> (Vec<DataStep>, Vec<u8>) {
    let mut steps = vec![DataStep::Send(snapshot())];
    let mut all = Vec::new();
    for i in 0..count {
        let chunk = vec![b'a' + (i % 26) as u8; 8192];
        all.extend_from_slice(&chunk);
        steps.push(DataStep::Send(chunk));
    }
    steps.push(DataStep::Close(1000, "done"));
    (steps, all)
}

/// Takes items until the end, acknowledging output as the consumer's parser would.
///
/// # Parameters
/// - `attachment`: the stream.
/// - `acknowledge`: whether to call `acknowledge` for every output item.
///
/// # Returns
/// The output bytes and the reason the stream ended.
fn consume(attachment: &mut Attachment, acknowledge: bool) -> (Vec<u8>, EndReason) {
    let mut got = Vec::new();
    loop {
        match attachment.recv_timeout(WAIT) {
            Ok(StreamItem::Output(bytes)) => {
                if acknowledge {
                    attachment.handle().acknowledge(bytes.len());
                }
                got.extend(bytes);
            }
            Ok(StreamItem::Ended(reason)) => return (got, reason),
            Ok(_) => {}
            Err(error) => panic!("the stream stopped without an end: {error:?}"),
        }
    }
}

#[test]
fn a_burst_flows_when_taken() {
    let (steps, expected) = burst(200);
    let (conn, _server) = open(vec![DataConn::welcome(7, 1, steps)]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    let (got, reason) = consume(&mut attachment, false);
    assert_eq!(reason, EndReason::StreamEnded);
    assert_eq!(got.len(), expected.len());
    assert!(got == expected, "the bytes arrived out of order");
}

#[test]
fn output_is_held_back_until_acknowledged() {
    let budget = 256 * 1024;
    let (steps, expected) = burst(200);
    let (conn, server) = open(vec![DataConn::welcome(7, 1, steps)]);
    let options = AttachOptions {
        ack: AckMode::Explicit,
        ..AttachOptions::default()
    };
    let mut attachment = attach(&conn, &options);
    let handle = attachment.handle().clone();
    // The queue fills up to the budget and stops: the pump stops reading, the sockets fill, and the server blocks.
    server.wait_for("the budget to fill", || handle.in_flight() >= budget);
    std::thread::sleep(Duration::from_millis(300));
    let held = handle.in_flight();
    let sent = server.data.sent.load(Ordering::SeqCst);
    assert!((budget..=budget + 8192).contains(&held), "in flight {held}");
    assert!(sent < 200, "the server sent {sent} messages at once");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(handle.in_flight(), held, "nothing more is read");
    assert_eq!(server.data.sent.load(Ordering::SeqCst), sent);
    // Acknowledging as the bytes are used lets the rest through, in order.
    let (got, reason) = consume(&mut attachment, true);
    assert_eq!(reason, EndReason::StreamEnded);
    assert!(got == expected, "the bytes arrived out of order");
    assert_eq!(handle.in_flight(), 0);
}

#[test]
fn a_dropped_line_is_resumed_with_the_exact_count() {
    let snapshot_len = snapshot().len() as u64;
    let (conn, server) = open(vec![
        DataConn::welcome(
            9,
            0xA,
            vec![
                DataStep::Send(snapshot()),
                DataStep::Send(b"abc".to_vec()),
                DataStep::Hangup,
            ],
        ),
        DataConn::welcome(
            9,
            0xB,
            vec![
                DataStep::Send(b"def".to_vec()),
                DataStep::Close(1000, "done"),
            ],
        ),
    ]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    let items = joined(drain(&mut attachment));
    assert_eq!(items.len(), 3, "{items:?}");
    assert!(matches!(items[0], StreamItem::Restore(_)));
    assert_eq!(items[1], StreamItem::Output(b"abcdef".to_vec()));
    assert_eq!(items[2], StreamItem::Ended(EndReason::StreamEnded));
    // The RESUME carries the latest token and the count of every stream byte used, the snapshot's included.
    let mut resume = vec![0x02];
    resume.extend_from_slice(&[0xA; 16]);
    resume.extend_from_slice(&(snapshot_len + 3).to_le_bytes());
    assert_eq!(server.data.record(1).first, resume);
    // A resume asks the control side for nothing.
    assert_eq!(server.requests_of("data.connect").len(), 1);
}

#[test]
fn a_keepalive_close_is_resumed_and_a_second_resume_uses_the_new_token() {
    let (conn, server) = open(vec![
        DataConn::welcome(
            9,
            0xA,
            vec![
                DataStep::Send(snapshot()),
                DataStep::Close(1001, "keepalive timeout"),
            ],
        ),
        DataConn::welcome(9, 0xB, vec![DataStep::Hangup]),
        DataConn::welcome(
            9,
            0xC,
            vec![DataStep::Send(b"z".to_vec()), DataStep::Close(1000, "done")],
        ),
    ]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    let items = joined(drain(&mut attachment));
    assert_eq!(
        items.last(),
        Some(&StreamItem::Ended(EndReason::StreamEnded))
    );
    assert_eq!(items[1], StreamItem::Output(b"z".to_vec()));
    assert_eq!(
        &server.data.record(1).first[..17],
        &{
            let mut first = vec![0x02];
            first.extend_from_slice(&[0xA; 16]);
            first
        }[..]
    );
    // The third connection continues with the token of the second WELCOME.
    assert_eq!(&server.data.record(2).first[1..17], &[0xB; 16]);
}

#[test]
fn a_stream_that_cannot_be_resumed_is_lost() {
    // The server refuses the RESUME.
    let (conn, _server) = open(vec![
        DataConn::welcome(9, 1, vec![DataStep::Send(snapshot()), DataStep::Hangup]),
        DataConn {
            reply: DataReply::Reject(1),
            steps: vec![],
        },
    ]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    assert_eq!(end_reason(&mut attachment), EndReason::Lost);
    let note = attachment.end_note().expect("a note says why");
    assert!(note.contains("could not be resumed"), "{note}");
}

#[test]
fn a_stream_that_is_not_back_in_time_is_lost() {
    // The WELCOME keeps the stream for half a second, and no further connection is scripted: every dial is refused.
    let (conn, _server) = open(vec![DataConn {
        reply: DataReply::Welcome {
            token: [1; 16],
            keep_ms: 500,
            nonce: 9,
        },
        steps: vec![DataStep::Send(snapshot()), DataStep::Hangup],
    }]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    let started = Instant::now();
    assert_eq!(end_reason(&mut attachment), EndReason::Lost);
    assert!(started.elapsed() < Duration::from_secs(4));
    let note = attachment.end_note().expect("a note says why");
    assert!(note.contains("in time"), "{note}");
}

#[test]
fn a_channel_nonce_that_changes_across_a_resume_is_a_protocol_error() {
    let (conn, _server) = open(vec![
        DataConn::welcome(9, 1, vec![DataStep::Send(snapshot()), DataStep::Hangup]),
        DataConn::welcome(10, 2, vec![]),
    ]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    assert!(matches!(
        end_reason(&mut attachment),
        EndReason::Protocol(_)
    ));
}

#[test]
fn the_documented_close_codes_end_the_stream_as_the_table_says() {
    let cases: [(u16, &'static str, EndReason, bool); 6] = [
        (4000, "block closed", EndReason::Closed, false),
        (1013, "slow consumer", EndReason::Overrun, false),
        (
            1008,
            "no provider",
            EndReason::Protocol("the server has no data provider for this stream".into()),
            false,
        ),
        (1011, "provider failed", EndReason::Lost, true),
        (1001, "server going away", EndReason::Lost, true),
        (4999, "who knows", EndReason::Lost, true),
    ];
    for (code, reason, expected, has_note) in cases {
        let (conn, _server) = open(vec![DataConn::welcome(
            9,
            1,
            vec![DataStep::Send(snapshot()), DataStep::Close(code, reason)],
        )]);
        let mut attachment = attach(&conn, &AttachOptions::default());
        assert_eq!(end_reason(&mut attachment), expected, "close {code}");
        assert_eq!(attachment.end_note().is_some(), has_note, "close {code}");
    }
}

#[test]
fn a_snapshot_that_never_finishes_is_limited() {
    let limits = Limits {
        snapshot_wait: Duration::from_millis(200),
        ..Limits::default()
    };
    let (conn, server) = FakeServer::open(
        vec![DataConn::welcome(
            9,
            1,
            vec![DataStep::Send(partial_snapshot())],
        )],
        limits,
        |_, _| None,
    );
    let mut attachment = attach(&conn, &AttachOptions::default());
    assert_eq!(
        end_reason(&mut attachment),
        EndReason::LimitExceeded(LimitKind::Snapshot)
    );
    // The client says goodbye properly, so the server does not keep the stream for a resume.
    server.wait_for("the client's close", || {
        server.data.record(0).client_close.is_some()
    });
    assert_eq!(server.data.record(0).client_close, Some(1000));
}

#[test]
fn a_text_message_on_a_data_stream_is_a_protocol_error() {
    let (conn, _server) = open(vec![DataConn::welcome(
        9,
        1,
        vec![DataStep::Send(snapshot()), DataStep::Text("hi".into())],
    )]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    assert!(matches!(
        end_reason(&mut attachment),
        EndReason::Protocol(_)
    ));
}

#[test]
fn detach_closes_the_stream_with_1000() {
    let (conn, server) = open(vec![idle(7)]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    expect_restore(&mut attachment);
    attachment.handle().detach();
    assert_eq!(end_reason(&mut attachment), EndReason::Detached);
    assert!(attachment.recv().is_none());
    server.wait_for("the client's close", || {
        server.data.record(0).client_close.is_some()
    });
    assert_eq!(server.data.record(0).client_close, Some(1000));
}

#[test]
fn dropping_the_attachment_closes_the_stream_with_1000() {
    let (conn, server) = open(vec![idle(7)]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    expect_restore(&mut attachment);
    drop(attachment);
    server.wait_for("the client's close", || {
        server.data.record(0).client_close.is_some()
    });
    assert_eq!(server.data.record(0).client_close, Some(1000));
}

#[test]
fn an_observer_changes_nothing() {
    let (conn, server) = open(vec![idle(7)]);
    let mut attachment = attach(&conn, &observer());
    expect_restore(&mut attachment);
    let handle = attachment.handle();
    assert!(matches!(
        handle.send(Input::Bytes(b"x".to_vec())),
        Err(InputError::Unsupported(_))
    ));
    assert!(matches!(
        handle.send(Input::Paste {
            text: "x".into(),
            bracketed_hint: false,
        }),
        Err(InputError::Unsupported(_))
    ));
    assert_eq!(handle.resize(120, 40), Ok(ResizeOutcome::Unsupported));
    assert!(matches!(
        handle.set_focus(true),
        Err(InputError::Unsupported(_))
    ));
    assert_eq!(
        handle.send_automatic(b"\x1b[?1;2c"),
        Ok(AutomaticOutcome::Suppressed)
    );
    // The control side saw the attach and the stream request and nothing that changes the terminal.
    let methods = server.control.methods();
    assert!(methods.iter().any(|m| m == "data.connect"));
    for forbidden in [WRITE, RESIZE, "block.event"] {
        assert!(!methods.iter().any(|m| m == forbidden), "{forbidden} sent");
    }
}

#[test]
fn an_observer_cannot_claim_the_size() {
    let (conn, server) = open(vec![idle(7)]);
    let mut attachment = attach(&conn, &observer());
    expect_restore(&mut attachment);
    let handle = attachment.handle();
    for claim in [SizeClaim::Take, SizeClaim::Request] {
        assert_eq!(handle.claim_size(claim), Ok(OwnershipOutcome::Unsupported));
    }
    assert_eq!(handle.release_size(), Ok(OwnershipOutcome::Unsupported));
    // An observer's refusals are not counted as rejected inputs, like its refused resize.
    assert_eq!(handle.counters().inputs_rejected, 0);
    let methods = server.control.methods();
    for forbidden in [OWN, DISOWN] {
        assert!(!methods.iter().any(|m| m == forbidden), "{forbidden} sent");
    }
}

#[test]
fn a_size_claim_is_an_ordered_call() {
    let (conn, server) = FakeServer::open(
        vec![idle(7)],
        Limits::default(),
        slow_once(WRITE, Duration::from_millis(300)),
    );
    let mut attachment = attach(&conn, &AttachOptions::default());
    expect_restore(&mut attachment);
    let handle = attachment.handle();
    // The slow write keeps the executor busy, so everything below is queued behind it and must keep its order: the
    // resize after the claim is the owner's, and the two resizes around the claim are not merged into one.
    handle.send(Input::Bytes(b"a".to_vec())).unwrap();
    server.wait_for("the write", || requests(&server, WRITE).len() == 1);
    assert_eq!(handle.resize(110, 35), Ok(ResizeOutcome::Accepted));
    assert_eq!(
        handle.claim_size(SizeClaim::Take),
        Ok(OwnershipOutcome::Accepted)
    );
    assert_eq!(handle.resize(120, 40), Ok(ResizeOutcome::Accepted));
    assert_eq!(handle.release_size(), Ok(OwnershipOutcome::Accepted));
    assert_eq!(
        handle.claim_size(SizeClaim::Request),
        Ok(OwnershipOutcome::Accepted)
    );
    server.wait_for("the last claim", || requests(&server, OWN).len() == 2);
    let order: Vec<String> = server
        .control
        .methods()
        .into_iter()
        .filter(|m| [WRITE, RESIZE, OWN, DISOWN].contains(&m.as_str()))
        .collect();
    assert_eq!(
        order,
        [RESIZE, WRITE, RESIZE, OWN, RESIZE, DISOWN, OWN],
        "the calls keep the order of the requests"
    );
    assert_eq!(
        requests(&server, OWN),
        vec![
            json!({"session_id": SESSION, "block_ids": [BLOCK], "mode": "take"}),
            json!({"session_id": SESSION, "block_ids": [BLOCK], "mode": "request"}),
        ]
    );
    // The release has no mode.
    assert_eq!(
        requests(&server, DISOWN),
        vec![json!({"session_id": SESSION, "block_ids": [BLOCK]})]
    );
    // Both sizes went out, and so did the first one that the attach sent.
    assert_eq!(
        requests(&server, RESIZE),
        vec![
            block_args(json!({"columns": 100, "rows": 30})),
            block_args(json!({"columns": 110, "rows": 35})),
            block_args(json!({"columns": 120, "rows": 40})),
        ]
    );
}

#[test]
fn a_refused_claim_changes_nothing_else() {
    // A claim has no ticket: when the server refuses it the stream goes on and later input still works.
    let (conn, server) = FakeServer::open(vec![idle(7)], Limits::default(), |method, _| {
        (method == OWN).then_some(Answer::Err {
            status: 400,
            code: "bad_request",
            message: "not a block of the session",
        })
    });
    let mut attachment = attach(&conn, &AttachOptions::default());
    expect_restore(&mut attachment);
    let handle = attachment.handle();
    assert_eq!(
        handle.claim_size(SizeClaim::Take),
        Ok(OwnershipOutcome::Accepted)
    );
    handle.send(Input::Bytes(b"z".to_vec())).unwrap();
    server.wait_for("the write", || !requests(&server, WRITE).is_empty());
    assert_eq!(requests(&server, OWN).len(), 1);
    assert_eq!(handle.counters().inputs_rejected, 0);
}

#[test]
fn input_after_the_end_says_why() {
    let (conn, _server) = open(vec![DataConn::welcome(
        9,
        1,
        vec![DataStep::Send(snapshot()), DataStep::Close(1000, "done")],
    )]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    assert_eq!(end_reason(&mut attachment), EndReason::StreamEnded);
    let handle = attachment.handle();
    assert_eq!(
        handle.send(Input::Bytes(b"x".to_vec())),
        Err(InputError::Ended(EndReason::StreamEnded))
    );
    assert_eq!(
        handle.resize(80, 24),
        Err(InputError::Ended(EndReason::StreamEnded))
    );
    assert_eq!(
        handle.set_focus(true),
        Err(InputError::Ended(EndReason::StreamEnded))
    );
}

#[test]
fn typed_text_is_written_in_order() {
    let (conn, server) = open(vec![idle(7)]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    expect_restore(&mut attachment);
    let handle = attachment.handle();
    let first = handle.send(Input::Bytes("é".as_bytes().to_vec())).unwrap();
    assert_eq!(first, Ticket(1));
    server.wait_for("the write", || !requests(&server, WRITE).is_empty());
    assert_eq!(
        requests(&server, WRITE),
        vec![block_args(json!({"data": "é"}))]
    );
}

#[test]
fn typed_text_is_merged_into_one_write() {
    // The first write takes a while; the text typed meanwhile waits in the queue and goes as one call.
    let (conn, server) = FakeServer::open(
        vec![idle(7)],
        Limits::default(),
        slow_once(WRITE, Duration::from_millis(300)),
    );
    let mut attachment = attach(&conn, &AttachOptions::default());
    expect_restore(&mut attachment);
    let handle = attachment.handle();
    assert_eq!(handle.send(Input::Bytes(b"a".to_vec())), Ok(Ticket(1)));
    server.wait_for("the first write", || requests(&server, WRITE).len() == 1);
    for (i, letter) in ["b", "c", "d"].into_iter().enumerate() {
        assert_eq!(
            handle.send(Input::Bytes(letter.as_bytes().to_vec())),
            Ok(Ticket(2 + i as u64))
        );
    }
    server.wait_for("the merged write", || requests(&server, WRITE).len() == 2);
    assert_eq!(
        requests(&server, WRITE),
        vec![
            block_args(json!({"data": "a"})),
            block_args(json!({"data": "bcd"})),
        ]
    );
}

#[test]
fn input_that_is_not_utf8_is_refused() {
    let (conn, server) = open(vec![idle(7)]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    expect_restore(&mut attachment);
    let handle = attachment.handle();
    assert!(matches!(
        handle.send(Input::Bytes(vec![0xFF, 0xFE])),
        Err(InputError::Unsupported(_))
    ));
    assert_eq!(handle.counters().inputs_rejected, 1);
    // A valid text still goes, and the refused bytes never did.
    assert_eq!(handle.send(Input::Bytes(b"ok".to_vec())), Ok(Ticket(1)));
    server.wait_for("the write", || !requests(&server, WRITE).is_empty());
    assert_eq!(
        requests(&server, WRITE),
        vec![block_args(json!({"data": "ok"}))]
    );
}

#[test]
fn a_paste_is_a_block_event() {
    let (conn, server) = open(vec![idle(7)]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    expect_restore(&mut attachment);
    let ticket = attachment
        .handle()
        .send(Input::Paste {
            text: "line1\nline2".into(),
            bracketed_hint: true,
        })
        .unwrap();
    assert_eq!(ticket, Ticket(1));
    server.wait_for("the paste", || !requests(&server, "block.event").is_empty());
    assert_eq!(
        requests(&server, "block.event"),
        vec![json!({
            "session_id": SESSION, "block_id": BLOCK,
            "event": {"type": "paste", "payload": {"text": "line1\nline2"}},
        })]
    );
    // A paste is not typing: no write was made.
    assert!(requests(&server, WRITE).is_empty());
}

#[test]
fn focus_is_a_block_event() {
    let (conn, server) = open(vec![idle(7)]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    expect_restore(&mut attachment);
    let handle = attachment.handle();
    handle.set_focus(true).unwrap();
    handle.set_focus(false).unwrap();
    server.wait_for("two focus events", || {
        requests(&server, "block.event").len() == 2
    });
    let events: Vec<Value> = requests(&server, "block.event")
        .into_iter()
        .map(|payload| payload["event"].clone())
        .collect();
    assert_eq!(
        events,
        vec![
            json!({"type": "focus", "payload": {"action": "in"}}),
            json!({"type": "focus", "payload": {"action": "out"}}),
        ]
    );
}

#[test]
fn a_failed_write_comes_back_as_input_failed() {
    let (conn, _server) = FakeServer::open(vec![idle(7)], Limits::default(), |method, _| {
        (method == WRITE).then_some(Answer::Err {
            status: 404,
            code: "not_found",
            message: "no such block",
        })
    });
    let mut attachment = attach(&conn, &AttachOptions::default());
    expect_restore(&mut attachment);
    let ticket = attachment
        .handle()
        .send(Input::Bytes(b"x".to_vec()))
        .unwrap();
    match attachment.recv_timeout(WAIT) {
        Ok(StreamItem::InputFailed {
            ticket: failed,
            error,
        }) => {
            assert_eq!(failed, ticket);
            assert_eq!(error, InputError::Ended(EndReason::Closed));
        }
        other => panic!("expected the failure, got {other:?}"),
    }
}

#[test]
fn a_write_without_a_reply_is_an_unknown_outcome() {
    let limits = Limits {
        call_timeout: Duration::from_millis(250),
        ..Limits::default()
    };
    let (conn, _server) = FakeServer::open(vec![idle(7)], limits, |method, _| {
        (method == WRITE).then_some(Answer::Silent)
    });
    let mut attachment = attach(&conn, &AttachOptions::default());
    expect_restore(&mut attachment);
    let ticket = attachment
        .handle()
        .send(Input::Bytes(b"x".to_vec()))
        .unwrap();
    match attachment.recv_timeout(WAIT) {
        Ok(StreamItem::InputFailed {
            ticket: failed,
            error,
        }) => {
            assert_eq!(failed, ticket);
            // The request may have been applied, so it is never repeated and the caller is told so.
            assert_eq!(error, InputError::OutcomeUnknown);
        }
        other => panic!("expected the failure, got {other:?}"),
    }
}

#[test]
fn a_run_of_resizes_is_one_call() {
    let (conn, server) = FakeServer::open(
        vec![idle(7)],
        Limits::default(),
        slow_once(WRITE, Duration::from_millis(300)),
    );
    let mut attachment = attach(&conn, &AttachOptions::default());
    expect_restore(&mut attachment);
    let handle = attachment.handle();
    // The slow write keeps the executor busy while the resizes queue up behind it.
    handle.send(Input::Bytes(b"a".to_vec())).unwrap();
    server.wait_for("the write", || requests(&server, WRITE).len() == 1);
    for (cols, rows) in [(110, 35), (120, 40), (130, 45)] {
        assert_eq!(handle.resize(cols, rows), Ok(ResizeOutcome::Accepted));
    }
    server.wait_for("the merged resize", || requests(&server, RESIZE).len() == 2);
    // Give a wrongly separate call the time to show up.
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        requests(&server, RESIZE),
        vec![
            block_args(json!({"columns": 100, "rows": 30})),
            block_args(json!({"columns": 130, "rows": 45})),
        ]
    );
}

#[test]
fn a_new_cell_size_is_sent_with_the_size() {
    let (conn, server) = open(vec![idle(7)]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    expect_restore(&mut attachment);
    let handle = attachment.handle();
    let facts = DisplayFacts {
        cell_px: Some((9, 18)),
        ..DisplayFacts::default()
    };
    handle.set_display_facts(&facts).unwrap();
    server.wait_for("the new cell size", || requests(&server, RESIZE).len() == 2);
    // The same facts again change nothing. A write behind them proves the executor went past that point.
    handle.set_display_facts(&facts).unwrap();
    handle.send(Input::Bytes(b"z".to_vec())).unwrap();
    server.wait_for("the write", || !requests(&server, WRITE).is_empty());
    assert_eq!(
        requests(&server, RESIZE),
        vec![
            block_args(json!({"columns": 100, "rows": 30})),
            block_args(json!({
                "columns": 100, "rows": 30, "cell_width_px": 9, "cell_height_px": 18,
            })),
        ]
    );
}

#[test]
fn automatic_replies_are_dropped_on_purpose() {
    // Rex answers a program's queries itself (D23), so the library never types them.
    let (conn, server) = open(vec![idle(7)]);
    let mut attachment = attach(&conn, &AttachOptions::default());
    expect_restore(&mut attachment);
    let handle = attachment.handle();
    assert_eq!(
        handle.send_automatic(b"\x1b[?1;2c"),
        Ok(AutomaticOutcome::Suppressed)
    );
    assert_eq!(handle.counters().automatic_suppressed, 1);
    handle.send(Input::Bytes(b"x".to_vec())).unwrap();
    server.wait_for("the write", || !requests(&server, WRITE).is_empty());
    assert_eq!(
        requests(&server, WRITE),
        vec![block_args(json!({"data": "x"}))]
    );
}

#[test]
fn generations_rise_with_every_attachment() {
    let (conn, _server) = open(vec![idle(7), idle(8)]);
    let first = attach(&conn, &AttachOptions::default());
    let first_generation = first.generation();
    drop(first);
    let second = attach(&conn, &AttachOptions::default());
    assert!(second.generation() > first_generation);
}

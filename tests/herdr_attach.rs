//! Attachments to a herdr-core terminal against a fake core (design section 6, decisions D12 to D15).
//!
//! The fake core is a thread at the other end of a socket pair that speaks the real framing. Nothing here starts a
//! real herdr-core, and every name and id is made up.
#![cfg(unix)]
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use dogr_shell::herdr::Connection;
use dogr_shell::herdr::frame::{Frame, kind};
use dogr_shell::{
    AckMode, AttachMode, AttachOptions, Attachment, AutomaticOutcome, CallOptions, Capability,
    ConnectionId, DisplayFacts, EndReason, ErrorKind, Input, InputError, Limits, MachineId,
    OwnershipOutcome, PaneId, ResizeOutcome, ScopedMachineId, Size, SizeClaim, StreamItem, Ticket,
};
use serde_json::{Value, json};

mod common;
use common::{connect, connect_with, std_hello};

/// How long a test waits for something that must happen.
const WAIT: Duration = Duration::from_secs(5);

/// A pane id like the one the watch makes for `box/t7`.
fn pane() -> PaneId {
    PaneId::new(
        ScopedMachineId::new(ConnectionId::new("c1"), MachineId::new("m1")),
        "box/t7",
    )
}

/// The size every test attaches with.
fn size() -> Size {
    Size {
        cols: 100,
        rows: 30,
    }
}

/// Attaches with these options and the usual deadline.
///
/// * `conn` - the connection.
/// * `options` - how to attach.
fn attach(conn: &Connection, options: &AttachOptions) -> Attachment {
    conn.attach(&pane(), size(), options, CallOptions::with_timeout(WAIT))
        .expect("the attach works")
}

/// An observer's options.
fn observer() -> AttachOptions {
    AttachOptions {
        mode: AttachMode::Observe,
        ..AttachOptions::default()
    }
}

/// Takes the next frame the fake core forwarded.
///
/// * `frames` - the forwarded frames.
fn next(frames: &Receiver<Frame>) -> Frame {
    frames.recv_timeout(WAIT).expect("a frame")
}

/// Takes items until the stream ends and returns them all, the `Ended` item last.
///
/// * `attachment` - the attachment to read.
fn until_ended(attachment: &mut Attachment) -> Vec<StreamItem> {
    let mut items = Vec::new();
    loop {
        let item = attachment.recv_timeout(WAIT).expect("an item");
        let over = matches!(item, StreamItem::Ended(_));
        items.push(item);
        if over {
            return items;
        }
    }
}

/// The request carries the size, the history and the display facts, and the calls keep their order on the wire.
// TEST:herdr_attach[attach_sends_the_size_history_and_display_facts]
#[test]
fn attach_sends_the_size_history_and_display_facts() {
    let (params_tx, params_rx) = mpsc::channel();
    let (frames_tx, frames) = mpsc::channel();
    let (conn, core) = connect(move |core| {
        core.handshake();
        let (id, method, params) = core.request();
        params_tx.send((method, params)).unwrap();
        core.attach_reply(id, 3);
        while let Some(frame) = core.next_frame() {
            if frames_tx.send(frame).is_err() {
                break;
            }
        }
    });
    let options = AttachOptions {
        history_lines: 2000,
        extra_credit: 1 << 20,
        ack: AckMode::Explicit,
        display: DisplayFacts {
            fg: Some([255, 255, 255]),
            bg: Some([0, 0, 0]),
            cursor: None,
            cell_px: Some((9, 18)),
        },
        ..AttachOptions::default()
    };
    let attachment = attach(&conn, &options);
    let (method, params) = params_rx.recv_timeout(WAIT).unwrap();
    assert_eq!(method, "terminal.attach");
    assert_eq!(
        params,
        json!({
            "terminal": "box/t7", "observe": false, "resize_notifications": false, "history": 2000,
            "cols": 100, "rows": 30,
            "display": {"fg": "#ffffff", "bg": "#000000", "cell": [9, 18]},
        })
    );
    // The core confirmed automatic input; a controller does not ask for resize notices.
    assert_eq!(attachment.capabilities(), &[Capability::AutomaticReplies]);
    assert!(attachment.generation() > 0);

    let credit = next(&frames);
    assert_eq!((credit.channel, credit.kind), (3, kind::CREDIT));
    assert_eq!(credit.payload, (1u32 << 20).to_le_bytes());

    let handle = attachment.handle().clone();
    assert_eq!(handle.send(Input::Bytes(b"ls\r".to_vec())), Ok(Ticket(1)));
    assert_eq!(handle.send(Input::Bytes(b"x".to_vec())), Ok(Ticket(2)));
    assert_eq!(
        handle.send_automatic(b"\x1b[0n"),
        Ok(AutomaticOutcome::Queued)
    );
    assert_eq!(handle.resize(120, 40), Ok(ResizeOutcome::Accepted));
    assert_eq!(handle.set_focus(true), Ok(()));
    assert_eq!(
        handle.set_display_facts(&DisplayFacts {
            bg: Some([1, 2, 3]),
            ..DisplayFacts::default()
        }),
        Ok(())
    );
    let expected: [(u8, &[u8]); 6] = [
        (kind::DATA, b"ls\r"),
        (kind::DATA, b"x"),
        (kind::AUTOMATIC_INPUT, b"\x1b[0n"),
        (kind::RESIZE, &[120, 0, 40, 0]),
        (kind::FOCUS, &[1]),
        (kind::FACTS, br##"{"bg":"#010203"}"##),
    ];
    for (frame_kind, payload) in expected {
        let frame = next(&frames);
        assert_eq!((frame.channel, frame.kind), (3, frame_kind));
        assert_eq!(frame.payload, payload);
    }
    assert_eq!(handle.counters().automatic_queued, 1);
    drop(attachment);
    let close = next(&frames);
    assert_eq!((close.channel, close.kind), (3, kind::CLOSE));
    conn.close();
    core.join().unwrap();
}

/// An observer asks to watch only, never sends, and says so for every call that could change the terminal.
// TEST:herdr_attach[an_observer_changes_nothing]
#[test]
fn an_observer_changes_nothing() {
    let (params_tx, params_rx) = mpsc::channel();
    let (frames_tx, frames) = mpsc::channel();
    let (conn, core) = connect(move |core| {
        core.handshake();
        let (id, _, params) = core.request();
        params_tx.send(params).unwrap();
        core.reply(
            id,
            json!({"channel": 3, "terminal": {"id": "t1"}, "automatic_input": true, "resize_notifications": true}),
        );
        while let Some(frame) = core.next_frame() {
            if frames_tx.send(frame).is_err() {
                break;
            }
        }
    });
    let attachment = attach(&conn, &observer());
    let params = params_rx.recv_timeout(WAIT).unwrap();
    assert_eq!(params["observe"], true);
    assert_eq!(params["resize_notifications"], true);
    // An observer's replies never reach the program, so it does not claim to send them.
    assert_eq!(
        attachment.capabilities(),
        &[Capability::ResizeNotifications]
    );
    assert_eq!(attachment.handle().mode(), AttachMode::Observe);

    let handle = attachment.handle().clone();
    assert!(matches!(
        handle.send(Input::Bytes(b"rm -rf".to_vec())),
        Err(InputError::Unsupported(_))
    ));
    assert_eq!(
        handle.send_automatic(b"\x1b[0n"),
        Ok(AutomaticOutcome::Suppressed)
    );
    assert_eq!(handle.resize(80, 24), Ok(ResizeOutcome::Unsupported));
    assert_eq!(
        handle.claim_size(SizeClaim::Take),
        Ok(OwnershipOutcome::Unsupported)
    );
    assert_eq!(handle.release_size(), Ok(OwnershipOutcome::Unsupported));
    assert!(matches!(
        handle.set_focus(true),
        Err(InputError::Unsupported(_))
    ));
    let counters = handle.counters();
    assert_eq!(counters.automatic_suppressed, 1);
    assert_eq!(counters.automatic_queued, 0);
    assert_eq!(counters.inputs_rejected, 2);

    drop(attachment);
    // Nothing the observer did reached the core: the first frame after the attach is its detach.
    let first = next(&frames);
    assert_eq!((first.channel, first.kind), (3, kind::CLOSE));
    conn.close();
    core.join().unwrap();
}

/// herdr-core has no owner of the size to claim (the last active viewer drives it), so a controller is told so and
/// nothing is sent.
// TEST:herdr_attach[there_is_no_size_owner_to_claim]
#[test]
fn there_is_no_size_owner_to_claim() {
    let (frames_tx, frames) = mpsc::channel();
    let (conn, core) = connect(move |core| {
        core.handshake();
        let (id, _, _) = core.request();
        core.attach_reply(id, 3);
        while let Some(frame) = core.next_frame() {
            if frames_tx.send(frame).is_err() {
                break;
            }
        }
    });
    let attachment = attach(&conn, &AttachOptions::default());
    let handle = attachment.handle().clone();
    assert_eq!(
        handle.claim_size(SizeClaim::Request),
        Ok(OwnershipOutcome::Unsupported)
    );
    assert_eq!(handle.release_size(), Ok(OwnershipOutcome::Unsupported));
    assert_eq!(handle.counters().inputs_rejected, 0);
    drop(attachment);
    // Nothing reached the core: the first frame after the attach is the detach.
    let first = next(&frames);
    assert_eq!((first.channel, first.kind), (3, kind::CLOSE));
    conn.close();
    core.join().unwrap();
}

/// Output, size changes and the end come out in the order the core sent them, and the end is the last item.
// TEST:herdr_attach[output_resize_and_the_end_arrive_in_order]
#[test]
fn output_resize_and_the_end_arrive_in_order() {
    let (conn, core) = connect(move |core| {
        core.handshake();
        let (id, _, _) = core.request();
        core.reply(
            id,
            json!({"channel": 3, "terminal": {"id": "t1"}, "resize_notifications": true}),
        );
        core.send(3, kind::DATA, b"ab");
        core.send(3, kind::RESIZE, &[100, 0, 30, 0]);
        core.send(3, kind::DATA, b"cd");
        core.send(
            3,
            kind::CLOSE,
            br#"{"reason":"exited","exit_code":3,"signal":null}"#,
        );
        core.drain();
    });
    let mut attachment = attach(&conn, &observer());
    assert_eq!(
        until_ended(&mut attachment),
        vec![
            StreamItem::Output(b"ab".to_vec()),
            StreamItem::Resize {
                cols: 100,
                rows: 30,
                cell_px: None
            },
            StreamItem::Output(b"cd".to_vec()),
            StreamItem::Exited {
                exit_code: Some(3),
                signal: None
            },
            StreamItem::Ended(EndReason::Closed),
        ]
    );
    // After the end nothing follows.
    assert_eq!(
        attachment.recv_timeout(Duration::from_millis(50)),
        Err(RecvTimeoutError::Disconnected)
    );
    assert_eq!(attachment.recv(), None);
    assert_eq!(attachment.end_note(), None);
    conn.close();
    core.join().unwrap();
}

/// What the core says when it closes a stream is read by a known table; a word it does not know never means "gone for
/// good".
// TEST:herdr_attach[a_close_is_classified_by_a_known_table]
#[test]
fn a_close_is_classified_by_a_known_table() {
    let exit = |exit_code, signal| StreamItem::Exited { exit_code, signal };
    let cases: Vec<(&[u8], Vec<StreamItem>, Option<&str>)> = vec![
        (
            br#"{"reason":"exited","exit_code":0}"#,
            vec![exit(Some(0), None), StreamItem::Ended(EndReason::Closed)],
            None,
        ),
        (
            br#"{"reason":"signaled","signal":9}"#,
            vec![exit(None, Some(9)), StreamItem::Ended(EndReason::Closed)],
            None,
        ),
        (
            br#"{"reason":"killed","exit_code":null,"signal":15}"#,
            vec![exit(None, Some(15)), StreamItem::Ended(EndReason::Closed)],
            None,
        ),
        (
            br#"{"reason":"holder_lost"}"#,
            vec![StreamItem::Ended(EndReason::Lost)],
            None,
        ),
        (
            br#"{"reason":"server_stop"}"#,
            vec![StreamItem::Ended(EndReason::Lost)],
            None,
        ),
        (
            br#"{"reason":"stopped_by_restart"}"#,
            vec![StreamItem::Ended(EndReason::Lost)],
            None,
        ),
        (
            br#"{"reason":"something_new"}"#,
            vec![StreamItem::Ended(EndReason::Lost)],
            Some("something_new"),
        ),
        (
            b"",
            vec![StreamItem::Ended(EndReason::Lost)],
            Some("without a reason"),
        ),
        (
            b"not json",
            vec![StreamItem::Ended(EndReason::Lost)],
            Some("without a reason"),
        ),
    ];
    let payloads: Vec<Vec<u8>> = cases.iter().map(|case| case.0.to_vec()).collect();
    let (conn, core) = connect(move |core| {
        core.handshake();
        for (number, payload) in payloads.iter().enumerate() {
            let (id, _, _) = core.request();
            core.attach_reply(id, 10 + number as u32);
            core.send(10 + number as u32, kind::CLOSE, payload);
        }
        core.drain();
    });
    let mut last_generation = 0;
    for (payload, expected, note) in cases {
        let mut attachment = attach(&conn, &AttachOptions::default());
        // A new attachment always has a higher generation than every earlier one.
        assert!(attachment.generation() > last_generation);
        last_generation = attachment.generation();
        assert_eq!(
            until_ended(&mut attachment),
            expected,
            "payload {}",
            String::from_utf8_lossy(payload)
        );
        match note {
            None => assert_eq!(attachment.end_note(), None),
            Some(part) => {
                let text = attachment.end_note().expect("a note");
                assert!(text.contains(part), "{text}");
                assert!(text.chars().count() <= 200);
            }
        }
    }
    conn.close();
    core.join().unwrap();
}

/// A paste goes out the way the terminal's mode asks for, and pasted text can never end a bracketed paste early.
// TEST:herdr_attach[paste_follows_the_terminals_bracketed_mode]
#[test]
fn paste_follows_the_terminals_bracketed_mode() {
    let (frames_tx, frames) = mpsc::channel();
    let (conn, core) = connect(move |core| {
        core.handshake();
        let (id, _, _) = core.request();
        core.attach_reply(id, 3);
        while let Some(frame) = core.next_frame() {
            if frames_tx.send(frame).is_err() {
                break;
            }
        }
    });
    let attachment = attach(&conn, &AttachOptions::default());
    let handle = attachment.handle().clone();
    let paste = |text: &str, bracketed_hint: bool| {
        handle
            .send(Input::Paste {
                text: text.to_owned(),
                bracketed_hint,
            })
            .unwrap();
        next(&frames).payload
    };
    // Plain mode: line breaks are what the Return key sends.
    assert_eq!(paste("a\r\nb\nc", false), b"a\rb\rc");
    // Bracketed mode: wrapped, line breaks kept.
    assert_eq!(paste("a\nb", true), b"\x1b[200~a\nb\x1b[201~");
    // An end marker inside the text is removed, also when removing one joins the pieces of another.
    assert_eq!(paste("x\x1b[201~y", true), b"\x1b[200~xy\x1b[201~");
    assert_eq!(paste("p\x1b[20\x1b[201~1~q", true), b"\x1b[200~pq\x1b[201~");
    drop(attachment);
    conn.close();
    core.join().unwrap();
}

/// A full queue is an error that says so and queues nothing of the input; an input that can never fit is refused
/// as unsupported; the stream stays usable.
// TEST:herdr_attach[a_full_queue_is_an_error_and_nothing_is_split]
#[test]
fn a_full_queue_is_an_error_and_nothing_is_split() {
    const INPUT: usize = 40_000;
    let (go_tx, go) = mpsc::channel::<()>();
    let (total_tx, total) = mpsc::channel();
    let limits = Limits {
        // One input is cut into four frames, which makes a half-queued input possible if the code allowed it.
        frame_payload: 10_000,
        writer_queue_bytes: 100_000,
        ..Limits::default()
    };
    let (conn, core) = connect_with(limits, move |core| {
        core.handshake();
        let (id, _, _) = core.request();
        core.attach_reply(id, 3);
        // Not reading until the test says so: the socket and then the writer queue fill up.
        go.recv_timeout(Duration::from_secs(30)).unwrap();
        let (mut bytes, mut biggest) = (0usize, 0usize);
        while let Some(frame) = core.next_frame() {
            match frame.kind {
                kind::DATA => {
                    bytes += frame.payload.len();
                    biggest = biggest.max(frame.payload.len());
                }
                kind::CLOSE => break,
                _ => {}
            }
        }
        total_tx.send((bytes, biggest)).unwrap();
        core.drain();
    });
    let attachment = attach(&conn, &AttachOptions::default());
    let handle = attachment.handle().clone();
    let mut accepted = 0usize;
    let mut full = false;
    for _ in 0..2000 {
        match handle.send(Input::Bytes(vec![7; INPUT])) {
            Ok(_) => accepted += 1,
            Err(InputError::Full) => {
                full = true;
                break;
            }
            Err(other) => panic!("unexpected {other:?}"),
        }
    }
    assert!(full, "the queue never filled");
    assert!(accepted > 0);
    // Bigger than the whole queue: it can never be queued, so it is not a matter of waiting.
    assert!(matches!(
        handle.send(Input::Bytes(vec![7; 200_000])),
        Err(InputError::Unsupported(_))
    ));
    assert_eq!(handle.counters().inputs_rejected, 2);

    go_tx.send(()).unwrap();
    // The stream is still open: once the core reads again a small input is accepted.
    let started = Instant::now();
    loop {
        match handle.send(Input::Bytes(vec![9; 5])) {
            Ok(_) => break,
            Err(InputError::Full) if started.elapsed() < WAIT => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(other) => panic!("unexpected {other:?}"),
        }
    }
    drop(attachment);
    let (bytes, biggest) = total.recv_timeout(WAIT).unwrap();
    // Every accepted input arrived whole, and the refused ones left no bytes behind.
    assert_eq!(bytes, accepted * INPUT + 5);
    assert!(biggest <= 10_000);
    conn.close();
    core.join().unwrap();
}

/// Dropping the attachment tells the core; a detach from a handle ends the stream with only `Ended(Detached)`.
// TEST:herdr_attach[dropping_the_attachment_detaches]
#[test]
fn dropping_the_attachment_detaches() {
    let (frames_tx, frames) = mpsc::channel();
    let (conn, core) = connect(move |core| {
        core.handshake();
        let (id, _, _) = core.request();
        core.attach_reply(id, 3);
        // The first attachment is dropped: its close is the next frame, then the second attach comes.
        let close = core.next_frame().unwrap();
        frames_tx.send(close).unwrap();
        let (id, _, _) = core.request();
        core.attach_reply(id, 4);
        // Output that is still on its way when the consumer detaches.
        core.send(4, kind::DATA, b"late");
        while let Some(frame) = core.next_frame() {
            if frames_tx.send(frame).is_err() {
                break;
            }
        }
    });
    let first = attach(&conn, &AttachOptions::default());
    drop(first);
    let close = next(&frames);
    assert_eq!((close.channel, close.kind), (3, kind::CLOSE));
    assert!(close.payload.is_empty());

    let mut second = attach(&conn, &AttachOptions::default());
    let handle = second.handle().clone();
    handle.detach();
    // Whatever was queued, the consumer that detached sees only the end.
    assert_eq!(
        second.recv_timeout(WAIT),
        Ok(StreamItem::Ended(EndReason::Detached))
    );
    assert_eq!(
        second.recv_timeout(Duration::from_millis(50)),
        Err(RecvTimeoutError::Disconnected)
    );
    assert_eq!(
        handle.send(Input::Bytes(b"x".to_vec())),
        Err(InputError::Ended(EndReason::Detached))
    );
    let close = next(&frames);
    assert_eq!((close.channel, close.kind), (4, kind::CLOSE));
    conn.close();
    core.join().unwrap();
}

/// Input after the program ended, or after the line was lost, says why the stream is over.
// TEST:herdr_attach[input_after_the_end_says_why]
#[test]
fn input_after_the_end_says_why() {
    let (conn, core) = connect(move |core| {
        core.handshake();
        let (id, _, _) = core.request();
        core.attach_reply(id, 3);
        core.send(3, kind::CLOSE, br#"{"reason":"exited","exit_code":0}"#);
        // The second attach: the core goes away without a word.
        let (id, _, _) = core.request();
        core.attach_reply(id, 4);
    });
    let mut closed = attach(&conn, &AttachOptions::default());
    let items = until_ended(&mut closed);
    assert_eq!(items.last(), Some(&StreamItem::Ended(EndReason::Closed)));
    assert_eq!(
        closed.handle().send(Input::Bytes(b"x".to_vec())),
        Err(InputError::Ended(EndReason::Closed))
    );
    assert_eq!(
        closed.handle().send_automatic(b"x"),
        Err(InputError::Ended(EndReason::Closed))
    );

    // The core goes away right after it answered: the stream is lost, not closed.
    let mut lost = attach(&conn, &AttachOptions::default());
    assert_eq!(
        until_ended(&mut lost).last(),
        Some(&StreamItem::Ended(EndReason::Lost))
    );
    assert_eq!(
        lost.handle().send(Input::Bytes(b"x".to_vec())),
        Err(InputError::Ended(EndReason::Lost))
    );
    conn.close();
    core.join().unwrap();
}

/// A core that cannot attach, and one that refuses, give errors and no attachment.
// TEST:herdr_attach[a_refused_attach_is_an_error]
#[test]
fn a_refused_attach_is_an_error() {
    let (conn, core) = connect(move |core| {
        core.handshake();
        let (id, _, _) = core.request();
        core.reply_error(
            id,
            json!({"code": -32000, "message": "no terminal t9", "data": {"kind": "not_found"}}),
        );
        core.drain();
    });
    let error = conn
        .attach(
            &pane(),
            size(),
            &AttachOptions::default(),
            CallOptions::with_timeout(WAIT),
        )
        .err()
        .expect("an error");
    assert_eq!(error.kind, ErrorKind::NotFound);
    conn.close();
    core.join().unwrap();

    // A core that does not list the method is not asked at all.
    let mut hello: Value = std_hello();
    hello["methods"] = json!(["hello"]);
    let (conn, core) = connect(move |core| {
        core.handshake_with(hello);
        core.drain();
    });
    let error = conn
        .attach(
            &pane(),
            size(),
            &AttachOptions::default(),
            CallOptions::with_timeout(WAIT),
        )
        .err()
        .expect("an error");
    assert_eq!(error.kind, ErrorKind::Unsupported);
    conn.close();
    core.join().unwrap();
}

/// A core with `size_control` drives size leadership via `SIZE_CONTROL` frames and keeps non-leaders from stealing.
// TEST:herdr_attach[size_control_tracks_leadership_and_avoids_passive_steal]
#[test]
fn size_control_tracks_leadership_and_avoids_passive_steal() {
    let (params_tx, params_rx) = mpsc::channel();
    let (frames_tx, frames) = mpsc::channel();
    let mut hello = std_hello();
    hello["features"] = json!(["size_control", "resize_notifications"]);
    let (conn, core) = connect(move |core| {
        core.handshake_with(hello);
        while let Some(frame) = core.next_frame() {
            if frame.channel == 0 && frame.kind == kind::DATA {
                let message: Value = serde_json::from_slice(&frame.payload).unwrap();
                let id = message["id"].as_u64().unwrap();
                let params = message["params"].clone();
                let observe = params["observe"] == true;
                params_tx.send(params).unwrap();
                if observe {
                    core.reply(
                        id,
                        json!({"channel": 4, "terminal": {"id": "t1"}, "resize_notifications": true}),
                    );
                } else {
                    core.reply(
                        id,
                        json!({"channel": 3, "terminal": {"id": "t1"}, "size_control": true}),
                    );
                    core.send(3, kind::SIZE_CONTROL, &[80, 0, 24, 0, 0]);
                    core.send(3, kind::DATA, b"ok");
                }
            } else if frames_tx.send(frame).is_err() {
                break;
            }
        }
    });

    let options = AttachOptions {
        extra_credit: 0,
        ack: AckMode::Explicit,
        ..AttachOptions::default()
    };
    let mut attachment = attach(&conn, &options);
    let attach_params = params_rx.recv_timeout(WAIT).unwrap();
    assert_eq!(attach_params["size_control"], json!(true));
    assert_eq!(
        attachment.recv_timeout(WAIT),
        Ok(StreamItem::Resize {
            cols: 80,
            rows: 24,
            cell_px: None,
        })
    );
    assert_eq!(
        attachment.recv_timeout(WAIT),
        Ok(StreamItem::Output(b"ok".to_vec()))
    );

    let handle = attachment.handle().clone();
    assert_eq!(
        handle.claim_size(SizeClaim::Request),
        Ok(OwnershipOutcome::NotOwner)
    );
    assert_eq!(handle.resize(120, 40), Ok(ResizeOutcome::NotOwner));
    let facts_frame = next(&frames);
    assert_eq!((facts_frame.channel, facts_frame.kind), (3, kind::FACTS));
    let facts: Value = serde_json::from_slice(&facts_frame.payload).unwrap();
    assert_eq!(facts, json!({"size": {"cols": 120, "rows": 40}}));

    assert_eq!(
        handle.claim_size(SizeClaim::Take),
        Ok(OwnershipOutcome::Accepted)
    );
    let focus_frame = next(&frames);
    assert_eq!(
        (focus_frame.channel, focus_frame.kind, focus_frame.payload),
        (3, kind::FOCUS, vec![1])
    );
    assert_eq!(
        handle.claim_size(SizeClaim::Request),
        Ok(OwnershipOutcome::Accepted)
    );
    assert_eq!(handle.resize(120, 40), Ok(ResizeOutcome::Accepted));
    let resize_frame = next(&frames);
    assert_eq!(
        (
            resize_frame.channel,
            resize_frame.kind,
            resize_frame.payload
        ),
        (3, kind::RESIZE, vec![120, 0, 40, 0])
    );

    let obs_options = AttachOptions {
        extra_credit: 0,
        ack: AckMode::Explicit,
        ..observer()
    };
    let obs = attach(&conn, &obs_options);
    let obs_params = params_rx.recv_timeout(WAIT).unwrap();
    assert!(obs_params.get("size_control").is_none());
    assert_eq!(obs_params["resize_notifications"], json!(true));
    assert_eq!(
        obs.handle().claim_size(SizeClaim::Take),
        Ok(OwnershipOutcome::Unsupported)
    );

    drop(attachment);
    drop(obs);
    conn.close();
    core.join().unwrap();
}

/// Same-geometry `SIZE_CONTROL` handoffs update leadership without emitting redundant `Resize` items.
// TEST:herdr_attach[size_control_updates_leadership_without_duplicate_resize]
#[test]
fn size_control_updates_leadership_without_duplicate_resize() {
    let (frames_tx, frames) = mpsc::channel();
    let (step_tx, step_rx) = mpsc::channel();
    let mut hello = std_hello();
    hello["features"] = json!(["size_control"]);
    let (conn, core) = connect(move |core| {
        core.handshake_with(hello);
        let (id, _, _) = core.request();
        core.reply(
            id,
            json!({"channel": 3, "terminal": {"id": "t1"}, "size_control": true}),
        );
        // Same size as attach (`100x30`), initially leading; wait before demoting to avoid racing the reader thread.
        core.send(3, kind::SIZE_CONTROL, &[100, 0, 30, 0, 1]);
        core.send(3, kind::DATA, b"a");
        step_rx.recv_timeout(WAIT).unwrap();
        core.send(3, kind::SIZE_CONTROL, &[100, 0, 30, 0, 0]);
        core.send(3, kind::DATA, b"b");
        while let Some(frame) = core.next_frame() {
            if frames_tx.send(frame).is_err() {
                break;
            }
        }
    });

    let options = AttachOptions {
        extra_credit: 0,
        ack: AckMode::Explicit,
        ..AttachOptions::default()
    };
    let mut attachment = attach(&conn, &options);
    assert_eq!(
        attachment.recv_timeout(WAIT),
        Ok(StreamItem::Output(b"a".to_vec()))
    );
    let handle = attachment.handle().clone();
    assert_eq!(
        handle.claim_size(SizeClaim::Request),
        Ok(OwnershipOutcome::Accepted)
    );
    step_tx.send(()).unwrap();

    assert_eq!(
        attachment.recv_timeout(WAIT),
        Ok(StreamItem::Output(b"b".to_vec()))
    );
    assert_eq!(
        handle.claim_size(SizeClaim::Request),
        Ok(OwnershipOutcome::NotOwner)
    );
    assert_eq!(handle.resize(100, 30), Ok(ResizeOutcome::NotOwner));
    let facts_frame = next(&frames);
    assert_eq!((facts_frame.channel, facts_frame.kind), (3, kind::FACTS));

    drop(attachment);
    conn.close();
    core.join().unwrap();
}

/// A passive attach says so in the request and does not count as the size leader: a resize that is sent before the core
/// has told who leads goes as a wish (`FACTS`), never as a `RESIZE` that would take the size. The first
/// `SIZE_CONTROL` frame can still make it the leader (nobody had the size).
// TEST:herdr_attach[a_passive_attach_does_not_take_the_size]
#[test]
fn a_passive_attach_does_not_take_the_size() {
    let (params_tx, params_rx) = mpsc::channel();
    let (frames_tx, frames) = mpsc::channel();
    let (step_tx, step_rx) = mpsc::channel();
    let mut hello = std_hello();
    hello["features"] = json!(["size_control"]);
    let (conn, core) = connect(move |core| {
        core.handshake_with(hello);
        let (id, _, params) = core.request();
        params_tx.send(params).unwrap();
        core.reply(
            id,
            json!({"channel": 3, "terminal": {"id": "t1"}, "size_control": true}),
        );
        // The wish arrives before the core says who leads.
        frames_tx.send(core.next_frame().unwrap()).unwrap();
        step_rx.recv_timeout(WAIT).unwrap();
        core.send(3, kind::SIZE_CONTROL, &[100, 0, 30, 0, 1]);
        core.send(3, kind::DATA, b"a");
        while let Some(frame) = core.next_frame() {
            if frames_tx.send(frame).is_err() {
                break;
            }
        }
    });
    let options = AttachOptions {
        ack: AckMode::Explicit,
        passive: true,
        ..AttachOptions::default()
    };
    let mut attachment = attach(&conn, &options);
    assert_eq!(
        params_rx.recv_timeout(WAIT).unwrap()["resumed"],
        json!(true)
    );
    let handle = attachment.handle().clone();
    assert_eq!(
        handle.claim_size(SizeClaim::Request),
        Ok(OwnershipOutcome::NotOwner)
    );
    assert_eq!(handle.resize(120, 40), Ok(ResizeOutcome::NotOwner));
    let wish = next(&frames);
    assert_eq!((wish.channel, wish.kind), (3, kind::FACTS));

    step_tx.send(()).unwrap();
    assert_eq!(
        attachment.recv_timeout(WAIT),
        Ok(StreamItem::Output(b"a".to_vec()))
    );
    assert_eq!(handle.resize(120, 40), Ok(ResizeOutcome::Accepted));
    assert_eq!(next(&frames).kind, kind::RESIZE);

    drop(attachment);
    conn.close();
    core.join().unwrap();
}

/// A window that is only looked at sends no focus while another viewer has the size: the core would count it as a claim.
/// The viewer that leads reports its focus as before, and the explicit claim still works.
// TEST:herdr_attach[focus_does_not_take_the_size_of_another_viewer]
#[test]
fn focus_does_not_take_the_size_of_another_viewer() {
    let (frames_tx, frames) = mpsc::channel();
    let mut hello = std_hello();
    hello["features"] = json!(["size_control"]);
    let (conn, core) = connect(move |core| {
        core.handshake_with(hello);
        let (id, _, _) = core.request();
        core.reply(
            id,
            json!({"channel": 3, "terminal": {"id": "t1"}, "size_control": true}),
        );
        core.send(3, kind::SIZE_CONTROL, &[100, 0, 30, 0, 0]);
        core.send(3, kind::DATA, b"a");
        while let Some(frame) = core.next_frame() {
            if frames_tx.send(frame).is_err() {
                break;
            }
        }
    });
    let options = AttachOptions {
        ack: AckMode::Explicit,
        ..AttachOptions::default()
    };
    let mut attachment = attach(&conn, &options);
    assert_eq!(
        attachment.recv_timeout(WAIT),
        Ok(StreamItem::Output(b"a".to_vec()))
    );
    let handle = attachment.handle().clone();
    assert_eq!(handle.set_focus(true), Ok(()));
    assert_eq!(handle.set_focus(false), Ok(()));
    // The first frame the core gets is the claim, so neither focus change was sent.
    assert_eq!(
        handle.claim_size(SizeClaim::Take),
        Ok(OwnershipOutcome::Accepted)
    );
    assert_eq!(handle.set_focus(false), Ok(()));
    let claim = next(&frames);
    assert_eq!((claim.kind, claim.payload), (kind::FOCUS, vec![1]));
    let lost = next(&frames);
    assert_eq!((lost.kind, lost.payload), (kind::FOCUS, vec![0]));

    drop(attachment);
    conn.close();
    core.join().unwrap();
}

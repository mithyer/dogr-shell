//! Boundary cases missing from the happy-path attachment, JSON-RPC and service fixtures.
//!
//! Every backend response is synthetic and travels through a socket pair. These tests never start a core or
//! contact a user's session. Failed assertions deliberately remain visible; production code is not changed here.
// Socket-pair fixtures need Unix and the optional herdr adapter.
#![cfg(all(unix, feature = "herdr"))]

mod common;

use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use common::{connect, std_hello};
use dogr_shell::herdr::frame::kind;
use dogr_shell::herdr::{ChannelConfig, ChannelItem, Connection};
use dogr_shell::{
    AckMode, AttachOptions, AutomaticOutcome, CallOptions, CancelToken, Capability, ConnectionId,
    Documents, EndReason, Error, ErrorKind, Input, InputError, MachineExec, MachineId, PaneId,
    ScopedMachineId, Size, StreamItem,
};
use serde_json::{Value, json};

/// The longest any fixture operation may wait; synchronization uses messages, not sleeps.
const WAIT: Duration = Duration::from_secs(5);

/// Builds deadline options for one operation.
///
/// Returns options with a finite wait so a broken implementation cannot hang a test indefinitely.
fn quick() -> CallOptions {
    CallOptions::with_timeout(WAIT)
}

/// Identifies the synthetic core's own machine.
///
/// Returns the host id from `common::std_hello`, scoped to this test connection.
fn host() -> ScopedMachineId {
    ScopedMachineId::new(ConnectionId::new("boundary"), MachineId::new("core-1"))
}

/// Identifies a made-up terminal on the synthetic core.
///
/// Returns a pane id suitable for `Connection::attach`.
fn pane() -> PaneId {
    PaneId::new(host(), "t1")
}

/// Builds a valid terminal grid.
///
/// Returns a 100-column, 30-row size, independent of the cases that intentionally use zero dimensions.
fn size() -> Size {
    Size {
        cols: 100,
        rows: 30,
    }
}

/// Builds an otherwise valid program result so output validation cannot fail on an unrelated missing field.
///
/// Returns the complete wire shape of herdr-core's `ExecResult`, with two explicitly empty output streams.
fn exec_reply() -> Value {
    json!({
        "code": 0,
        "signal": null,
        "stdout": "",
        "stderr": "",
        "truncated": false,
        "timed_out": false,
        "ms": 1
    })
}

/// Starts a core that answers one service request and then drains frames until closed.
///
/// * `method` - the only request the fixture expects.
/// * `reply` - the JSON-RPC result to return.
///
/// Returns the connection and the core thread, which the caller must pass to `finish`.
fn reply_once(method: &'static str, reply: Value) -> (Connection, JoinHandle<()>) {
    connect(move |core| {
        core.handshake();
        let (id, actual, _) = core.request();
        assert_eq!(actual, method);
        core.reply(id, reply);
        core.drain();
    })
}

/// Releases the transport and joins its synthetic server before a test makes a potentially failing assertion.
///
/// * `connection` - the connection to close.
/// * `core` - its fake server thread.
fn finish(connection: &Connection, core: JoinHandle<()>) {
    connection.close();
    core.join().expect("the fake core completed");
}

/// Makes a read-only call with a deliberately chosen response envelope.
///
/// * `envelope` - the whole response; its id is replaced with the actual request id.
///
/// Returns the public call result, after cleaning up both ends of the socket pair.
fn rpc_reply(mut envelope: Value) -> Result<Value, Error> {
    let (connection, core) = connect(move |core| {
        core.handshake();
        let (id, method, _) = core.request();
        assert_eq!(method, "terminal.list");
        envelope["id"] = json!(id);
        core.send(0, kind::DATA, envelope.to_string().as_bytes());
        core.drain();
    });
    let result = connection.call("terminal.list", json!({}), quick());
    finish(&connection, core);
    result
}

/// Empty human input must obey the same lifetime rule as nonempty input, including an empty unbracketed paste.
// TEST:herdr_boundaries[empty_input_cannot_succeed_after_the_attachment_is_dropped]
#[test]
fn empty_input_cannot_succeed_after_the_attachment_is_dropped() {
    let (connection, core) = reply_once(
        "terminal.attach",
        json!({"channel": 3, "terminal": {"id": "t1"}, "automatic_input": true}),
    );
    let attachment = connection
        .attach(&pane(), size(), &AttachOptions::default(), quick())
        .unwrap();
    let handle = attachment.handle().clone();
    drop(attachment);

    let bytes = handle.send(Input::Bytes(Vec::new()));
    let paste = handle.send(Input::Paste {
        text: String::new(),
        bracketed_hint: false,
    });
    finish(&connection, core);

    assert_eq!(bytes, Err(InputError::Ended(EndReason::Detached)));
    assert_eq!(paste, Err(InputError::Ended(EndReason::Detached)));
}

/// An empty automatic reply cannot claim acceptance or increase its queued counter after detach.
// TEST:herdr_boundaries[empty_automatic_reply_cannot_be_queued_after_detach]
#[test]
fn empty_automatic_reply_cannot_be_queued_after_detach() {
    let (connection, core) = reply_once(
        "terminal.attach",
        json!({"channel": 3, "terminal": {"id": "t1"}, "automatic_input": true}),
    );
    let attachment = connection
        .attach(&pane(), size(), &AttachOptions::default(), quick())
        .unwrap();
    let handle = attachment.handle().clone();
    handle.detach();
    let result = handle.send_automatic(&[]);
    let queued = handle.counters().automatic_queued;
    drop(attachment);
    finish(&connection, core);

    assert_eq!(result, Err(InputError::Ended(EndReason::Detached)));
    assert_eq!(
        queued, 0,
        "no automatic reply was accepted by a live stream"
    );
}

/// The initial attach must reject the same impossible grids that a later resize rejects.
// TEST:herdr_boundaries[an_attach_cannot_accept_a_zero_sided_grid]
#[test]
fn an_attach_cannot_accept_a_zero_sided_grid() {
    let mut accepted = Vec::new();
    for (cols, rows) in [(0, 30), (100, 0), (0, 0)] {
        let (connection, core) = connect(|core| {
            core.handshake();
            // Answer even an invalid request so the failure is a validation assertion, not a fixture timeout.
            while let Some(frame) = core.next_frame() {
                if frame.channel == 0 && frame.kind == kind::DATA {
                    let request: Value = serde_json::from_slice(&frame.payload).unwrap();
                    assert_eq!(request["method"], "terminal.attach");
                    core.attach_reply(request["id"].as_u64().unwrap(), 3);
                }
            }
        });
        let result = connection.attach(
            &pane(),
            Size { cols, rows },
            &AttachOptions::default(),
            quick(),
        );
        if result.is_ok() {
            accepted.push((cols, rows));
        }
        drop(result);
        finish(&connection, core);
    }
    assert!(
        accepted.is_empty(),
        "invalid grids were accepted: {accepted:?}"
    );
}

/// Both capability advertisements are required; neither hello nor the attach reply is sufficient alone.
// TEST:herdr_boundaries[automatic_input_requires_both_capability_confirmations]
#[test]
fn automatic_input_requires_both_capability_confirmations() {
    for (advertised, confirmed) in [(false, false), (false, true), (true, false), (true, true)] {
        let (sent, received) = mpsc::channel();
        let (connection, core) = connect(move |core| {
            let mut hello = std_hello();
            if !advertised {
                hello["features"] = json!(["resize_notifications"]);
            }
            core.handshake_with(hello);
            let (id, _, _) = core.request();
            core.reply(
                id,
                json!({"channel": 3, "terminal": {"id": "t1"}, "automatic_input": confirmed}),
            );
            sent.send(core.next_frame().expect("the automatic reply"))
                .unwrap();
            core.drain();
        });
        let attachment = connection
            .attach(&pane(), size(), &AttachOptions::default(), quick())
            .unwrap();
        let supports = attachment
            .capabilities()
            .contains(&Capability::AutomaticReplies);
        let result = attachment.handle().send_automatic(b"\x1b[0n");
        let frame = received.recv_timeout(WAIT).unwrap();
        drop(attachment);
        finish(&connection, core);

        let expected = if advertised && confirmed {
            kind::AUTOMATIC_INPUT
        } else {
            kind::DATA
        };
        assert_eq!(supports, advertised && confirmed);
        assert_eq!(result, Ok(AutomaticOutcome::Queued));
        assert_eq!((frame.channel, frame.kind), (3, expected));
        assert_eq!(frame.payload, b"\x1b[0n");
    }
}

/// Over-acknowledging cannot mint credit, wrap the byte count or send credit after detach.
// TEST:herdr_boundaries[explicit_acknowledgement_is_capped_at_the_received_bytes]
#[test]
fn explicit_acknowledgement_is_capped_at_the_received_bytes() {
    let (sent, received) = mpsc::channel();
    let (connection, core) = connect(move |core| {
        core.handshake();
        let (id, _, _) = core.request();
        core.attach_reply(id, 3);
        core.send(3, kind::DATA, b"abc");
        while let Some(frame) = core.next_frame() {
            sent.send(frame).unwrap();
        }
    });
    let mut attachment = connection
        .attach(
            &pane(),
            size(),
            &AttachOptions {
                ack: AckMode::Explicit,
                ..AttachOptions::default()
            },
            quick(),
        )
        .unwrap();
    assert_eq!(
        attachment.recv_timeout(WAIT).unwrap(),
        StreamItem::Output(b"abc".to_vec())
    );
    let handle = attachment.handle().clone();
    assert_eq!(handle.in_flight(), 3);
    handle.acknowledge(0);
    handle.acknowledge(usize::MAX);
    handle.acknowledge(usize::MAX);
    let remaining = handle.in_flight();
    // Focus is a wire barrier: a spurious second credit would arrive before this frame.
    handle.set_focus(true).unwrap();
    let credit = received.recv_timeout(WAIT).unwrap();
    let focus = received.recv_timeout(WAIT).unwrap();
    drop(attachment);
    let close = received.recv_timeout(WAIT).unwrap();
    handle.acknowledge(usize::MAX);
    finish(&connection, core);
    let trailing: Vec<_> = received.try_iter().collect();

    assert_eq!(remaining, 0);
    assert_eq!((credit.channel, credit.kind), (3, kind::CREDIT));
    assert_eq!(credit.payload, 3u32.to_le_bytes());
    assert_eq!((focus.channel, focus.kind), (3, kind::FOCUS));
    assert_eq!((close.channel, close.kind), (3, kind::CLOSE));
    assert!(
        trailing.is_empty(),
        "no credit follows detach: {trailing:?}"
    );
}

/// A matching id alone cannot turn a malformed response into a successful `null` result.
// TEST:herdr_boundaries[a_reply_requires_a_result_or_an_error]
#[test]
fn a_reply_requires_a_result_or_an_error() {
    let result = rpc_reply(json!({"jsonrpc": "2.0"}));
    assert!(
        matches!(result, Err(ref error) if error.kind == ErrorKind::Protocol),
        "a reply with no outcome must be a protocol error: {result:?}"
    );
}

/// JSON-RPC 2.0 replies must carry the string version `2.0`, not a different, absent or numeric version.
// TEST:herdr_boundaries[a_reply_requires_the_jsonrpc_v2_marker]
#[test]
fn a_reply_requires_the_jsonrpc_v2_marker() {
    let mut outcomes = Vec::new();
    for reply in [
        json!({"result": []}),
        json!({"jsonrpc": "1.0", "result": []}),
        json!({"jsonrpc": 2, "result": []}),
    ] {
        let outcome = rpc_reply(reply.clone())
            .map(|_| ())
            .map_err(|error| error.kind);
        outcomes.push((reply, outcome));
    }
    assert!(
        outcomes
            .iter()
            .all(|(_, result)| *result == Err(ErrorKind::Protocol)),
        "malformed response versions must be rejected: {outcomes:?}"
    );
}

/// A response containing both outcomes is malformed, not a legitimate backend refusal.
// TEST:herdr_boundaries[a_reply_cannot_have_both_a_result_and_an_error]
#[test]
fn a_reply_cannot_have_both_a_result_and_an_error() {
    let result = rpc_reply(json!({
        "jsonrpc": "2.0",
        "result": [],
        "error": {"code": -32000, "message": "synthetic refusal", "data": {"kind": "not_found"}}
    }));
    assert!(
        matches!(result, Err(ref error) if error.kind == ErrorKind::Protocol),
        "contradictory outcomes must be a protocol error: {result:?}"
    );
}

/// A present `null` result is valid and must remain distinguishable from an absent result field.
// TEST:herdr_boundaries[an_explicit_null_rpc_result_is_valid]
#[test]
fn an_explicit_null_rpc_result_is_valid() {
    assert_eq!(
        rpc_reply(json!({"jsonrpc": "2.0", "result": null})).unwrap(),
        Value::Null
    );
}

/// A bad second attach reply cannot steal or close the channel already owned by the first consumer.
// TEST:herdr_boundaries[a_duplicate_channel_reply_keeps_the_original_stream_alive]
#[test]
fn a_duplicate_channel_reply_keeps_the_original_stream_alive() {
    let (connection, core) = connect(|core| {
        core.handshake();
        let (first, _, _) = core.request();
        core.attach_reply(first, 3);
        let (second, _, _) = core.request();
        core.attach_reply(second, 3);
        core.send(3, kind::DATA, b"still the first stream");
        core.drain();
    });
    let first = connection
        .open_channel(
            "terminal.attach",
            json!({}),
            quick(),
            ChannelConfig::default(),
        )
        .unwrap();
    let second = connection.open_channel(
        "terminal.attach",
        json!({}),
        quick(),
        ChannelConfig::default(),
    );
    let second_error = second.err().map(|error| error.kind);
    let item = first.recv_timeout(WAIT);
    drop(first);
    finish(&connection, core);

    assert_eq!(second_error, Some(ErrorKind::Protocol));
    assert_eq!(
        item.unwrap(),
        ChannelItem::Data(b"still the first stream".to_vec())
    );
}

/// Cancellation known before submission is definite: a mutating request must not reach the core.
// TEST:herdr_boundaries[a_precancelled_mutation_never_reaches_the_wire]
#[test]
fn a_precancelled_mutation_never_reaches_the_wire() {
    let (sent, received) = mpsc::channel();
    let (connection, core) = connect(move |core| {
        core.handshake();
        while let Some(frame) = core.next_frame() {
            sent.send(frame).unwrap();
        }
    });
    let cancel = CancelToken::new();
    cancel.cancel();
    let mut options = quick().mutating();
    options.cancel = Some(cancel);
    let result = connection.call("terminal.kill", json!({"terminal": "t1"}), options);
    finish(&connection, core);
    let frames: Vec<_> = received.try_iter().collect();

    assert!(matches!(result, Err(error) if error.kind == ErrorKind::Cancelled));
    assert!(
        frames.is_empty(),
        "a cancelled mutation was sent: {frames:?}"
    );
}

/// An invalid document version must not be silently changed to version zero, which means a never-written document.
// TEST:herdr_boundaries[a_document_read_requires_an_unsigned_integer_version]
#[test]
fn a_document_read_requires_an_unsigned_integer_version() {
    let mut outcomes = Vec::new();
    for reply in [
        json!({"value": {"note": "synthetic"}}),
        json!({"version": null, "value": {}}),
        json!({"version": "3", "value": {}}),
        json!({"version": -1, "value": {}}),
        json!({"version": 1.5, "value": {}}),
    ] {
        let (connection, core) = reply_once("doc.get", reply.clone());
        let result = connection
            .get(&host(), "notes", quick())
            .map(|_| ())
            .map_err(|error| error.kind);
        finish(&connection, core);
        outcomes.push((reply, result));
    }
    assert!(
        outcomes
            .iter()
            .all(|(_, result)| *result == Err(ErrorKind::Protocol)),
        "invalid versions must not become version zero: {outcomes:?}"
    );
}

/// Missing document content is a damaged reply, not evidence that the person deleted the document.
// TEST:herdr_boundaries[a_document_read_requires_an_explicit_value]
#[test]
fn a_document_read_requires_an_explicit_value() {
    let (connection, core) = reply_once("doc.get", json!({"version": 7}));
    let result = connection.get(&host(), "notes", quick());
    finish(&connection, core);

    assert!(
        matches!(result, Err(ref error) if error.kind == ErrorKind::Protocol),
        "missing content must not become a deleted document: {result:?}"
    );
}

/// Missing or non-string program output must not be decoded as a successful empty byte stream.
// TEST:herdr_boundaries[program_output_requires_base64_strings_for_both_streams]
#[test]
fn program_output_requires_base64_strings_for_both_streams() {
    let mut outcomes = Vec::new();
    for (field, replacement) in [
        ("stdout", None),
        ("stderr", None),
        ("stdout", Some(Value::Null)),
        ("stderr", Some(json!([65, 66]))),
        ("stdout", Some(json!(42))),
    ] {
        let mut reply = exec_reply();
        match replacement {
            Some(value) => reply[field] = value,
            None => {
                reply.as_object_mut().unwrap().remove(field);
            }
        }
        let (connection, core) = reply_once("machine.exec", reply.clone());
        let result = connection
            .exec(&host(), &["synthetic".into()], None, WAIT, quick())
            .map(|_| ())
            .map_err(|error| error.kind);
        finish(&connection, core);
        outcomes.push((reply, result));
    }
    assert!(
        outcomes
            .iter()
            .all(|(_, result)| *result == Err(ErrorKind::Protocol)),
        "missing or mistyped output must not become empty output: {outcomes:?}"
    );
}

/// The facts that qualify the output are required too: a default would hide a cut output or a timeout.
// TEST:herdr_boundaries[program_facts_are_required_with_their_types]
#[test]
fn program_facts_are_required_with_their_types() {
    let mut outcomes = Vec::new();
    for (field, replacement) in [
        ("truncated", None),
        ("timed_out", None),
        ("ms", None),
        ("truncated", Some(json!("no"))),
        ("timed_out", Some(Value::Null)),
        ("ms", Some(json!(-5))),
    ] {
        let mut reply = exec_reply();
        match replacement {
            Some(value) => reply[field] = value,
            None => {
                reply.as_object_mut().unwrap().remove(field);
            }
        }
        let (connection, core) = reply_once("machine.exec", reply.clone());
        let result = connection
            .exec(&host(), &["synthetic".into()], None, WAIT, quick())
            .map(|_| ())
            .map_err(|error| error.kind);
        finish(&connection, core);
        outcomes.push((reply, result));
    }
    assert!(
        outcomes
            .iter()
            .all(|(_, result)| *result == Err(ErrorKind::Protocol)),
        "a missing or mistyped fact must not take a default: {outcomes:?}"
    );
}

/// A complete, well-typed answer is still accepted: the stricter reading changes no good reply.
// TEST:herdr_boundaries[a_complete_program_answer_is_accepted]
#[test]
fn a_complete_program_answer_is_accepted() {
    let (connection, core) = reply_once("machine.exec", exec_reply());
    let reply = connection
        .exec(&host(), &["synthetic".into()], None, WAIT, quick())
        .unwrap();
    finish(&connection, core);

    assert_eq!(reply.code, Some(0));
    assert!(reply.stdout.is_empty() && reply.stderr.is_empty());
    assert!(!reply.truncated && !reply.timed_out);
    assert_eq!(reply.elapsed, Duration::from_millis(1));
}

/// A mutating request whose reply cannot be read may have been applied, so the outcome is unknown (not a plain
/// protocol error that a caller might retry).
// TEST:herdr_boundaries[an_unreadable_reply_to_a_mutation_is_an_unknown_outcome]
#[test]
fn an_unreadable_reply_to_a_mutation_is_an_unknown_outcome() {
    let (connection, core) = connect(|core| {
        core.handshake();
        let (id, method, _) = core.request();
        assert_eq!(method, "terminal.kill");
        core.send(
            0,
            kind::DATA,
            json!({"jsonrpc": "2.0", "id": id}).to_string().as_bytes(),
        );
        core.drain();
    });
    let result = connection.call(
        "terminal.kill",
        json!({"terminal": "t1"}),
        quick().mutating(),
    );
    finish(&connection, core);

    assert!(
        matches!(result, Err(ref error) if error.kind == ErrorKind::OutcomeUnknown),
        "{result:?}"
    );
}

/// Invalid encoded text is refused through the service API, not just by the decoder's private unit tests.
// TEST:herdr_boundaries[damaged_base64_in_either_program_stream_is_a_protocol_error]
#[test]
fn damaged_base64_in_either_program_stream_is_a_protocol_error() {
    for field in ["stdout", "stderr"] {
        let mut reply = exec_reply();
        // Nonzero padding bits must be rejected even though a permissive decoder could produce a byte.
        reply[field] = json!("Zh==");
        let (connection, core) = reply_once("machine.exec", reply);
        let result = connection.exec(&host(), &["synthetic".into()], None, WAIT, quick());
        finish(&connection, core);
        assert!(matches!(result, Err(error) if error.kind == ErrorKind::Protocol));
    }
}

/// Deletion retains the version needed for a later compare-and-set instead of masquerading as a new document.
// TEST:herdr_boundaries[a_deleted_document_keeps_its_version_for_the_next_write]
#[test]
fn a_deleted_document_keeps_its_version_for_the_next_write() {
    let (connection, core) = connect(|core| {
        core.handshake();
        let (read, method, _) = core.request();
        assert_eq!(method, "doc.get");
        core.reply(read, json!({"version": 7, "value": null}));
        let (write, method, params) = core.request();
        assert_eq!(method, "doc.set");
        assert_eq!(
            params,
            json!({"name": "notes", "version": 7, "value": {"restored": true}})
        );
        core.reply(write, json!({"version": 8}));
        core.drain();
    });
    let deleted = connection.get(&host(), "notes", quick()).unwrap();
    let restored = connection
        .compare_set(
            &host(),
            "notes",
            deleted.version,
            &json!({"restored": true}),
            quick(),
        )
        .unwrap();
    finish(&connection, core);

    assert!(!deleted.exists());
    assert_eq!(deleted.version, 7);
    assert!(restored.exists());
    assert_eq!(restored.version, 8);
    assert_eq!(restored.value, json!({"restored": true}));
}

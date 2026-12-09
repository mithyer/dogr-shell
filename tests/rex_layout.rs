//! The layout calls of a Rex server (`RexLive::split_block` and its siblings) against a fake server: what each one
//! sends, what it refuses before sending anything, and that a failed call is reported in the library's words.
//!
//! Nothing here starts a real Rex, and every id and name is made up. The calls against a real server are in
//! `tests/rex_live.rs`.
#![cfg(all(unix, feature = "rex"))]

mod rexcommon;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dogr_shell::model::Axis;
use dogr_shell::rex::{Placement, RexLive, Side};
use dogr_shell::{ActionRequired, CallOptions, ConnectionId, ErrorKind, Limits};
use rexcommon::{Answer, FakeRex, open_with};
use serde_json::{Value, json};

/// What the fake saw of the layout calls: the method and the payload, in order.
type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// Calls that fail fast when the fake stays silent.
fn quick() -> CallOptions {
    CallOptions::with_timeout(Duration::from_secs(5))
}

/// A live connection to a fake (returned too, so it lives as long as the test) that records every `session.*` call except the attach and answers with `reply` for
/// the method named `method`.
///
/// * `method` - the layout call under test.
/// * `reply` - what the fake answers to it.
fn fake_with(method: &'static str, reply: Value) -> (RexLive, Seen, FakeRex) {
    let seen: Seen = Arc::default();
    let record = seen.clone();
    let (conn, fake) = open_with(
        move |m, payload| {
            if m == method {
                record.lock().unwrap().push((m.to_owned(), payload.clone()));
                Answer::Ok(reply.clone())
            } else {
                Answer::Ok(json!({}))
            }
        },
        Limits::default(),
    );
    (RexLive::new(conn, ConnectionId::new("c1")), seen, fake)
}

/// The one recorded call of a test.
///
/// * `seen` - what the fake recorded.
fn only(seen: &Seen) -> (String, Value) {
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "exactly one layout call: {seen:?}");
    seen[0].clone()
}

/// A split sends the direction, the side, the ratio and a shell block, and answers with the new block's id.
// TEST:rex_layout[a_split_sends_the_direction_the_side_and_the_ratio]
#[test]
fn a_split_sends_the_direction_the_side_and_the_ratio() {
    let (live, seen, _fake) = fake_with(
        "session.new_split",
        json!({"anchor_id": "b1", "block_ids": ["b9"], "split_ids": ["s1"], "revision": 5}),
    );
    let block = live
        .split_block(
            "sess-1",
            "b1",
            Placement::even(Axis::Horizontal, Side::After),
            quick(),
        )
        .unwrap();
    assert_eq!(block, "b9");
    let (method, payload) = only(&seen);
    assert_eq!(method, "session.new_split");
    // An even split sends no ratio, so the server's default applies.
    assert_eq!(
        payload,
        json!({
            "session_id": "sess-1", "anchor_id": "b1", "direction": "horizontal", "side": "after",
            "layout": {"block": {"flavor": "com.superlogical.terminal.shell"}}
        })
    );

    let (live, seen, _fake) = fake_with("session.new_split", json!({"block_ids": ["b10"]}));
    live.split_block(
        "sess-1",
        "b1",
        Placement::even(Axis::Vertical, Side::Before).with_ratio(0.25),
        quick(),
    )
    .unwrap();
    let (_, payload) = only(&seen);
    assert_eq!(payload["direction"], "vertical");
    assert_eq!(payload["side"], "before");
    assert_eq!(payload["ratio"], json!(0.25));
}

/// An answer without the new block's id is a protocol failure, not a made-up id.
// TEST:rex_layout[a_split_without_a_new_block_id_is_a_protocol_error]
#[test]
fn a_split_without_a_new_block_id_is_a_protocol_error() {
    let (live, _seen, _fake) = fake_with("session.new_split", json!({"block_ids": []}));
    let error = live
        .split_block(
            "sess-1",
            "b1",
            Placement::even(Axis::Horizontal, Side::After),
            quick(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
    assert_eq!(error.action, None);
}

/// A ratio that is not above 0 and below 1 is refused with the server's own invalid-input shape, and no layout call
/// reaches the server.
// TEST:rex_layout[a_ratio_outside_the_range_is_refused_before_any_call]
#[test]
fn a_ratio_outside_the_range_is_refused_before_any_call() {
    let (live, seen, _fake) = fake_with("session.new_split", json!({}));
    for ratio in [0.0, 1.0, -0.5, 1.5, f32::NAN, f32::INFINITY] {
        let split = live
            .split_block(
                "sess-1",
                "b1",
                Placement::even(Axis::Horizontal, Side::After).with_ratio(ratio),
                quick(),
            )
            .unwrap_err();
        let moved = live
            .move_block(
                "sess-1",
                "b2",
                "b1",
                Placement::even(Axis::Horizontal, Side::After).with_ratio(ratio),
                quick(),
            )
            .unwrap_err();
        let resized = live
            .resize_split("sess-1", Axis::Horizontal, "b1", "b2", ratio, quick())
            .unwrap_err();
        for error in [split, moved, resized] {
            assert_eq!(error.kind, ErrorKind::Protocol, "ratio {ratio}");
            assert_eq!(error.action, Some(ActionRequired::InvalidInput));
        }
    }
    assert!(seen.lock().unwrap().is_empty());
}

/// A share goes out rounded to four decimals, and one so small or so large that rounding would reach 0 or 1 stays
/// inside the range Rex accepts.
// TEST:rex_layout[a_ratio_is_sent_rounded_to_four_decimals]
#[test]
fn a_ratio_is_sent_rounded_to_four_decimals() {
    let (live, seen, _fake) = fake_with("session.resize_pane", json!({}));
    for ratio in [0.333_333_34, 0.000_001, 0.999_999_9] {
        live.resize_split("sess-1", Axis::Horizontal, "b1", "b2", ratio, quick())
            .unwrap();
    }
    let sent: Vec<f64> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|(_, payload)| payload["ratio"].as_f64().unwrap())
        .collect();
    assert_eq!(sent, [0.3333, 0.0001, 0.9999]);
}

/// A move names the block, the anchor, the direction, the side and the ratio.
// TEST:rex_layout[a_block_is_moved_beside_another]
#[test]
fn a_block_is_moved_beside_another() {
    let (live, seen, _fake) = fake_with(
        "session.move_block",
        json!({"created_split_id": "s2", "revision": 6}),
    );
    live.move_block(
        "sess-1",
        "b2",
        "b1",
        Placement::even(Axis::Vertical, Side::After).with_ratio(0.6),
        quick(),
    )
    .unwrap();
    let (method, payload) = only(&seen);
    assert_eq!(method, "session.move_block");
    assert_eq!(
        payload,
        json!({
            "session_id": "sess-1", "block_id": "b2", "anchor_block_id": "b1",
            "direction": "vertical", "side": "after", "ratio": 0.6
        })
    );
}

/// The same block on both sides of a move, a swap or a border is refused before any call.
// TEST:rex_layout[the_same_block_twice_is_refused_before_any_call]
#[test]
fn the_same_block_twice_is_refused_before_any_call() {
    let (live, seen, _fake) = fake_with("session.swap_blocks", json!({}));
    let errors = [
        live.move_block(
            "sess-1",
            "b1",
            "b1",
            Placement::even(Axis::Horizontal, Side::After),
            quick(),
        )
        .unwrap_err(),
        live.swap_blocks("sess-1", "b1", "b1", quick()).unwrap_err(),
        live.resize_split("sess-1", Axis::Horizontal, "b1", "b1", 0.5, quick())
            .unwrap_err(),
    ];
    for error in errors {
        assert_eq!(error.kind, ErrorKind::Protocol);
        assert_eq!(error.action, Some(ActionRequired::InvalidInput));
    }
    assert!(seen.lock().unwrap().is_empty());
}

/// A swap names both blocks.
// TEST:rex_layout[two_blocks_are_swapped]
#[test]
fn two_blocks_are_swapped() {
    let (live, seen, _fake) = fake_with("session.swap_blocks", json!({"revision": 7}));
    live.swap_blocks("sess-1", "b1", "b2", quick()).unwrap();
    let (method, payload) = only(&seen);
    assert_eq!(method, "session.swap_blocks");
    assert_eq!(
        payload,
        json!({"session_id": "sess-1", "block_id": "b1", "other_block_id": "b2"})
    );
}

/// A border is moved by naming one block on each side and the share of the first part.
// TEST:rex_layout[a_border_is_moved_by_two_blocks_and_a_ratio]
#[test]
fn a_border_is_moved_by_two_blocks_and_a_ratio() {
    let (live, seen, _fake) = fake_with("session.resize_pane", json!({"revision": 8}));
    live.resize_split("sess-1", Axis::Vertical, "b1", "b2", 0.7, quick())
        .unwrap();
    let (method, payload) = only(&seen);
    assert_eq!(method, "session.resize_pane");
    assert_eq!(
        payload,
        json!({
            "session_id": "sess-1", "direction": "vertical",
            "before_block_id": "b1", "after_block_id": "b2", "ratio": 0.7
        })
    );
}

/// The server's refusal of a pair that has no split between it is passed on as it came: invalid input.
// TEST:rex_layout[a_refused_border_keeps_the_servers_invalid_input_shape]
#[test]
fn a_refused_border_keeps_the_servers_invalid_input_shape() {
    let (conn, _fake) = open_with(
        |method, _| {
            if method == "session.resize_pane" {
                Answer::Err {
                    status: 400,
                    code: "bad_request",
                    message: "no vertical split has block b1 before it and block b2 after it",
                }
            } else {
                Answer::Ok(json!({}))
            }
        },
        Limits::default(),
    );
    let live = RexLive::new(conn, ConnectionId::new("c1"));
    let error = live
        .resize_split("sess-1", Axis::Vertical, "b1", "b2", 0.5, quick())
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
    assert_eq!(error.action, Some(ActionRequired::InvalidInput));
}

/// A new window holds one shell and is not made the active window of other clients.
// TEST:rex_layout[a_new_window_holds_one_shell_and_is_not_focused]
#[test]
fn a_new_window_holds_one_shell_and_is_not_focused() {
    let (live, seen, _fake) = fake_with(
        "session.new_window",
        json!({"window_id": "w2", "block_ids": ["b5"], "revision": 9}),
    );
    let made = live.new_window("sess-1", quick()).unwrap();
    assert_eq!(made.window, "w2");
    assert_eq!(made.block, "b5");
    let (method, payload) = only(&seen);
    assert_eq!(method, "session.new_window");
    assert_eq!(
        payload,
        json!({
            "session_id": "sess-1", "focus": false,
            "layout": {"block": {"flavor": "com.superlogical.terminal.shell"}}
        })
    );
}

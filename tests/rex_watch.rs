//! The watch of a Rex server against a fake server (design sections 5.3 and 5.4).
//!
//! The fake answers `session.attach_all`, `session.list`, `session.view`, `session.list_blocks` and the terminal
//! block methods from a state the test changes while the watch runs, and pushes events on the control connection.
//! Nothing here starts a real Rex, and every id and name is made up.
#![cfg(unix)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dogr_shell::change::Change;
use dogr_shell::rex::{SourceKind, Watch, WatchConfig, WatchState};
use dogr_shell::{ActivityState, ConnectionId, ErrorKind, Limits, LinkState, World};
use serde_json::{Value, json};

mod rexcommon;
use rexcommon::{Answer, Push, open_with, std_answer};

/// The epoch of every watch in these tests.
const EPOCH: u64 = 3;
/// The terminal creator of Rex.
const TERMINAL: &str = "com.superlogical.terminal";

/// What the fake server knows. The test changes it while the watch runs.
#[derive(Default)]
struct State {
    /// The sessions `session.list` answers, in order: id and label.
    list: Vec<(String, String)>,
    /// The `session.view` answer of each session.
    views: HashMap<String, Value>,
    /// The `session.list_blocks` answer of each session.
    blocks: HashMap<String, Value>,
    /// The title every terminal block answers.
    title: String,
    /// The `program_status` answer every terminal block gives.
    status: Value,
    /// Whether the title method answers with an error.
    title_fails: bool,
    /// How many times each method was called.
    calls: HashMap<String, usize>,
}

/// The test's hold on the state the fake answers from.
type Shared = Arc<Mutex<State>>;

/// A terminal block entry as the view and the list carry it.
fn block(id: &str) -> Value {
    json!({
        "block_id": id, "label": id, "creator_name": TERMINAL,
        "flavor": "com.superlogical.terminal.shell", "host_id": "host-1"
    })
}

/// A session view with these windows, each one window id with one block.
///
/// * `revision` - the view's revision.
/// * `windows` - `(window id, block id)` pairs.
fn view(session: &str, revision: u64, windows: &[(&str, &str)]) -> Value {
    let windows: Vec<Value> = windows
        .iter()
        .map(|(window, block_id)| {
            json!({
                "window_id": window, "label": window, "focused_block_id": block_id,
                "layers": [{
                    "layer_id": format!("layer:{window}"), "kind": "tiled", "bounds": [0, 0, 1, 1],
                    "layout": {"rect": [0, 0, 1, 1], "block_id": block_id},
                    "blocks": [block(block_id)]
                }]
            })
        })
        .collect();
    json!({
        "revision": revision, "session_id": session, "label": "work",
        "active_window_id": windows[0]["window_id"], "windows": windows
    })
}

/// A `session.list_blocks` answer that places these blocks.
fn list_blocks(blocks: &[&str]) -> Value {
    let entries: Vec<Value> = blocks
        .iter()
        .map(|id| {
            let mut entry = block(id);
            entry["placement"] = json!("placed");
            entry
        })
        .collect();
    json!({"blocks": entries})
}

/// A `program_status` answer with one record in this state.
fn status(state: &str) -> Value {
    json!({"records": [{"state": state, "effective_app": "cargo"}]})
}

/// A state with one session, `session:1`, and one window with one block.
fn standard_state() -> State {
    let mut state = State {
        list: vec![("session:1".into(), "work".into())],
        title: "vim notes.md".into(),
        status: status("idle"),
        ..State::default()
    };
    state.views.insert(
        "session:1".into(),
        view("session:1", 4, &[("window:1", "block:l")]),
    );
    state
        .blocks
        .insert("session:1".into(), list_blocks(&["block:l"]));
    state
}

/// Starts a fake server that answers from `state`, and opens a connection to it.
fn serve(state: State) -> (dogr_shell::rex::RexConnection, rexcommon::FakeRex, Shared) {
    let shared: Shared = Arc::new(Mutex::new(state));
    let answers = shared.clone();
    let (connection, fake) = open_with(
        move |method: &str, payload: &Value| {
            let mut state = answers.lock().unwrap();
            *state.calls.entry(method.to_owned()).or_default() += 1;
            let session = payload["session_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            match method {
                "session.attach_all" => Answer::Ok(json!({"sessions": []})),
                "session.list" => Answer::Ok(json!({"sessions": state
                    .list
                    .iter()
                    .map(|(id, label)| json!({"session_id": id, "label": label}))
                    .collect::<Vec<_>>()})),
                "session.view" => match state.views.get(&session) {
                    Some(view) => Answer::Ok(view.clone()),
                    None => Answer::Err {
                        status: 404,
                        code: "session_not_found",
                        message: "no such session",
                    },
                },
                "session.list_blocks" => match state.blocks.get(&session) {
                    Some(blocks) => Answer::Ok(blocks.clone()),
                    None => Answer::Err {
                        status: 404,
                        code: "session_not_found",
                        message: "no such session",
                    },
                },
                "com.superlogical.terminal.title" if state.title_fails => Answer::Err {
                    status: 500,
                    code: "internal",
                    message: "the title is not available",
                },
                "com.superlogical.terminal.title" => {
                    Answer::Ok(json!({"title": state.title.clone()}))
                }
                "com.superlogical.terminal.pwd" => {
                    Answer::Ok(json!({"pwd": "/Users/tester/project"}))
                }
                "com.superlogical.terminal.process" => Answer::Ok(json!({"last_exit": null})),
                "com.superlogical.terminal.program_status" => Answer::Ok(state.status.clone()),
                "com.superlogical.terminal.size" => {
                    Answer::Ok(json!({"columns": 80, "rows": 24, "owner": null, "desired": []}))
                }
                other => std_answer(other, payload),
            }
        },
        Limits::default(),
    );
    (connection, fake, shared)
}

/// The configuration of every test: a tick so long that only the test's own refreshes and events read content.
fn config() -> WatchConfig {
    let mut config = WatchConfig::new(ConnectionId::new("rex-test"), EPOCH);
    config.tick = Duration::from_secs(600);
    config.read_timeout = Duration::from_secs(2);
    config
}

/// How many times the fake received a method.
fn calls(state: &Shared, method: &str) -> usize {
    state
        .lock()
        .unwrap()
        .calls
        .get(method)
        .copied()
        .unwrap_or(0)
}

/// A session event from the fake.
fn session_event(seq: u64, session: &str, kind: &str, payload: Value) -> Push {
    Push::Event {
        seq,
        kind: "session_event",
        payload: json!({"session_id": session, "event": {"type": kind, "payload": payload}}),
    }
}

/// The panes of the first workspace's tabs, in order, as native ids.
fn pane_ids(world: &World) -> Vec<String> {
    world.machines[0].workspaces[0]
        .tabs
        .iter()
        .flat_map(|tab| tab.panes.iter().map(|p| p.id.0.native.clone()))
        .collect()
}

// TEST:rex_watch[the_first_world_is_ready_at_once]
#[test]
fn the_first_world_is_ready_at_once() {
    let (connection, fake, state) = serve(standard_state());
    let watch = Watch::start(&connection, config()).expect("start");
    let world = watch.world();
    assert_eq!((world.epoch, world.seq), (EPOCH, 1));
    let machine = &world.machines[0];
    assert_eq!(machine.id.machine.as_str(), "host-1");
    assert_eq!(machine.link, LinkState::Connected);
    assert_eq!(machine.workspaces.len(), 1);
    let pane = &machine.workspaces[0].tabs[0].panes[0];
    assert_eq!(pane.id.0.native, "block:l");
    assert_eq!(pane.title.as_deref(), Some("vim notes.md"));
    assert_eq!(pane.cwd.as_deref(), Some("/Users/tester/project"));
    assert_eq!(pane.size.map(|s| (s.cols, s.rows)), Some((80, 24)));
    // The session is known for the attach call, the state is live and every source worked.
    assert_eq!(watch.session_of("block:l").as_deref(), Some("session:1"));
    assert_eq!(watch.session_of("block:nope"), None);
    let status = watch.status();
    assert_eq!(status.state, WatchState::Live);
    assert!(
        status
            .sources
            .iter()
            .all(|s| s.healthy && s.last_good_ms.is_some())
    );
    assert!(
        status
            .sources
            .iter()
            .any(|s| s.source == SourceKind::SessionList)
    );
    assert!(
        status
            .sources
            .iter()
            .any(|s| s.source == SourceKind::Session("session:1".into()))
    );
    assert!(
        status
            .sources
            .iter()
            .any(|s| s.source == SourceKind::Terminals("session:1".into()))
    );
    // One read of everything: attach, list, the view and the blocks, and five methods of the one terminal.
    for (method, count) in [
        ("session.attach_all", 1),
        ("session.list", 1),
        ("session.view", 1),
        ("session.list_blocks", 1),
        ("com.superlogical.terminal.title", 1),
        ("com.superlogical.terminal.pwd", 1),
        ("com.superlogical.terminal.process", 1),
        ("com.superlogical.terminal.program_status", 1),
        ("com.superlogical.terminal.size", 1),
    ] {
        assert_eq!(calls(&state, method), count, "{method}");
    }
    // The first world comes with a resync marker, so a consumer reads the world once.
    assert!(matches!(
        watch.next_change(Duration::from_secs(1)),
        Some(Change::Resync)
    ));
    drop(fake);
}

// TEST:rex_watch[a_new_window_makes_a_newer_world]
#[test]
fn a_new_window_makes_a_newer_world() {
    let (connection, fake, state) = serve(standard_state());
    let watch = Watch::start(&connection, config()).expect("start");
    let first = watch.world();
    assert_eq!(pane_ids(&first), ["block:l"]);
    {
        let mut state = state.lock().unwrap();
        state.views.insert(
            "session:1".into(),
            view(
                "session:1",
                5,
                &[("window:1", "block:l"), ("window:2", "block:n")],
            ),
        );
        state
            .blocks
            .insert("session:1".into(), list_blocks(&["block:l", "block:n"]));
    }
    fake.push(session_event(
        1,
        "session:1",
        "session_view_changed",
        json!({"revision": 5}),
    ));
    let world = watch
        .wait_newer(Some((first.epoch, first.seq)), Duration::from_secs(5))
        .expect("a newer world");
    assert!(world.seq > first.seq);
    assert_eq!(pane_ids(&world), ["block:l", "block:n"]);
    // The new block's content was asked as soon as it appeared, not at the next tick.
    let pane = &world.machines[0].workspaces[0].tabs[1].panes[0];
    assert_eq!(pane.title.as_deref(), Some("vim notes.md"));
    assert_eq!(watch.session_of("block:n").as_deref(), Some("session:1"));
    // The block that was already known was not asked again.
    assert_eq!(calls(&state, "com.superlogical.terminal.title"), 2);
    drop(fake);
}

// TEST:rex_watch[an_older_view_revision_is_not_read]
#[test]
fn an_older_view_revision_is_not_read() {
    let (connection, fake, state) = serve(standard_state());
    let watch = Watch::start(&connection, config()).expect("start");
    assert_eq!(calls(&state, "session.view"), 1);
    // Events can arrive out of order: revision 3 is older than the 4 that is held, and 4 is not newer.
    for (seq, revision) in [(1, 3), (2, 4)] {
        fake.push(session_event(
            seq,
            "session:1",
            "session_view_changed",
            json!({"revision": revision}),
        ));
    }
    // A later event that does need a read: it shows the two before it were handled and ignored.
    fake.push(Push::Event {
        seq: 3,
        kind: "session_moved",
        payload: json!({"session_id": "session:1"}),
    });
    fake.wait_for("the session list to be read again", || {
        calls(&state, "session.list") >= 2
    });
    assert_eq!(calls(&state, "session.view"), 1, "no view was read");
    drop(watch);
    drop(fake);
}

// TEST:rex_watch[a_status_report_is_queued_as_an_activity_change]
#[test]
fn a_status_report_is_queued_as_an_activity_change() {
    let (connection, fake, state) = serve(standard_state());
    let mut config = config();
    // Content has no events in Rex, so the watch asks again on its tick.
    config.tick = Duration::from_millis(100);
    let watch = Watch::start(&connection, config).expect("start");
    assert_eq!(
        watch.world().machines[0].workspaces[0].tabs[0].panes[0]
            .activity
            .state,
        ActivityState::Idle
    );
    state.lock().unwrap().status = status("working");
    let deadline = Instant::now() + Duration::from_secs(5);
    let change = loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .expect("an activity change in time");
        match watch.next_change(left) {
            Some(Change::Activity(change)) => break change,
            Some(_) => {}
            None => panic!("no activity change"),
        }
    };
    assert_eq!(change.pane.0.native, "block:l");
    assert_eq!(change.from.state, ActivityState::Idle);
    assert_eq!(change.to.state, ActivityState::Working);
    assert_eq!(change.epoch, EPOCH);
    assert!(change.seq > 1);
    drop(fake);
}

// TEST:rex_watch[a_failed_read_keeps_the_old_value_and_marks_the_source_stale]
#[test]
fn a_failed_read_keeps_the_old_value_and_marks_the_source_stale() {
    let (connection, fake, state) = serve(standard_state());
    let mut config = config();
    config.tick = Duration::from_millis(100);
    let watch = Watch::start(&connection, config).expect("start");
    let before = watch.status();
    let good = before
        .sources
        .iter()
        .find(|s| s.source == SourceKind::Terminals("session:1".into()))
        .and_then(|s| s.last_good_ms)
        .expect("the terminals were read");
    state.lock().unwrap().title_fails = true;
    fake.wait_for("the terminals to be marked stale", || {
        watch
            .status()
            .sources
            .iter()
            .any(|s| s.source == SourceKind::Terminals("session:1".into()) && !s.healthy)
    });
    let status = watch.status();
    let terminals = status
        .sources
        .iter()
        .find(|s| s.source == SourceKind::Terminals("session:1".into()))
        .unwrap();
    // The stale source keeps the time of its last good read, and the other sources stay healthy.
    assert!(terminals.last_good_ms.is_some_and(|t| t >= good));
    assert!(
        status
            .sources
            .iter()
            .filter(|s| s.source != terminals.source)
            .all(|s| s.healthy)
    );
    // The old title is still shown, and the watch is still live.
    assert_eq!(
        watch.world().machines[0].workspaces[0].tabs[0].panes[0]
            .title
            .as_deref(),
        Some("vim notes.md")
    );
    assert_eq!(status.state, WatchState::Live);
    drop(fake);
}

// TEST:rex_watch[a_destroyed_session_leaves_the_world]
#[test]
fn a_destroyed_session_leaves_the_world() {
    let (connection, fake, state) = serve(standard_state());
    let watch = Watch::start(&connection, config()).expect("start");
    let first = watch.world();
    assert_eq!(first.machines[0].workspaces.len(), 1);
    {
        let mut state = state.lock().unwrap();
        state.list.clear();
        state.views.clear();
        state.blocks.clear();
    }
    fake.push(Push::Event {
        seq: 1,
        kind: "session_destroyed",
        payload: json!({"session_id": "session:1"}),
    });
    let world = watch
        .wait_newer(Some((first.epoch, first.seq)), Duration::from_secs(5))
        .expect("a newer world");
    assert!(world.machines[0].workspaces.is_empty());
    assert_eq!(watch.session_of("block:l"), None);
    // The gone session no longer counts as a source.
    assert!(
        watch
            .status()
            .sources
            .iter()
            .all(|s| s.source == SourceKind::SessionList)
    );
    drop(fake);
}

// TEST:rex_watch[a_dead_connection_cannot_start_a_watch]
#[test]
fn a_dead_connection_cannot_start_a_watch() {
    let (connection, fake, _state) = serve(standard_state());
    fake.push(Push::Hangup);
    // The reader thread notices the end of the socket a moment later.
    fake.wait_for("the connection to end", || {
        matches!(
            connection.state(),
            dogr_shell::rex::ConnectionState::Closed(_)
        )
    });
    let error = Watch::start(&connection, config())
        .err()
        .expect("no watch on a closed connection");
    assert_eq!(error.kind, ErrorKind::Closed);
}

// TEST:rex_watch[a_lost_server_ends_the_watch_and_keeps_the_last_world]
#[test]
fn a_lost_server_ends_the_watch_and_keeps_the_last_world() {
    let (connection, fake, _state) = serve(standard_state());
    let watch = Watch::start(&connection, config()).expect("start");
    let held = watch.world();
    fake.push(Push::Hangup);
    fake.wait_for("the watch to end", || {
        matches!(watch.status().state, WatchState::Ended(_))
    });
    let WatchState::Ended(error) = watch.status().state else {
        unreachable!()
    };
    assert_eq!(error.kind, ErrorKind::Closed);
    // The last world stays readable, and a waiter returns at once instead of waiting for a world that cannot come.
    assert_eq!(watch.world(), held);
    let started = Instant::now();
    assert!(
        watch
            .wait_newer(Some((held.epoch, held.seq)), Duration::from_secs(5))
            .is_none()
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    // The resync marker from the first world is still queued; after it nothing comes.
    while watch.next_change(Duration::from_millis(50)).is_some() {}
}

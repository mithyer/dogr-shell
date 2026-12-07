//! The watch of a herdr-core against a fake core (design sections 5.4 and 6, decisions D13 and D14).
//!
//! The fake core answers `events.subscribe`, `machine.list` and `doc.get` from a state the test changes while the
//! watch runs, and pushes event lines on the event channel. Nothing here starts a real herdr-core, and every name
//! and id is made up.
#![cfg(unix)]

mod common;

use std::collections::HashMap;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use common::{FakeCore, connect_with, std_hello};
use dogr_shell::change::Change;
use dogr_shell::herdr::frame::{self, kind};
use dogr_shell::herdr::{Connection, SourceKind, Watch, WatchConfig, WatchState};
use dogr_shell::{
    ActivityState, BackendKind, ConnectionId, ErrorKind, Limits, LinkState, MachineId,
    ScopedMachineId, World,
};
use serde_json::{Value, json};

/// The channel number the fake core gives to the event stream.
const EVENTS: u32 = 5;
/// The epoch of every watch in these tests.
const EPOCH: u64 = 7;

/// What the fake core knows. The test changes it while the watch runs.
#[derive(Default)]
struct State {
    /// The reply of `machine.list`.
    machines: Value,
    /// The `herdr-app` documents by machine name; this machine's under the empty name.
    docs: HashMap<String, Value>,
    /// The caller's own documents by `"<machine name>|<document name>"` (this machine: an empty machine name):
    /// the whole `doc.get` answer. A document that is not here reads as never written.
    named: HashMap<String, Value>,
    /// The keys of `named` whose read answers with an error.
    named_fails: Vec<String>,
    /// Whether `machine.list` answers with an error.
    list_fails: bool,
    /// How many times each method was called.
    calls: HashMap<String, usize>,
    /// The channels the library closed.
    closed: Vec<u32>,
}

/// The test's hold on a running fake core.
struct Rig {
    /// What the core knows.
    state: Arc<Mutex<State>>,
    /// Where the core writes; shared with the thread that answers calls.
    writer: Arc<Mutex<UnixStream>>,
    /// The thread of the fake core.
    thread: Option<JoinHandle<()>>,
}

impl Rig {
    /// Changes what the core knows.
    ///
    /// * `change` - the change to make.
    fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().unwrap());
    }

    /// Writes bytes on the event channel.
    ///
    /// * `bytes` - the bytes of one frame.
    fn push_bytes(&self, bytes: &[u8]) {
        write_frame(&self.writer, EVENTS, kind::DATA, bytes);
    }

    /// Writes one event line.
    ///
    /// * `seq` - the event's sequence number.
    /// * `event` - the event's type.
    /// * `terminal` - the terminal it is about.
    /// * `data` - the event's data.
    fn event(&self, seq: u64, event: &str, terminal: &str, data: Value) {
        let line = json!({"method": "event",
            "params": {"seq": seq, "type": event, "terminal": terminal, "data": data}});
        self.push_bytes(format!("{line}\n").as_bytes());
    }

    /// Writes a status event.
    ///
    /// * `seq` - the event's sequence number.
    /// * `terminal` - the terminal it is about.
    /// * `state` - the new state word.
    fn status(&self, seq: u64, terminal: &str, state: &str) {
        self.event(
            seq,
            "status",
            terminal,
            json!({"status": {"state": state}, "status_ms": seq * 1000}),
        );
    }

    /// Cuts the connection from the core's side.
    fn hang_up(&self) {
        let _ = self.writer.lock().unwrap().shutdown(Shutdown::Both);
    }

    /// How often a method was called so far.
    ///
    /// * `method` - the method name.
    fn calls(&self, method: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .calls
            .get(method)
            .copied()
            .unwrap_or(0)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.hang_up();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Writes one frame to the shared writer.
fn write_frame(writer: &Mutex<UnixStream>, channel: u32, kind: u8, payload: &[u8]) {
    use std::io::Write;
    let bytes = frame::encode(channel, kind, payload, 16 << 20).unwrap();
    // A core that is gone is not an error of the test: the watch under test sees it.
    let _ = writer.lock().unwrap().write_all(&bytes);
}

/// The hello result of a core that has the event stream.
fn hello() -> Value {
    let mut hello = std_hello();
    hello["methods"]
        .as_array_mut()
        .unwrap()
        .push(json!("machine.list"));
    hello
}

/// A live terminal record with the two labels that place it.
fn terminal(address: &str, space: &str, tab: &str) -> Value {
    json!({"address": address, "state": "live", "cols": 80, "rows": 24, "created_ms": 10,
           "labels": {"herdr.space": space, "herdr.tab": tab}})
}

/// The reply of `machine.list` with one connected machine, `box`.
fn one_machine(state: &str) -> Value {
    json!({"machines": [{"name": "box", "id": "box-id", "target": "me@box", "state": state}]})
}

/// Starts a fake core and a connection to it.
///
/// * `hello` - the hello result of the core.
/// * `terminals` - the terminal records of the subscription's first reply.
/// * `state` - what the core knows at the start.
/// * `limits` - the connection's limits.
///
/// Returns the rig and the connection.
fn start(hello: Value, terminals: Vec<Value>, state: State, limits: Limits) -> (Rig, Connection) {
    let state = Arc::new(Mutex::new(state));
    let (tx, rx) = mpsc::channel();
    let script_state = state.clone();
    let (connection, thread) = connect_with(limits, move |core| {
        serve(core, &script_state, hello, terminals, tx);
    });
    let writer = rx.recv().expect("the core's writer");
    let rig = Rig {
        state,
        writer,
        thread: Some(thread),
    };
    (rig, connection)
}

/// The fake core's loop: answers calls from `state` until the connection ends.
fn serve(
    core: &mut FakeCore,
    state: &Mutex<State>,
    hello: Value,
    terminals: Vec<Value>,
    writer_out: mpsc::Sender<Arc<Mutex<UnixStream>>>,
) {
    core.handshake_with(hello);
    let writer = Arc::new(Mutex::new(core.writer.try_clone().unwrap()));
    writer_out.send(writer.clone()).unwrap();
    while let Some(frame) = core.next_frame() {
        match (frame.channel, frame.kind) {
            (0, kind::DATA) => {
                let message: Value = serde_json::from_slice(&frame.payload).unwrap();
                let id = message["id"].as_u64().unwrap();
                let method = message["method"].as_str().unwrap().to_owned();
                let params = message["params"].clone();
                let mut s = state.lock().unwrap();
                *s.calls.entry(method.clone()).or_default() += 1;
                let body = match method.as_str() {
                    "events.subscribe" => {
                        Ok(json!({"channel": EVENTS, "seq": 1, "terminals": terminals}))
                    }
                    "machine.list" if s.list_fails => {
                        Err(json!({"code": -32000, "message": "busy"}))
                    }
                    "machine.list" => Ok(s.machines.clone()),
                    "doc.get" if params["name"] != "herdr-app" => {
                        let key = format!(
                            "{}|{}",
                            params["on"].as_str().unwrap_or_default(),
                            params["name"].as_str().unwrap_or_default()
                        );
                        if s.named_fails.contains(&key) {
                            Err(json!({"code": -32000, "message": "busy"}))
                        } else {
                            Ok(s.named
                                .get(&key)
                                .cloned()
                                .unwrap_or(json!({"value": null, "version": 0})))
                        }
                    }
                    "doc.get" => {
                        let name = params["on"].as_str().unwrap_or_default();
                        // The real core always answers with both fields (`DocGetResult`): the reader requires them.
                        Ok(json!({
                            "value": s.docs.get(name).cloned().unwrap_or(Value::Null),
                            "version": 1
                        }))
                    }
                    other => Err(json!({"code": -32601, "message": format!("no method {other}")})),
                };
                drop(s);
                let reply = match body {
                    Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                    Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
                };
                write_frame(&writer, 0, kind::DATA, reply.to_string().as_bytes());
            }
            (channel, kind::CLOSE) => state.lock().unwrap().closed.push(channel),
            _ => {}
        }
    }
}

/// A watch configuration for the tests: a short tick and the fixed epoch.
fn config() -> WatchConfig {
    let mut config = WatchConfig::new(ConnectionId::new("c1"), EPOCH);
    config.tick = Duration::from_secs(60);
    config.read_timeout = Duration::from_secs(5);
    config
}

/// A state with one connected machine and no documents.
fn state_with_machine() -> State {
    State {
        machines: one_machine("connected"),
        ..State::default()
    }
}

/// Waits until `check` holds, or fails the test after five seconds.
///
/// * `what` - what the test waits for, for the failure message.
/// * `check` - the condition.
fn until(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if check() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

/// The longest a test waits for something that should happen.
const WAIT: Duration = Duration::from_secs(5);
/// How long a test waits for something that should not happen.
const QUIET: Duration = Duration::from_millis(250);

/// The state of the first pane of the first machine's first workspace.
fn first_state(world: &World) -> ActivityState {
    world.machines[0].workspaces[0].tabs[0].panes[0]
        .activity
        .state
}

/// The first world is ready when the watch starts, and the status says so.
// TEST:herdr_watch[the_first_world_is_ready_at_once]
#[test]
fn the_first_world_is_ready_at_once() {
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a")],
        state_with_machine(),
        Limits::default(),
    );
    let watch = Watch::start(&connection, config()).unwrap();
    let world = watch.world();
    assert_eq!((world.epoch, world.seq), (EPOCH, 1));
    assert_eq!(world.backend.kind, BackendKind::Herdr);
    let names: Vec<_> = world.machines.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["fake", "box"]);
    assert_eq!(world.machines[0].workspaces[0].tabs[0].panes.len(), 1);
    assert_eq!(world.machines[1].id.machine.as_str(), "box-id");
    assert!(world.validate().is_ok());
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
            .any(|s| s.source == SourceKind::MachineList)
    );
    assert_eq!(
        status
            .sources
            .iter()
            .filter(|s| matches!(s.source, SourceKind::Document(_)))
            .count(),
        2,
        "a document of this machine and one of the connected machine"
    );
    // The first change tells the consumer that a snapshot replaced everything; nothing else came.
    assert_eq!(watch.next_change(WAIT), Some(Change::Resync));
    assert_eq!(watch.next_change(QUIET), None);
    // Asking for the first world needs no wait.
    assert!(watch.wait_newer(None, Duration::ZERO).is_some());
    drop(watch);
    drop(rig);
}

/// An event makes a newer world, and a quiet stream makes none.
// TEST:herdr_watch[a_status_event_makes_a_newer_world]
#[test]
fn a_status_event_makes_a_newer_world() {
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a")],
        state_with_machine(),
        Limits::default(),
    );
    let watch = Watch::start(&connection, config()).unwrap();
    assert_eq!(first_state(&watch.world()), ActivityState::Unknown);
    rig.status(2, "t1", "working");
    let world = watch
        .wait_newer(Some((EPOCH, 1)), WAIT)
        .expect("a newer world");
    assert_eq!((world.epoch, world.seq), (EPOCH, 2));
    assert_eq!(first_state(&world), ActivityState::Working);
    assert!(watch.wait_newer(Some((EPOCH, 2)), QUIET).is_none());
    // An epoch above the caller's counts as newer too: a new source is never skipped.
    assert!(
        watch
            .wait_newer(Some((EPOCH - 1, 99)), Duration::ZERO)
            .is_some()
    );
    // A title shows in the world; an event of a kind this build does not know changes nothing.
    rig.event(3, "title", "t1", json!({"title": "same"}));
    let world = watch
        .wait_newer(Some((EPOCH, 2)), WAIT)
        .expect("a title is shown");
    assert_eq!(
        world.machines[0].workspaces[0].tabs[0].panes[0]
            .title
            .as_deref(),
        Some("same")
    );
    rig.event(4, "future-kind", "t1", json!({}));
    assert!(watch.wait_newer(Some((EPOCH, 3)), QUIET).is_none());
    drop(watch);
    drop(rig);
}

/// Activity changes are queued in the order they happened, behind the first resync.
// TEST:herdr_watch[a_working_to_done_change_is_queued_in_order]
#[test]
fn a_working_to_done_change_is_queued_in_order() {
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a")],
        state_with_machine(),
        Limits::default(),
    );
    let watch = Watch::start(&connection, config()).unwrap();
    rig.status(2, "t1", "working");
    watch.wait_newer(Some((EPOCH, 1)), WAIT).unwrap();
    rig.status(3, "t1", "done");
    watch.wait_newer(Some((EPOCH, 2)), WAIT).unwrap();
    assert_eq!(watch.next_change(WAIT), Some(Change::Resync));
    let Some(Change::Activity(first)) = watch.next_change(WAIT) else {
        panic!("an activity change");
    };
    let Some(Change::Activity(second)) = watch.next_change(WAIT) else {
        panic!("a second activity change");
    };
    assert_eq!(first.pane.0.native, "t1");
    assert_eq!(
        (first.from.state, first.to.state),
        (ActivityState::Unknown, ActivityState::Working)
    );
    assert_eq!(
        (second.from.state, second.to.state),
        (ActivityState::Working, ActivityState::Done)
    );
    assert_eq!((first.seq, second.seq), (2, 3));
    assert_eq!(second.to.since, Some(3000));
    assert_eq!(watch.next_change(QUIET), None);
    drop(watch);
    drop(rig);
}

/// Missed events replace the world and ask the consumer to read everything again.
// TEST:herdr_watch[missed_events_queue_a_resync]
#[test]
fn missed_events_queue_a_resync() {
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a")],
        state_with_machine(),
        Limits::default(),
    );
    let watch = Watch::start(&connection, config()).unwrap();
    assert_eq!(watch.next_change(WAIT), Some(Change::Resync));
    let missed = json!({"method": "missed",
        "params": {"seq": 50, "terminals": [terminal("t7", "s1", "a"), terminal("t8", "s1", "a")]}});
    rig.push_bytes(format!("{missed}\n").as_bytes());
    let world = watch
        .wait_newer(Some((EPOCH, 1)), WAIT)
        .expect("a new world");
    let panes: Vec<_> = world.machines[0].workspaces[0].tabs[0]
        .panes
        .iter()
        .map(|p| p.id.0.native.as_str())
        .collect();
    assert_eq!(panes, ["t7", "t8"]);
    assert_eq!(watch.next_change(WAIT), Some(Change::Resync));
    drop(watch);
    drop(rig);
}

/// Dropping the watch tells the core to close the event channel.
// TEST:herdr_watch[dropping_the_watch_closes_the_event_channel]
#[test]
fn dropping_the_watch_closes_the_event_channel() {
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a")],
        state_with_machine(),
        Limits::default(),
    );
    let watch = Watch::start(&connection, config()).unwrap();
    assert!(rig.state.lock().unwrap().closed.is_empty());
    drop(watch);
    until("the event channel to be closed", || {
        rig.state.lock().unwrap().closed.contains(&EVENTS)
    });
    // The connection itself is still usable: only the watch's channel went away.
    let reply = connection
        .call(
            "machine.list",
            json!({}),
            dogr_shell::CallOptions::default(),
        )
        .unwrap();
    assert_eq!(reply["machines"][0]["name"], "box");
    drop(connection);
    drop(rig);
}

/// A lost core ends the watch, and the last world stays readable.
// TEST:herdr_watch[a_lost_core_ends_the_watch_and_keeps_the_last_world]
#[test]
fn a_lost_core_ends_the_watch_and_keeps_the_last_world() {
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a")],
        state_with_machine(),
        Limits::default(),
    );
    let watch = Watch::start(&connection, config()).unwrap();
    rig.status(2, "t1", "working");
    watch.wait_newer(Some((EPOCH, 1)), WAIT).unwrap();
    rig.hang_up();
    until("the watch to end", || {
        watch.status().state != WatchState::Live
    });
    let WatchState::Ended(error) = watch.status().state else {
        panic!("the watch ended");
    };
    assert_eq!(error.kind, ErrorKind::Closed);
    let world = watch.world();
    assert_eq!(
        (world.seq, first_state(&world)),
        (2, ActivityState::Working)
    );
    // A caller that waits for a newer world is not held up by an ended watch; changes already queued stay readable.
    let started = Instant::now();
    assert!(watch.wait_newer(Some((EPOCH, 2)), WAIT).is_none());
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(watch.next_change(WAIT), Some(Change::Resync));
    assert!(matches!(watch.next_change(WAIT), Some(Change::Activity(_))));
    assert_eq!(watch.next_change(WAIT), None);
    drop(watch);
    drop(connection);
    drop(rig);
}

/// A failed read keeps the old machines and marks the source stale instead of dropping them.
// TEST:herdr_watch[a_failed_machine_list_keeps_the_machines_and_marks_the_source_stale]
#[test]
fn a_failed_machine_list_keeps_the_machines_and_marks_the_source_stale() {
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a")],
        state_with_machine(),
        Limits::default(),
    );
    let watch = Watch::start(&connection, config()).unwrap();
    let good_at = watch
        .status()
        .sources
        .iter()
        .find(|s| s.source == SourceKind::MachineList)
        .and_then(|s| s.last_good_ms)
        .expect("a first good read");
    rig.set(|s| s.list_fails = true);
    let before = rig.calls("machine.list");
    // A document event makes the watch read again.
    rig.event(2, "doc", "", json!({"name": "herdr-app"}));
    until("the list to be read again", || {
        rig.calls("machine.list") > before
    });
    until("the source to be marked stale", || {
        watch
            .status()
            .sources
            .iter()
            .any(|s| s.source == SourceKind::MachineList && !s.healthy)
    });
    let status = watch.status();
    let list = status
        .sources
        .iter()
        .find(|s| s.source == SourceKind::MachineList)
        .unwrap();
    assert_eq!(
        list.last_good_ms,
        Some(good_at),
        "the time of the last good read is kept"
    );
    assert_eq!(status.state, WatchState::Live);
    let names: Vec<_> = watch
        .world()
        .machines
        .iter()
        .map(|m| m.name.clone())
        .collect();
    assert_eq!(names, ["fake", "box"], "the machines stay");
    // When the core recovers the source is healthy again.
    rig.set(|s| s.list_fails = false);
    rig.event(3, "doc", "", json!({"name": "herdr-app"}));
    until("the source to recover", || {
        watch
            .status()
            .sources
            .iter()
            .any(|s| s.source == SourceKind::MachineList && s.healthy)
    });
    drop(watch);
    drop(rig);
}

/// The slow tick asks for the machine list again, because machines change without an event.
// TEST:herdr_watch[the_tick_picks_up_a_machine_that_changed]
#[test]
fn the_tick_picks_up_a_machine_that_changed() {
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a")],
        state_with_machine(),
        Limits::default(),
    );
    let mut config = config();
    config.tick = Duration::from_millis(100);
    let watch = Watch::start(&connection, config).unwrap();
    assert_eq!(watch.world().machines[1].link, LinkState::Connected);
    rig.set(|s| s.machines = one_machine("needs_login"));
    let world = watch
        .wait_newer(Some((EPOCH, 1)), WAIT)
        .expect("a newer world");
    assert_eq!(world.machines[1].link, LinkState::NeedsLogin);
    // A machine that is not connected has no document read for it.
    until("the document source to go away", || {
        !watch.status().sources.iter().any(
            |s| matches!(&s.source, SourceKind::Document(id) if id.machine.as_str() == "box-id"),
        )
    });
    // A machine that left the list leaves the world.
    rig.set(|s| s.machines = json!({"machines": []}));
    let world = watch
        .wait_newer(Some((EPOCH, 2)), WAIT)
        .expect("a newer world");
    assert_eq!(world.machines.len(), 1);
    drop(watch);
    drop(rig);
}

/// `refresh` reads everything again at once, without waiting for the tick.
// TEST:herdr_watch[refresh_reads_again_at_once]
#[test]
fn refresh_reads_again_at_once() {
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a")],
        state_with_machine(),
        Limits::default(),
    );
    let watch = Watch::start(&connection, config()).unwrap();
    rig.set(|s| s.machines = one_machine("unreachable"));
    assert!(
        watch.wait_newer(Some((EPOCH, 1)), QUIET).is_none(),
        "the tick is a minute away"
    );
    watch.refresh();
    let world = watch
        .wait_newer(Some((EPOCH, 1)), WAIT)
        .expect("a newer world");
    assert_eq!(world.machines[1].link, LinkState::Unreachable);
    drop(watch);
    drop(rig);
}

/// A document event reads the layout documents again, and they give names and order.
// TEST:herdr_watch[a_document_event_reads_the_documents_again]
#[test]
fn a_document_event_reads_the_documents_again() {
    let mut state = state_with_machine();
    state.docs.insert(
        String::new(),
        json!({"spaces": [{"id": "s1", "name": "Alpha", "tabs": [{"id": "a", "name": "Shell"}]}]}),
    );
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a")],
        state,
        Limits::default(),
    );
    let watch = Watch::start(&connection, config()).unwrap();
    let space = &watch.world().machines[0].workspaces[0];
    assert_eq!(
        (space.label.as_str(), space.tabs[0].label.as_str()),
        ("Alpha", "Shell")
    );
    rig.set(|s| {
        s.docs.insert(
            String::new(),
            json!({"spaces": [{"id": "s1", "name": "Beta", "tabs": [{"id": "a", "name": "Shell"}]}]}),
        );
    });
    rig.event(2, "doc", "", json!({"name": "herdr-app"}));
    let world = watch
        .wait_newer(Some((EPOCH, 1)), WAIT)
        .expect("a newer world");
    assert_eq!(world.machines[0].workspaces[0].label, "Beta");
    drop(watch);
    drop(rig);
}

/// A terminal that carries the caller's label is listed apart, in no workspace.
// TEST:herdr_watch[the_unplaced_label_is_passed_on]
#[test]
fn the_unplaced_label_is_passed_on() {
    let mut helper = terminal("t2", "s1", "a");
    helper["labels"]["dogr.hidden"] = json!("1");
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a"), helper],
        state_with_machine(),
        Limits::default(),
    );
    let mut config = config();
    config.unplaced_label = Some("dogr.hidden".to_owned());
    let watch = Watch::start(&connection, config).unwrap();
    let machine = &watch.world().machines[0];
    assert_eq!(machine.unplaced.len(), 1);
    assert_eq!(machine.unplaced[0].id.0.native, "t2");
    assert_eq!(machine.workspaces[0].tabs[0].panes.len(), 1);
    drop(watch);
    drop(rig);
}

/// A line longer than the limit ends the watch with a limit error, not a crash or an endless buffer.
// TEST:herdr_watch[an_oversize_event_line_ends_the_watch]
#[test]
fn an_oversize_event_line_ends_the_watch() {
    let limits = Limits {
        line_bytes: 2048,
        ..Limits::default()
    };
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a")],
        state_with_machine(),
        limits,
    );
    let watch = Watch::start(&connection, config()).unwrap();
    rig.push_bytes(&[b'x'; 4096]);
    until("the watch to end", || {
        watch.status().state != WatchState::Live
    });
    let WatchState::Ended(error) = watch.status().state else {
        panic!("the watch ended");
    };
    assert_eq!(error.kind, ErrorKind::LimitExceeded);
    assert_eq!(watch.world().seq, 1, "the last good world stays");
    drop(watch);
    drop(rig);
}

/// A core without the event stream cannot be watched: the caller gets a typed error and may poll instead.
// TEST:herdr_watch[a_core_without_events_cannot_be_watched]
#[test]
fn a_core_without_events_cannot_be_watched() {
    let mut old = std_hello();
    old["methods"] = json!(["hello", "terminal.list", "doc.get"]);
    let (rig, connection) = start(old, Vec::new(), State::default(), Limits::default());
    let Err(error) = Watch::start(&connection, config()) else {
        panic!("no watch");
    };
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert_eq!(
        rig.calls("events.subscribe"),
        0,
        "nothing was asked of the core"
    );
    drop(connection);
    drop(rig);
}

/// The caller's own documents are read from every machine, a machine that is not connected is listed with no
/// document, and the snapshot follows document events without moving the world's counter.
// TEST:herdr_watch[named_documents_are_read_and_follow_changes]
#[test]
fn named_documents_are_read_and_follow_changes() {
    let mut state = State {
        machines: json!({"machines": [
            {"name": "box", "id": "box-id", "target": "me@box", "state": "connected"},
            {"name": "far", "id": "far-id", "target": "me@far", "state": "unreachable"},
        ]}),
        ..State::default()
    };
    state
        .named
        .insert("|notes".into(), json!({"value": {"a": 1}, "version": 3}));
    state
        .named
        .insert("box|notes".into(), json!({"value": {"b": 2}, "version": 1}));
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a")],
        state,
        Limits::default(),
    );
    let mut config = config();
    config.documents = vec!["notes".to_owned()];
    let watch = Watch::start(&connection, config).unwrap();
    let scoped =
        |native: &str| ScopedMachineId::new(ConnectionId::new("c1"), MachineId::new(native));

    // Every machine has an entry, in the order of the list; the one that is not connected was not asked.
    let first = watch.documents();
    assert_eq!((first.epoch, first.seq), (EPOCH, 1));
    let versions: Vec<_> = first
        .entries
        .iter()
        .map(|e| {
            (
                e.machine.machine.as_str(),
                e.document.as_ref().map(|d| d.version),
            )
        })
        .collect();
    assert_eq!(
        versions,
        [("core-1", Some(3)), ("box-id", Some(1)), ("far-id", None)]
    );
    assert_eq!(
        first.get(&scoped("core-1"), "notes").unwrap().value,
        json!({"a": 1})
    );
    assert!(first.get(&scoped("core-1"), "other").is_none());
    let named_sources = |watch: &Watch| {
        watch
            .status()
            .sources
            .iter()
            .filter(|s| matches!(s.source, SourceKind::NamedDocument(..)))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(named_sources(&watch).len(), 2);

    // Terminal activity moves the world and leaves the documents alone.
    rig.status(2, "t1", "working");
    watch.wait_newer(Some((EPOCH, 1)), WAIT).unwrap();
    assert!(
        watch
            .wait_documents_newer(Some((EPOCH, 1)), QUIET)
            .is_none()
    );

    // A document event with a changed document makes a newer snapshot.
    rig.set(|s| {
        s.named
            .insert("|notes".into(), json!({"value": {"a": 2}, "version": 4}));
    });
    rig.event(3, "doc", "", json!({"name": "notes"}));
    let second = watch
        .wait_documents_newer(Some((EPOCH, 1)), WAIT)
        .expect("a newer snapshot");
    assert_eq!(second.seq, 2);
    assert_eq!(second.get(&scoped("core-1"), "notes").unwrap().version, 4);

    // A read that fails leaves no document (never an empty one) and marks its source stale.
    rig.set(|s| s.named_fails.push("box|notes".into()));
    rig.event(4, "doc", "", json!({"name": "notes"}));
    let third = watch
        .wait_documents_newer(Some((EPOCH, 2)), WAIT)
        .expect("a snapshot without the failed document");
    assert!(third.get(&scoped("box-id"), "notes").is_none());
    assert_eq!(third.entries.len(), 3, "the machine keeps its entry");
    assert!(named_sources(&watch).iter().any(|s| {
        matches!(&s.source, SourceKind::NamedDocument(id, _) if id.machine.as_str() == "box-id")
            && !s.healthy
    }));
    drop(watch);
    drop(rig);
}

/// A reply that has no version, or no value, is a damaged read: no document is listed, never version 0 or a deletion,
/// and the source is marked stale.
// TEST:herdr_watch[a_damaged_document_reply_is_a_failed_read]
#[test]
fn a_damaged_document_reply_is_a_failed_read() {
    let mut state = State::default();
    state
        .named
        .insert("|notes".into(), json!({"value": {"a": 1}}));
    state.named.insert("|other".into(), json!({"version": 2}));
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a")],
        state,
        Limits::default(),
    );
    let mut config = config();
    config.documents = vec!["notes".to_owned(), "other".to_owned()];
    let watch = Watch::start(&connection, config).unwrap();

    let snapshot = watch.documents();
    assert_eq!(snapshot.entries.len(), 2, "both names keep their entry");
    assert!(snapshot.entries.iter().all(|e| e.document.is_none()));
    let unhealthy = watch
        .status()
        .sources
        .iter()
        .filter(|s| matches!(s.source, SourceKind::NamedDocument(..)) && !s.healthy)
        .count();
    assert_eq!(unhealthy, 2);
    drop(watch);
    drop(rig);
}

/// With no names given the watch reads no document of the caller's and publishes an empty snapshot.
// TEST:herdr_watch[named_documents_are_read_and_follow_changes]
#[test]
fn without_names_no_document_is_read() {
    let (rig, connection) = start(
        hello(),
        vec![terminal("t1", "s1", "a")],
        state_with_machine(),
        Limits::default(),
    );
    let watch = Watch::start(&connection, config()).unwrap();
    let snapshot = watch.documents();
    assert_eq!((snapshot.seq, snapshot.entries.len()), (0, 0));
    assert_eq!(rig.calls("doc.get"), 2, "only the layout documents");
    drop(watch);
    drop(rig);
}

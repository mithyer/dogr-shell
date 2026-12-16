//! The terminal commands against a fake herdr-core: what each command sends in the core's words, what the
//! answer looks like, and what is refused before anything is sent.
//!
//! Nothing here starts a real herdr-core, and every name and id is made up. The real core is checked by
//! `commands_herdr_live.rs`.
#![cfg(all(unix, feature = "herdr"))]

mod common;

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use common::{FakeCore, connect, std_hello};
use dogr_shell::commands::{
    Command, CommandName, ExecJob, FileSaved, HistoryCopied, Key, LayoutAction, MachineAdd,
    ReadKind, ReadScope, Reply, Terminals, WaitReason, WaitSpec,
};
use dogr_shell::herdr::HerdrLive;
use dogr_shell::herdr::frame::{self, kind};
use dogr_shell::live::{Route, StartOptions, Terminal};
use dogr_shell::{
    ActionRequired, ActivityState, CallOptions, ConnectionId, ErrorKind, HistoryAnchor,
    HistoryFetch, HistoryRange, HistorySearch, HistoryState, HistoryTarget, MachineId, PaneId,
    ScopedMachineId, Size,
};
use dogr_shell::{EditFile, LinkState, Origin, ReadFile, TextEdit, WriteFile};
use serde_json::{Value, json};

/// The first channel number the fake core gives to an event stream. Every later subscription gets the next number: a
/// real core never gives a number that is still open, and each `ls` of the commands starts a watch whose worker thread
/// may still hold the channel of the one before when the next call arrives.
const EVENTS: u32 = 5;

/// The wire calls the fake core received, in order.
type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// The test's hold on a running fake core.
struct Rig {
    /// Every call the library made.
    calls: Calls,
    /// The thread of the fake core.
    thread: Option<JoinHandle<()>>,
}

impl Rig {
    /// The calls of one method, as their parameters.
    ///
    /// * `method` - the method name.
    fn of(&self, method: &str) -> Vec<Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| p.clone())
            .collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The hello result of a core that has every method the commands use, minus `without`.
///
/// * `without` - methods the core does not list.
fn hello(without: &[&str]) -> Value {
    let mut hello = std_hello();
    let methods = hello["methods"].as_array_mut().unwrap();
    for extra in [
        "terminal.rm",
        "terminal.keep",
        "terminal.send",
        "terminal.keys",
        "terminal.interrupt",
        "terminal.read",
        "terminal.wait",
        "file.read",
        "file.edit",
        "file.write",
    ] {
        methods.push(json!(extra));
    }
    methods.retain(|m| !without.contains(&m.as_str().unwrap()));
    hello
}

/// The hello result of a dogr-backend: a core that also lists the paged history calls and announces the features
/// that go with them, minus the methods and features in `without`.
///
/// * `without` - methods and features the backend does not announce.
fn dogr_hello(without: &[&str]) -> Value {
    let mut hello = hello(&[]);
    let methods = hello["methods"].as_array_mut().unwrap();
    for extra in [
        "terminal.history.metrics",
        "terminal.history.fetch",
        "terminal.history.copy",
        "terminal.history.search",
    ] {
        methods.push(json!(extra));
    }
    methods.retain(|m| !without.contains(&m.as_str().unwrap()));
    let features = hello["features"].as_array_mut().unwrap();
    for extra in ["paged_history", "disk_search"] {
        features.push(json!(extra));
    }
    features.retain(|f| !without.contains(&f.as_str().unwrap()));
    hello
}

/// A live terminal record with the two labels that place it.
fn terminal(address: &str) -> Value {
    json!({"address": address, "state": "live", "cols": 80, "rows": 24, "created_ms": 10,
           "labels": {"herdr.space": "work", "herdr.tab": "one"}})
}

/// A live terminal record that also says what its program is doing.
///
/// * `address` - the terminal's address.
/// * `status` - the program's status word.
fn terminal_with_status(address: &str, status: &str) -> Value {
    let mut record = terminal(address);
    record["status"] = json!({ "state": status });
    record
}

/// Writes one frame to the shared writer.
fn write_frame(writer: &Mutex<UnixStream>, channel: u32, kind: u8, payload: &[u8]) {
    let bytes = frame::encode(channel, kind, payload, 16 << 20).unwrap();
    let _ = writer.lock().unwrap().write_all(&bytes);
}

/// The fake core's loop: records every call and answers the ones the commands and the watch make.
///
/// * `core` - the other end of the connection.
/// * `hello` - the hello result.
/// * `calls` - where to record the calls.
fn serve(core: &mut FakeCore, hello: Value, calls: &Mutex<Vec<(String, Value)>>) {
    core.handshake_with(hello);
    let writer = Arc::new(Mutex::new(core.writer.try_clone().unwrap()));
    let mut subscriptions = 0;
    // How many times the core was asked to wait on `t1`: its first answer is a status nobody asked for.
    let mut t1_waits = 0;
    while let Some(frame) = core.next_frame() {
        if (frame.channel, frame.kind) != (0, kind::DATA) {
            continue;
        }
        let message: Value = serde_json::from_slice(&frame.payload).unwrap();
        let id = message["id"].as_u64().unwrap();
        let method = message["method"].as_str().unwrap().to_owned();
        let params = message["params"].clone();
        calls.lock().unwrap().push((method.clone(), params.clone()));
        let result = match method.as_str() {
            "events.subscribe" => {
                subscriptions += 1;
                json!({"channel": EVENTS + subscriptions, "seq": 1,
                    "terminals": [terminal_with_status("t1", "working"),
                        terminal_with_status("t2", "idle")]})
            }
            // One added machine, so a list shows the host and one more.
            "machine.list" => json!({"machines": [{"name": "box", "id": "box-id",
                "target": "me@box", "host": "boxhost", "state": "connected", "version": "1.2.3"}]}),
            "machine.add" => json!({"name": "new", "id": "new-id", "target": "me@new",
                "host": "newhost", "state": "connecting"}),
            "machine.connect" => json!({"name": "box", "id": "box-id", "target": "me@box",
                "host": "boxhost", "state": "connected", "version": "1.2.3"}),
            "machine.rm" => json!({"removed": "box"}),
            // A name the fake core already has is refused as the real one does, with its own kind.
            "machine.rename" if params["new_name"] == "taken" => {
                let error = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000,
                    "message": "name taken", "data": {"kind": "name_taken"}}});
                write_frame(&writer, 0, kind::DATA, error.to_string().as_bytes());
                continue;
            }
            "machine.rename" => json!({"name": params["new_name"], "id": "box-id",
                "target": "me@box", "host": "boxhost", "state": "connected", "version": "1.2.3"}),
            "doc.get" if params["name"] == "notes" => json!({"value": {"a": 1}, "version": 3}),
            "doc.get" => json!({"value": null, "version": 1}),
            // A write that names version 9 is stale, as the real core says it with its own kind; every other write
            // moves the version up by one.
            "doc.set" if params["version"] == 9 => {
                let error = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000,
                    "message": "version is old", "data": {"kind": "conflict"}}});
                write_frame(&writer, 0, kind::DATA, error.to_string().as_bytes());
                continue;
            }
            "doc.set" => json!({"version": params["version"].as_u64().unwrap() + 1}),
            // A file whose name ends with `fresh` is not there, as the real core says it; any other has lines. A file
            // that is a folder is "not a regular file", which the real core says as invalid parameters.
            "file.read" if params["path"].as_str().unwrap_or("").ends_with("fresh") => {
                let error = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000,
                    "message": "no file", "data": {"kind": "not_found"}}});
                write_frame(&writer, 0, kind::DATA, error.to_string().as_bytes());
                continue;
            }
            "file.read" => json!({"text": "a\nb\n", "first": 1, "last": 2, "lines": 5}),
            // A write answers with the path made from the folder and the name, and the size of the bytes it got (the
            // content is base64: three bytes for every four characters, less the padding).
            "file.write" => {
                let data = params["data"].as_str().unwrap_or("");
                let padding = data.bytes().rev().take_while(|b| *b == b'=').count();
                json!({
                    "path": format!("{}/{}", params["cwd"].as_str().unwrap_or(""), params["path"].as_str().unwrap_or("")),
                    "bytes": data.len() / 4 * 3 - padding,
                })
            }
            // A file whose name says `twice` has an old text that is found twice, as the real core says it; any other
            // file is edited, and the path that comes back is made from the folder and the name.
            "file.edit" if params["path"] == "twice" => {
                let error = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000,
                    "message": "the old text is in the file 2 times", "data": {"kind": "edit_failed"}}});
                write_frame(&writer, 0, kind::DATA, error.to_string().as_bytes());
                continue;
            }
            "file.edit" => json!({
                "path": format!("{}/{}", params["cwd"].as_str().unwrap_or(""), params["path"].as_str().unwrap_or("")),
                "bytes": 7,
            }),
            // What the program wrote depends on its first word, so a test can pick the ending it wants (the streams
            // are base64: "hi\n", "oops" and one byte that is not text).
            "machine.exec" => match params["argv"][0].as_str() {
                Some("bad") => json!({"code": 2, "stdout": "", "stderr": "b29wcw==",
                    "truncated": false, "timed_out": false, "ms": 5}),
                Some("raw") => json!({"code": 0, "stdout": "/w==", "stderr": "",
                    "truncated": true, "timed_out": false, "ms": 6}),
                _ => json!({"code": 0, "stdout": "aGkK", "stderr": "",
                    "truncated": false, "timed_out": false, "ms": 4}),
            },
            "terminal.run" => json!({"address": "t9"}),
            // The path is made from the name, so a test can tell what was asked from what came back.
            "terminal.put" => json!({
                "path": format!("/tmp/dogr/{}", params["name"].as_str().unwrap_or("")),
                "bytes": 0,
            }),
            // The four history calls answer with the smallest result each one can have.
            "terminal.history.metrics" => json!({"alt_screen": false, "base_seq": 3,
                "live_start_seq": 41, "state": "ok", "total_visual_rows": 120}),
            "terminal.history.fetch" => json!({"rows": [], "styles": [], "links": [],
                "clamped": false, "has_more_before": false, "has_more_after": false,
                "live_start_seq": 41}),
            "terminal.history.copy" => json!({"text": "ror\nsecond"}),
            "terminal.history.search" => json!({"items": [], "done": true, "scanned_lines": 10}),
            "terminal.send" => json!({"turn": 1, "started": true}),
            "terminal.keys" => json!({"turn": 2}),
            "terminal.interrupt" => json!({"outcome": "stopped", "key": "ctrl+c"}),
            "terminal.rm" => json!({"removed": "t1"}),
            // The text depends on how much history is asked for, so a test can tell the two answers apart.
            "terminal.read" if params["lines"] == 0 => {
                json!({"text": "screen", "complete": true, "how": "screen"})
            }
            "terminal.read" if params["lines"] == 999 => {
                json!({"text": "busy", "complete": false, "how": "screen", "why": "working"})
            }
            "terminal.read" => {
                json!({"text": "history\nscreen", "complete": true, "how": "history"})
            }
            // What the wait ends with depends on the terminal, so a test can pick the ending it wants.
            "terminal.wait" => match params["terminal"].as_str() {
                Some("t1") => {
                    t1_waits += 1;
                    // The program stops to ask something (not wanted by a wait for `idle`), then goes idle.
                    let status = if t1_waits == 1 { "blocked" } else { "idle" };
                    json!({"terminal": "t1", "ended": true, "reason": "status", "status": status})
                }
                Some("t3") => json!({"terminal": "t3", "ended": true, "reason": "exit",
                    "status": "idle", "exit_code": 3}),
                Some("t5") => json!({"terminal": "t5", "ended": true, "reason": "output",
                    "status": "working"}),
                Some("t6") => json!({"terminal": "t6", "ended": true, "reason": "exit",
                    "status": "idle", "signal": 9}),
                _ => json!({"terminal": "t4", "ended": false, "reason": "timeout",
                    "status": "working"}),
            },
            _ => json!({}),
        };
        let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
        write_frame(&writer, 0, kind::DATA, reply.to_string().as_bytes());
    }
}

/// Starts a fake core and the [`HerdrLive`] on its connection.
///
/// * `hello` - the hello result of the core.
fn start(hello: Value) -> (Rig, HerdrLive) {
    let calls: Calls = Arc::default();
    let script_calls = calls.clone();
    let (tx, rx) = mpsc::channel::<()>();
    let (conn, thread) = connect(move |core| {
        let _ = tx.send(());
        serve(core, hello, &script_calls);
    });
    rx.recv().unwrap();
    let id = ConnectionId::new("c1");
    let host = ScopedMachineId::new(id.clone(), MachineId::new("core-1"));
    let live = HerdrLive::with_host(conn, id, host, Route::UNIX_SOCKET);
    (
        Rig {
            calls,
            thread: Some(thread),
        },
        live,
    )
}

/// Calls that fail fast when the fake stays silent.
fn quick() -> CallOptions {
    CallOptions::with_timeout(Duration::from_secs(5))
}

/// The terminal `t1` of the core's own machine.
fn t1(live: &HerdrLive) -> Terminal {
    live.terminal("herdr:t1").unwrap()
}

/// Every command goes through `execute` and arrives as the core's own call; the answers name the command.
// TEST:commands_herdr[every_command_is_answered_by_the_fake_core]
#[test]
fn every_command_is_answered_by_the_fake_core() {
    let (rig, live) = start(hello(&[]));
    let t = t1(&live);
    let run = |command: Command| live.execute(&command, quick()).unwrap();

    let Reply::Ls(entries) = run(Command::Ls) else {
        panic!("not a list")
    };
    let texts: Vec<&str> = entries.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(texts, ["herdr:t1", "herdr:t2"]);
    assert_eq!(entries[0].pane.id.0.native, "t1");

    let Reply::Get(entry) = run(Command::Get {
        terminal: t.clone(),
    }) else {
        panic!("not an entry")
    };
    assert_eq!(entry.text, "herdr:t1");

    let mut options = StartOptions::new();
    options.argv = vec!["pi".into()];
    let Reply::Run(started) = run(Command::Run { options }) else {
        panic!("not a terminal")
    };
    assert_eq!(started.to_string(), "herdr:t9");
    assert_eq!(rig.of("terminal.run"), [json!({"argv": ["pi"]})]);

    assert_eq!(
        run(Command::Kill {
            terminal: t.clone()
        }),
        Reply::Kill
    );
    assert_eq!(rig.of("terminal.kill"), [json!({"terminal": "t1"})]);

    assert_eq!(
        run(Command::Rm {
            terminal: t.clone()
        }),
        Reply::Rm
    );
    assert_eq!(rig.of("terminal.rm"), [json!({"terminal": "t1"})]);

    let labels = vec![
        ("a".to_owned(), "1".to_owned()),
        ("b".to_owned(), String::new()),
    ];
    let label = Command::Label {
        terminal: t.clone(),
        labels,
    };
    assert_eq!(run(label), Reply::Label);
    assert_eq!(
        rig.of("terminal.label"),
        [json!({"terminal": "t1", "labels": {"a": "1", "b": ""}})]
    );

    assert_eq!(
        run(Command::Keep {
            terminal: t.clone(),
            keep: true
        }),
        Reply::Keep
    );
    assert_eq!(
        rig.of("terminal.keep"),
        [json!({"terminal": "t1", "keep": true})]
    );

    let send = Command::Send {
        terminal: t.clone(),
        text: "ls -l".into(),
        submit: true,
    };
    assert_eq!(run(send), Reply::Send);
    assert_eq!(
        rig.of("terminal.send"),
        [json!({"terminal": "t1", "text": "ls -l"})]
    );

    let keys = vec![
        "ctrl+c".parse::<Key>().unwrap(),
        "shift+left".parse().unwrap(),
    ];
    assert_eq!(
        run(Command::Keys {
            terminal: t.clone(),
            keys
        }),
        Reply::Keys
    );
    assert_eq!(
        rig.of("terminal.keys"),
        [json!({"terminal": "t1", "keys": ["ctrl+c", "shift+left"]})]
    );

    assert_eq!(
        run(Command::Interrupt {
            terminal: t.clone()
        }),
        Reply::Interrupt
    );
    assert_eq!(rig.of("terminal.interrupt"), [json!({"terminal": "t1"})]);

    let Reply::Read(read) = run(Command::Read {
        terminal: t,
        scope: ReadScope::Default,
    }) else {
        panic!("not a text")
    };
    assert_eq!(
        (read.text.as_str(), read.kind),
        ("screen", ReadKind::Screen)
    );
    assert_eq!(
        rig.of("terminal.read"),
        [json!({"terminal": "t1", "lines": 0})]
    );

    let Reply::Wait(wait) = run(Command::Wait {
        terminal: live.terminal("herdr:t3").unwrap(),
        spec: WaitSpec::exit(),
    }) else {
        panic!("not a wait")
    };
    assert_eq!((wait.reason, wait.exit_code), (WaitReason::Exit, Some(3)));
}

/// `read` asks the core for the screen or for a number of history lines, says what it got, and refuses the Rex way
/// (the whole scrollback) without a call.
// TEST:commands_herdr[read_asks_for_lines_and_refuses_the_whole_scrollback]
#[test]
fn read_asks_for_lines_and_refuses_the_whole_scrollback() {
    let (rig, live) = start(hello(&[]));
    let t = t1(&live);
    let history = live.read(&t, ReadScope::Lines(30), quick()).unwrap();
    assert_eq!(history.text, "history\nscreen");
    assert_eq!(history.kind, ReadKind::History);
    assert!(history.complete && history.note.is_none());
    // A screen the core could not scroll comes back incomplete, with the core's reason.
    let busy = live.read(&t, ReadScope::Lines(999), quick()).unwrap();
    assert_eq!(busy.kind, ReadKind::Screen);
    assert!(!busy.complete);
    assert_eq!(busy.note.as_deref(), Some("working"));
    assert_eq!(
        rig.of("terminal.read"),
        [
            json!({"terminal": "t1", "lines": 30}),
            json!({"terminal": "t1", "lines": 999})
        ]
    );
    // The whole scrollback is not something this core can give; nothing goes on the wire.
    let error = live.read(&t, ReadScope::All, quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert_eq!(rig.of("terminal.read").len(), 2);
    // A core without the method answers `Unsupported` too.
    let (_rig, old) = start(hello(&["terminal.read"]));
    assert!(!old.supports(CommandName::Read));
    let error = old
        .read(&t1(&old), ReadScope::Default, quick())
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
}

/// `wait` hands the conditions to the core's own wait and turns its answer into one of ours: an ending with the exit
/// code or the signal, a text, a wanted activity (an unwanted one is waited out) and the limit.
// TEST:commands_herdr[wait_ends_on_the_first_condition_that_holds]
#[test]
fn wait_ends_on_the_first_condition_that_holds() {
    let (rig, live) = start(hello(&[]));
    let spec = |states: Vec<ActivityState>, output: Option<&str>, timeout_ms| WaitSpec {
        states,
        output: output.map(str::to_owned),
        timeout_ms,
    };
    let at = |text: &str| live.terminal(text).unwrap();

    // The program's ending, with the exit code the core reports.
    let ended = live
        .wait(&at("herdr:t3"), &WaitSpec::exit(), quick())
        .unwrap();
    assert_eq!(ended.reason, WaitReason::Exit);
    assert_eq!(ended.exit_code, Some(3));
    assert_eq!(ended.signal, None);
    let killed = live
        .wait(&at("herdr:t6"), &WaitSpec::exit(), quick())
        .unwrap();
    assert_eq!((killed.reason, killed.signal), (WaitReason::Exit, Some(9)));

    // A text: it goes to the core as it is, and the answer says a text ended the wait.
    let printed = live
        .wait(
            &at("herdr:t5"),
            &spec(vec![], Some("ready"), 60_000),
            quick(),
        )
        .unwrap();
    assert_eq!(printed.reason, WaitReason::Output);
    let calls = rig.of("terminal.wait");
    assert_eq!(calls[2]["output"], "ready");
    assert!(calls[0].get("output").is_none());
    // The limit goes over as seconds (a float), counted down from what is left.
    let seconds = calls[0]["timeout"].as_f64().unwrap();
    assert!(seconds > 170.0 && seconds <= 180.0, "{seconds}");

    // `t1` is working. The core ends its wait when the program blocks, which a wait for `idle` did not ask for, so
    // the wait goes on and ends at the second answer, with the activity it asked for.
    let before = rig.of("terminal.wait").len();
    let idle = live
        .wait(
            &at("herdr:t1"),
            &spec(vec![ActivityState::Idle], None, 60_000),
            quick(),
        )
        .unwrap();
    assert_eq!(idle.reason, WaitReason::State);
    assert_eq!(idle.state, Some(ActivityState::Idle));
    assert_eq!(rig.of("terminal.wait").len(), before + 2);
}

/// An activity that already holds ends the wait at once: the core's own wait only reacts to a change.
// TEST:commands_herdr[wait_looks_at_an_activity_that_already_holds]
#[test]
fn wait_looks_at_an_activity_that_already_holds() {
    let (rig, live) = start(hello(&[]));
    // `t2` is idle.
    let spec = WaitSpec {
        states: vec![ActivityState::Done, ActivityState::Idle],
        output: None,
        timeout_ms: 60_000,
    };
    let outcome = live
        .wait(&live.terminal("herdr:t2").unwrap(), &spec, quick())
        .unwrap();
    assert_eq!(outcome.reason, WaitReason::State);
    assert_eq!(outcome.state, Some(ActivityState::Idle));
    assert!(rig.of("terminal.wait").is_empty());
}

/// The limit is an answer and not an error; what cannot be waited for is refused before anything is sent, and a core
/// without the method answers `Unsupported`.
// TEST:commands_herdr[wait_gives_up_at_its_limit]
#[test]
fn wait_gives_up_at_its_limit() {
    let (rig, live) = start(hello(&[]));
    let short = WaitSpec {
        states: vec![],
        output: None,
        timeout_ms: 1_500,
    };
    let outcome = live
        .wait(&live.terminal("herdr:t4").unwrap(), &short, quick())
        .unwrap();
    assert_eq!(outcome.reason, WaitReason::Timeout);
    assert_eq!(outcome.state, Some(ActivityState::Working));
    assert!((rig.of("terminal.wait")[0]["timeout"].as_f64().unwrap() - 1.5).abs() < 0.1);

    // `working` is what a wait lets pass, and no limit is no wait: both are refused with nothing on the wire.
    let calls = rig.of("terminal.wait").len();
    let t = live.terminal("herdr:t4").unwrap();
    let working = WaitSpec {
        states: vec![ActivityState::Working],
        ..WaitSpec::exit()
    };
    assert_eq!(
        live.wait(&t, &working, quick()).unwrap_err().kind,
        ErrorKind::Protocol
    );
    let none = WaitSpec {
        timeout_ms: 0,
        ..WaitSpec::exit()
    };
    assert_eq!(
        live.wait(&t, &none, quick()).unwrap_err().kind,
        ErrorKind::Protocol
    );
    assert_eq!(rig.of("terminal.wait").len(), calls);

    let (_rig, old) = start(hello(&["terminal.wait"]));
    assert!(!old.supports(CommandName::Wait));
    let error = old
        .wait(
            &old.terminal("herdr:t3").unwrap(),
            &WaitSpec::exit(),
            quick(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
}

/// A core that does not list a method answers `Unsupported` and nothing goes on the wire.
// TEST:commands_herdr[an_unsupported_command_sends_nothing]
#[test]
fn an_unsupported_command_sends_nothing() {
    let (rig, live) = start(hello(&["terminal.interrupt", "terminal.keep"]));
    let t = t1(&live);
    assert!(!live.supports(CommandName::Interrupt));
    assert!(!live.supports(CommandName::Keep));
    assert!(live.supports(CommandName::Kill));

    let error = live
        .execute(
            &Command::Interrupt {
                terminal: t.clone(),
            },
            quick(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    // A direct method call is refused by the same check, whatever `supports` says.
    let error = live.keep(&t, true, quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert!(rig.of("terminal.interrupt").is_empty());
    assert!(rig.of("terminal.keep").is_empty());
}

/// herdr-core keeps its layout in a document the client writes, so no terminal command changes it: `layout` is
/// unsupported whatever the core lists, and not one call goes on the wire.
// TEST:commands_herdr[layout_is_unsupported_and_sends_nothing]
#[test]
fn layout_is_unsupported_and_sends_nothing() {
    let (rig, live) = start(hello(&[]));
    let t = t1(&live);
    assert!(!live.supports(CommandName::Layout));
    let action = LayoutAction::NewWindow { terminal: t };
    let error = live
        .execute(
            &Command::Layout {
                action: action.clone(),
            },
            quick(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    // The direct method answers the same.
    let error = live.layout(&action, quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    // Starting the connection asked what a core has; nothing else was asked, and no layout call was made.
    let asked: Vec<String> = rig
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|(m, _)| m.clone())
        .collect();
    assert!(
        asked.iter().all(|m| !m.starts_with("workspace.")
            && !m.starts_with("tab.")
            && !m.starts_with("pane.")),
        "{asked:?}"
    );
}

/// The three read-only commands of phase 3 reach the core as its own calls, and what is wrong with a request is
/// refused before anything is sent.
// TEST:commands_herdr[machines_files_and_documents_are_read]
#[test]
fn machines_files_and_documents_are_read() {
    let (rig, live) = start(hello(&[]));
    let run = |command: Command| live.execute(&command, quick()).unwrap();

    // The host comes first, then the added machine; a machine entry has no terminals to show.
    let Reply::MachineLs(machines) = run(Command::MachineLs) else {
        panic!("not a machine list")
    };
    let names: Vec<&str> = machines.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["fake", "box"]);
    assert_eq!(machines[0].origin, Origin::Host);
    assert_eq!(machines[1].id, "box-id");
    assert_eq!(machines[1].version.as_deref(), Some("1.2.3"));

    // A file on the core's own machine: no `on` goes on the wire. The lines are the core's, with line ends.
    let file = ReadFile {
        path: "/etc/motd".into(),
        cwd: None,
        offset: Some(1),
        limit: Some(2),
    };
    let Reply::FileRead(text) = run(Command::FileRead {
        on: None,
        file: file.clone(),
    }) else {
        panic!("not a file text")
    };
    assert_eq!(
        (text.text.as_str(), text.first, text.last, text.lines),
        ("a\nb\n", 1, 2, 5)
    );
    assert_eq!(
        rig.of("file.read"),
        [json!({"path": "/etc/motd", "offset": 1, "limit": 2})]
    );

    // A file on an added machine is asked for by that machine's name or id, as it is typed.
    run(Command::FileRead {
        on: Some("box".into()),
        file: ReadFile {
            path: "x".into(),
            cwd: Some("/srv".into()),
            offset: None,
            limit: None,
        },
    });
    assert_eq!(
        rig.of("file.read")[1],
        json!({"path": "x", "cwd": "/srv", "on": "box"})
    );

    // A document keeps its version; one that was never written has a `null` value.
    let Reply::DocGet(note) = run(Command::DocGet {
        on: None,
        name: "notes".into(),
    }) else {
        panic!("not a document")
    };
    assert_eq!((note.version, note.value), (3, json!({"a": 1})));
    let Reply::DocGet(none) = run(Command::DocGet {
        on: Some("box".into()),
        name: "other".into(),
    }) else {
        panic!("not a document")
    };
    assert!(!none.exists());
    assert_eq!(
        rig.of("doc.get"),
        [
            json!({"name": "notes"}),
            json!({"name": "other", "on": "box"})
        ]
    );

    // What cannot work is refused by the library, and not one more file or document call is made.
    for (on, path, offset) in [
        (None, "", None),
        (None, "x", Some(0)),
        (Some(""), "x", None),
    ] {
        let error = live
            .read_file(
                on,
                &ReadFile {
                    path: path.into(),
                    cwd: None,
                    offset,
                    limit: None,
                },
                quick(),
            )
            .unwrap_err();
        assert_eq!(
            error.kind,
            ErrorKind::Protocol,
            "{on:?} {path:?} {offset:?}"
        );
    }
    assert_eq!(
        live.document(Some(""), "notes", quick()).unwrap_err().kind,
        ErrorKind::Protocol
    );
    assert_eq!(rig.of("file.read").len(), 2);
    assert_eq!(rig.of("doc.get").len(), 2);
}

/// A document is written with the version the caller read: the core gets that version and the value, a stale version
/// is a conflict, and what cannot be written is refused before anything is sent.
// TEST:commands_herdr[a_document_is_written_only_with_its_version]
#[test]
fn a_document_is_written_only_with_its_version() {
    let (rig, live) = start(hello(&[]));
    let set = |on: Option<&str>, version: u64, value: Value| {
        live.execute(
            &Command::DocSet {
                on: on.map(str::to_owned),
                name: "notes".into(),
                version,
                value,
            },
            quick(),
        )
    };

    // The answer has the new version and the value that was written.
    let Reply::DocSet(written) = set(None, 3, json!({"a": 2})).unwrap() else {
        panic!("not a document")
    };
    assert_eq!((written.version, written.value), (4, json!({"a": 2})));
    // On an added machine the typed name goes on the wire as it is; a first write names version 0.
    set(Some("box"), 0, json!([1])).unwrap();
    assert_eq!(
        rig.of("doc.set"),
        [
            json!({"name": "notes", "value": {"a": 2}, "version": 3}),
            json!({"name": "notes", "value": [1], "version": 0, "on": "box"})
        ]
    );

    // A version that is no longer current is a conflict and nothing is retried.
    let stale = set(None, 9, json!({})).unwrap_err();
    assert_eq!(stale.kind, ErrorKind::Conflict);
    assert_eq!(rig.of("doc.set").len(), 3);

    // A `null` would delete the document, an empty machine is no machine, and a value over the core's 1 MiB is too big:
    // each is refused here and none of them reaches the core.
    let too_big = json!("x".repeat(1 << 20));
    for (on, value) in [
        (None, Value::Null),
        (Some(""), json!(1)),
        (None, too_big.clone()),
    ] {
        let error = set(on, 1, value).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Protocol, "{on:?}");
        assert_eq!(error.action, Some(ActionRequired::InvalidInput));
    }
    assert_eq!(rig.of("doc.set").len(), 3);
    // A value that serializes to exactly 1 MiB is still sent (two bytes of the text are its quotes).
    set(None, 1, json!("x".repeat((1 << 20) - 2))).unwrap();
    assert_eq!(rig.of("doc.set").len(), 4);
}

/// A core that lacks `doc.set` is unsupported for that command alone, and nothing is sent for it.
// TEST:commands_herdr[a_core_without_doc_set_is_unsupported_for_it_alone]
#[test]
fn a_core_without_doc_set_is_unsupported_for_it_alone() {
    let (rig, live) = start(hello(&["doc.set"]));
    assert!(!live.supports(CommandName::DocSet));
    assert!(live.supports(CommandName::DocGet));
    let error = live
        .execute(
            &Command::DocSet {
                on: None,
                name: "notes".into(),
                version: 0,
                value: json!(1),
            },
            quick(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert!(rig.of("doc.set").is_empty());
}

/// A file is edited by exact text on the machine the command names: the replacements go to the core in the order they
/// were given, the answer is the path and the size, and a text that is not found once is a conflict. A relative path
/// with no folder to start from is refused before the core is asked (D41).
// TEST:commands_herdr[a_file_is_edited_by_exact_text]
#[test]
fn a_file_is_edited_by_exact_text() {
    let (rig, live) = start(hello(&[]));
    assert!(live.supports(CommandName::FileEdit));
    let edit = |on: Option<&str>, path: &str, cwd: Option<&str>, old: &str| Command::FileEdit {
        on: on.map(str::to_owned),
        edit: EditFile {
            path: path.into(),
            cwd: cwd.map(str::to_owned),
            edits: vec![TextEdit {
                old: old.into(),
                new: "new".into(),
            }],
        },
    };
    // An absolute path needs no folder; the core's own machine has no `on`.
    let Reply::FileEdit(saved) = live
        .execute(&edit(None, "/etc/motd", None, "old"), quick())
        .unwrap()
    else {
        panic!("not a saved file")
    };
    assert_eq!(saved.bytes, 7);
    // A relative path with a folder goes as it was typed, on an added machine with `on`.
    live.execute(&edit(Some("box"), "a.txt", Some("/srv"), "old"), quick())
        .unwrap();
    assert_eq!(
        rig.of("file.edit"),
        [
            json!({"path": "/etc/motd", "edits": [{"old": "old", "new": "new"}]}),
            json!({"path": "a.txt", "cwd": "/srv", "edits": [{"old": "old", "new": "new"}], "on": "box"})
        ]
    );
    // A text found twice is a conflict and is not retried.
    let twice = live
        .execute(&edit(None, "twice", Some("/srv"), "old"), quick())
        .unwrap_err();
    assert_eq!(twice.kind, ErrorKind::Conflict);
    assert_eq!(rig.of("file.edit").len(), 3);

    // None of these reaches the core: a path with no start, an empty folder, an empty path, an empty machine, an empty
    // old text, and no replacement.
    let none = Command::FileEdit {
        on: None,
        edit: EditFile {
            path: "/x".into(),
            cwd: None,
            edits: vec![],
        },
    };
    for (what, command) in [
        ("relative, no folder", edit(None, "a.txt", None, "old")),
        ("a home path, no folder", edit(None, "~/a.txt", None, "old")),
        ("empty folder", edit(None, "a.txt", Some(""), "old")),
        ("empty path", edit(None, "", Some("/srv"), "old")),
        ("empty machine", edit(Some(""), "/x", None, "old")),
        ("empty old text", edit(None, "/x", None, "")),
        ("no replacement", none),
    ] {
        let error = live.execute(&command, quick()).unwrap_err();
        assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{what}");
    }
    assert_eq!(rig.of("file.edit").len(), 3, "a refusal sent a call");
}

/// A core that lacks `file.edit` (an older one) is unsupported for that command alone, and nothing is sent for it.
// TEST:commands_herdr[a_core_without_file_edit_is_unsupported_for_it_alone]
#[test]
fn a_core_without_file_edit_is_unsupported_for_it_alone() {
    let (rig, live) = start(hello(&["file.edit"]));
    assert!(!live.supports(CommandName::FileEdit));
    assert!(live.supports(CommandName::FileRead));
    let error = live
        .edit_file(
            None,
            &EditFile {
                path: "/x".into(),
                cwd: None,
                edits: vec![TextEdit {
                    old: "a".into(),
                    new: "b".into(),
                }],
            },
            quick(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert!(rig.of("file.edit").is_empty());
}

/// A core that lacks `file.read` (an older one) is unsupported for that command alone, and nothing is sent for it.
// TEST:commands_herdr[a_core_without_file_read_is_unsupported_for_it_alone]
#[test]
fn a_core_without_file_read_is_unsupported_for_it_alone() {
    let (rig, live) = start(hello(&["file.read"]));
    assert!(!live.supports(CommandName::FileRead));
    assert!(live.supports(CommandName::MachineLs));
    assert!(live.supports(CommandName::DocGet));
    let error = live
        .read_file(
            None,
            &ReadFile {
                path: "x".into(),
                cwd: None,
                offset: None,
                limit: None,
            },
            quick(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert!(rig.of("file.read").is_empty());
}

/// A file is written as base64 in the core's own call, a file that is there is asked about first and is not replaced
/// unless the request says so, and what cannot work is refused before the core is asked at all (D42).
// TEST:commands_herdr[a_file_is_written_when_it_is_not_there]
#[test]
fn a_file_is_written_when_it_is_not_there() {
    let (rig, live) = start(hello(&[]));
    assert!(live.supports(CommandName::FileWrite));
    let write = |on: Option<&str>, path: &str, cwd: Option<&str>, replace: bool, data: &str| {
        Command::FileWrite {
            on: on.map(str::to_owned),
            file: WriteFile {
                path: path.into(),
                cwd: cwd.map(str::to_owned),
                replace,
            },
            data_base64: data.into(),
        }
    };
    // A file that is not there is written: the core is asked about it with one line, then written. The four bytes
    // 0x89 0x50 0x4e 0x47.
    let Reply::FileWrite(saved) = live
        .execute(&write(None, "/srv/fresh", None, false, "iVBORw=="), quick())
        .unwrap()
    else {
        panic!("not a saved file")
    };
    assert_eq!(saved.bytes, 4);
    assert_eq!(
        rig.of("file.read"),
        [json!({"path": "/srv/fresh", "limit": 1})]
    );
    assert_eq!(
        rig.of("file.write"),
        [json!({"path": "/srv/fresh", "data": "iVBORw=="})]
    );

    // A file that is there is a conflict that names what to do, and nothing more is written.
    let there = live
        .execute(&write(None, "/srv/there", None, false, "iVBORw=="), quick())
        .unwrap_err();
    assert_eq!(there.kind, ErrorKind::Conflict);
    assert_eq!(there.action, Some(ActionRequired::FileExists));
    assert_eq!(rig.of("file.read").len(), 2);
    assert_eq!(rig.of("file.write").len(), 1);

    // With `replace` the core is not asked first; a relative path goes as it was typed, on an added machine with `on`,
    // and an empty file is allowed.
    live.execute(
        &write(Some("box"), "a.bin", Some("/srv"), true, "iVBORw=="),
        quick(),
    )
    .unwrap();
    let Reply::FileWrite(empty) = live
        .execute(&write(None, "/srv/there", None, true, ""), quick())
        .unwrap()
    else {
        panic!("not a saved file")
    };
    assert_eq!(empty.bytes, 0);
    assert_eq!(rig.of("file.read").len(), 2, "a replace asked first");
    assert_eq!(
        rig.of("file.write")[1],
        json!({"path": "a.bin", "data": "iVBORw==", "cwd": "/srv", "on": "box"})
    );
    assert_eq!(rig.of("file.write").len(), 3);

    // None of these reaches the core: a path with no start, a home path, an empty folder, an empty path, an empty
    // machine, damaged base64 and too many bytes.
    for (what, command) in [
        (
            "relative, no folder",
            write(None, "a.bin", None, true, "AAEC"),
        ),
        (
            "a home path, no folder",
            write(None, "~/a.bin", None, true, "AAEC"),
        ),
        ("empty folder", write(None, "a.bin", Some(""), true, "AAEC")),
        ("empty path", write(None, "", Some("/srv"), true, "AAEC")),
        ("empty machine", write(Some(""), "/x", None, true, "AAEC")),
        (
            "damaged base64",
            write(None, "/x", None, true, "not base64!"),
        ),
    ] {
        let error = live.execute(&command, quick()).unwrap_err();
        assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{what}");
    }
    let too_big = vec![0u8; (8 << 20) + 1];
    let error = live
        .write_file(
            None,
            &WriteFile {
                path: "/x".into(),
                replace: true,
                ..WriteFile::default()
            },
            &too_big,
            quick(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::LimitExceeded);
    assert_eq!(rig.of("file.write").len(), 3, "a refusal sent a call");
    assert_eq!(rig.of("file.read").len(), 2, "a refusal sent a question");
}

/// A core without `file.write` (an older one) is unsupported for that command alone, and nothing is sent for it,
/// not even the question about the file.
// TEST:commands_herdr[a_core_without_file_write_is_unsupported_for_it_alone]
#[test]
fn a_core_without_file_write_is_unsupported_for_it_alone() {
    let (rig, live) = start(hello(&["file.write"]));
    assert!(!live.supports(CommandName::FileWrite));
    assert!(live.supports(CommandName::FileEdit));
    let error = live
        .write_file(
            None,
            &WriteFile {
                path: "/x".into(),
                ..WriteFile::default()
            },
            b"a",
            quick(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert!(rig.of("file.write").is_empty());
    assert!(rig.of("file.read").is_empty());
}

/// A file is put beside a terminal as base64 in the core's own call, and the path that comes back is the answer. What
/// cannot work is refused before anything is sent: damaged base64, a name with a folder, too many bytes, a Rex terminal.
// TEST:commands_herdr[a_file_is_put_beside_a_terminal]
#[test]
fn a_file_is_put_beside_a_terminal() {
    let (rig, live) = start(hello(&[]));
    assert!(live.supports(CommandName::Put));
    let t = t1(&live);
    let put = |name: &str, data_base64: &str| Command::Put {
        terminal: t.clone(),
        name: name.into(),
        data_base64: data_base64.into(),
    };
    // The six bytes 0, 1, 2, 3, 250, 251.
    let Reply::Put(saved) = live.execute(&put("shot.png", "AAECA/r7"), quick()).unwrap() else {
        panic!("not a saved file")
    };
    assert_eq!(
        saved,
        FileSaved {
            path: "/tmp/dogr/shot.png".into(),
            bytes: 6
        }
    );
    assert_eq!(
        rig.of("terminal.put"),
        [json!({"terminal": "t1", "name": "shot.png", "data": "AAECA/r7"})]
    );

    // An empty file is allowed.
    let Reply::Put(empty) = live.execute(&put("empty", ""), quick()).unwrap() else {
        panic!("not a saved file")
    };
    assert_eq!(empty.bytes, 0);
    assert_eq!(rig.of("terminal.put").len(), 2);

    // Each of these is refused before the core is asked.
    for (what, command) in [
        ("damaged base64", put("a.png", "not base64!")),
        ("no name", put("", "AAEC")),
        ("a folder in the name", put("a/b.png", "AAEC")),
    ] {
        let error = live.execute(&command, quick()).unwrap_err();
        assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{what}");
    }
    let too_big = vec![0u8; (8 << 20) + 1];
    let error = live.put(&t, "big.bin", &too_big, quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::LimitExceeded);
    let rex = Terminal::Rex {
        session: "session:1".into(),
        block: "block:1".into(),
    };
    let error = live.put(&rex, "x", &[1], quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert_eq!(rig.of("terminal.put").len(), 2, "a refusal sent a call");
}

/// A core without `terminal.put` is unsupported for that command alone, and nothing is sent for it.
// TEST:commands_herdr[a_core_without_put_is_unsupported_for_it_alone]
#[test]
fn a_core_without_put_is_unsupported_for_it_alone() {
    let (rig, live) = start(hello(&["terminal.put"]));
    assert!(!live.supports(CommandName::Put));
    assert!(live.supports(CommandName::Send));
    let error = live
        .execute(
            &Command::Put {
                terminal: t1(&live),
                name: "x".into(),
                data_base64: "AAEC".into(),
            },
            quick(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert!(rig.of("terminal.put").is_empty());
}

/// The four history commands reach a backend that has the stored history as its own calls, with the grid and the
/// terminal's own address, and the answers name the command; a backend that lacks the history says `Unsupported` for
/// them alone, whether it lacks the methods or only the feature that announces them.
// TEST:commands_herdr[the_history_commands_reach_the_backend_and_are_refused_by_a_core_without_them]
#[test]
fn the_history_commands_reach_the_backend_and_are_refused_by_a_core_without_them() {
    let size = Size { cols: 80, rows: 24 };
    let (rig, live) = start(dogr_hello(&[]));
    let t = t1(&live);
    for name in [
        CommandName::HistoryInfo,
        CommandName::History,
        CommandName::HistoryCopy,
        CommandName::HistorySearch,
    ] {
        assert!(live.supports(name), "{}", name.as_str());
    }
    let Reply::HistoryInfo(metrics) = live
        .execute(
            &Command::HistoryInfo {
                terminal: t.clone(),
                size,
            },
            quick(),
        )
        .unwrap()
    else {
        panic!("not the counts")
    };
    assert_eq!(metrics.state, HistoryState::Ok);
    assert_eq!(metrics.total_visual_rows, Some(120));
    assert_eq!(
        rig.of("terminal.history.metrics"),
        [json!({"terminal": "t1", "cols": 80, "rows": 24})]
    );

    let Reply::History(page) = live
        .execute(
            &Command::History {
                terminal: t.clone(),
                size,
                fetch: HistoryFetch::new(HistoryTarget::newest()),
            },
            quick(),
        )
        .unwrap()
    else {
        panic!("not a page")
    };
    assert!(page.rows.is_empty() && !page.has_more_before);
    let fetched = rig.of("terminal.history.fetch");
    assert_eq!(fetched.len(), 1);
    assert_eq!(fetched[0]["terminal"], "t1");
    assert_eq!(fetched[0]["cols"], 80);
    assert!(fetched[0].get("target").is_some());

    // The copy carries the width only; the text comes back in its own wrapper.
    let range = HistoryRange {
        start: HistoryAnchor::line(40),
        start_col: 2,
        end: HistoryAnchor::line(41),
        end_col: 9,
    };
    assert_eq!(
        live.execute(
            &Command::HistoryCopy {
                terminal: t.clone(),
                cols: 80,
                range,
            },
            quick(),
        )
        .unwrap(),
        Reply::HistoryCopy(HistoryCopied {
            text: "ror\nsecond".into()
        })
    );
    assert_eq!(rig.of("terminal.history.copy")[0]["cols"], 80);

    let Reply::HistorySearch(found) = live
        .execute(
            &Command::HistorySearch {
                terminal: t.clone(),
                search: HistorySearch::new("needle"),
            },
            quick(),
        )
        .unwrap()
    else {
        panic!("not a search page")
    };
    assert!(found.done && found.items.is_empty());
    assert_eq!(
        rig.of("terminal.history.search"),
        [json!({"terminal": "t1", "query": "needle"})]
    );
    // The fake core ends when the connection does, so the live end goes first.
    drop(live);
    drop(rig);

    // Plain herdr-core lists none of it: all four are refused alone, and nothing goes on the wire.
    // A backend that lists the methods but runs with no stored history (the feature is left out) is refused too, and
    // so is one that lacks only the search.
    for (hello, refused) in [
        (
            hello(&[]),
            vec![
                CommandName::HistoryInfo,
                CommandName::History,
                CommandName::HistoryCopy,
                CommandName::HistorySearch,
            ],
        ),
        (
            dogr_hello(&["paged_history", "disk_search"]),
            vec![
                CommandName::HistoryInfo,
                CommandName::History,
                CommandName::HistoryCopy,
                CommandName::HistorySearch,
            ],
        ),
        (
            dogr_hello(&["terminal.history.search"]),
            vec![CommandName::HistorySearch],
        ),
    ] {
        let (rig, live) = start(hello);
        let t = t1(&live);
        assert!(live.supports(CommandName::Read));
        for name in refused {
            assert!(!live.supports(name), "{}", name.as_str());
            let command = match name {
                CommandName::HistoryInfo => Command::HistoryInfo {
                    terminal: t.clone(),
                    size,
                },
                CommandName::History => Command::History {
                    terminal: t.clone(),
                    size,
                    fetch: HistoryFetch::new(HistoryTarget::newest()),
                },
                CommandName::HistoryCopy => Command::HistoryCopy {
                    terminal: t.clone(),
                    cols: 80,
                    range: HistoryRange {
                        start: HistoryAnchor::line(1),
                        start_col: 0,
                        end: HistoryAnchor::line(1),
                        end_col: 1,
                    },
                },
                _ => Command::HistorySearch {
                    terminal: t.clone(),
                    search: HistorySearch::new("x"),
                },
            };
            let error = live.execute(&command, quick()).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Unsupported, "{}", name.as_str());
        }
        for method in [
            "terminal.history.metrics",
            "terminal.history.fetch",
            "terminal.history.copy",
            "terminal.history.search",
        ] {
            assert!(rig.of(method).is_empty(), "{method}");
        }
    }
}

/// A text address becomes the core's own address; another backend's address is refused.
// TEST:commands_herdr[a_terminal_address_is_read_from_text]
#[test]
fn a_terminal_address_is_read_from_text() {
    let (_rig, live) = start(hello(&[]));
    let native = |text: &str| match live.terminal(text).unwrap() {
        Terminal::Herdr(PaneId(object)) => {
            (object.machine.machine.as_str().to_owned(), object.native)
        }
        other => panic!("not a herdr-core terminal: {other:?}"),
    };
    assert_eq!(native("herdr:t7"), ("core-1".into(), "t7".into()));
    assert_eq!(native("t7"), ("core-1".into(), "t7".into()));
    assert_eq!(native("herdr:box/t7"), ("box".into(), "box/t7".into()));
    for bad in ["", "herdr:", "rex:session:1/block:2", "t 7"] {
        let error = live.terminal(bad).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Protocol, "{bad:?}");
    }
    // The text form of what was read is the text that was typed.
    assert_eq!(live.terminal("t7").unwrap().to_string(), "herdr:t7");
}

/// A label command with no label, and a key command with no key, are refused before the wire.
// TEST:commands_herdr[a_label_command_without_labels_is_refused, a_keys_command_without_keys_is_refused]
#[test]
fn empty_label_and_key_lists_are_refused() {
    let (rig, live) = start(hello(&[]));
    let t = t1(&live);
    let error = live.label(&t, &[], quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
    let error = live.keys(&t, &[], quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
    assert!(rig.of("terminal.label").is_empty());
    assert!(rig.of("terminal.keys").is_empty());
}

/// The core always presses Enter after a send, so a send without it is refused, not sent with Enter anyway.
// TEST:commands_herdr[send_without_submit_is_unsupported]
#[test]
fn send_without_submit_is_unsupported() {
    let (rig, live) = start(hello(&[]));
    let error = live.send(&t1(&live), "x", false, quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert!(rig.of("terminal.send").is_empty());
}

/// A Rex terminal is never sent to the core, and a missing terminal is `NotFound`.
// TEST:commands_herdr[a_foreign_terminal_is_refused, a_missing_terminal_is_not_found]
#[test]
fn a_foreign_or_missing_terminal_is_refused() {
    let (rig, live) = start(hello(&[]));
    let rex = Terminal::Rex {
        session: "session:1".into(),
        block: "block:1".into(),
    };
    for result in [
        live.kill(&rex, quick()),
        live.send(&rex, "x", true, quick()),
        live.keys(
            &rex,
            &[Key::plain(dogr_shell::commands::KeyCode::Enter)],
            quick(),
        ),
    ] {
        assert_eq!(result.unwrap_err().kind, ErrorKind::Unsupported);
    }
    assert!(rig.of("terminal.kill").is_empty());
    let missing = live.terminal("t404").unwrap();
    assert_eq!(
        live.get(&missing, quick()).unwrap_err().kind,
        ErrorKind::NotFound
    );
}

/// A machine is added by an ssh destination, then connected and removed by the name or the id that `machine ls` shows;
/// each is one call of the core's own, and the host machine is refused for both of the last two.
// TEST:commands_herdr[a_machine_is_added_connected_and_removed]
#[test]
fn a_machine_is_added_connected_and_removed() {
    let (rig, live) = start(hello(&[]));
    assert!(live.supports(CommandName::MachineAdd));
    assert!(live.supports(CommandName::MachineRm));
    assert!(live.supports(CommandName::MachineConnect));
    let run = |command: Command| live.execute(&command, quick()).unwrap();

    // The request reaches the core with only the fields that were set, and the answer is a machine entry.
    let Reply::MachineAdd(added) = run(Command::MachineAdd {
        add: MachineAdd {
            target: Some("me@new".into()),
            name: Some("new".into()),
            session: Some("work".into()),
            temporary: true,
            ..MachineAdd::default()
        },
    }) else {
        panic!("not an add")
    };
    assert_eq!((added.name.as_str(), added.id.as_str()), ("new", "new-id"));
    assert_eq!(added.origin, Origin::Proxied);
    assert_eq!(
        rig.of("machine.add"),
        [json!({"target": "me@new", "name": "new", "session": "work", "temporary": true})]
    );

    // The name that `machine ls` shows and the id both find the machine; the core is asked by its name.
    let Reply::MachineConnect(connected) = run(Command::MachineConnect {
        machine: "box".into(),
    }) else {
        panic!("not a connect")
    };
    assert_eq!(connected.link, Some(LinkState::Connected));
    assert!(matches!(
        run(Command::MachineRm {
            machine: "box-id".into()
        }),
        Reply::MachineRm
    ));
    assert_eq!(rig.of("machine.connect"), [json!({"machine": "box"})]);
    assert_eq!(rig.of("machine.rm"), [json!({"machine": "box"})]);

    // The core's own machine is not an added one; a machine nobody has is not found. Neither reaches the core.
    for (text, kind) in [
        ("fake", ErrorKind::Unsupported),
        ("nobody", ErrorKind::NotFound),
    ] {
        for command in [
            Command::MachineRm {
                machine: text.into(),
            },
            Command::MachineConnect {
                machine: text.into(),
            },
        ] {
            let error = live.execute(&command, quick()).unwrap_err();
            assert_eq!(error.kind, kind, "{text}: {error}");
        }
    }
    assert_eq!(rig.of("machine.rm").len(), 1);
    assert_eq!(rig.of("machine.connect").len(), 1);
}

/// A request that gives no way, two ways, an empty text or a field of Rex is refused before the core hears of it, and
/// each refusal asks the person to change the request.
// TEST:commands_herdr[a_machine_request_with_a_field_of_the_other_backend_is_refused]
#[test]
fn a_machine_request_with_a_field_of_the_other_backend_is_refused() {
    let (rig, live) = start(hello(&[]));
    let target = || MachineAdd {
        target: Some("me@new".into()),
        ..MachineAdd::default()
    };
    for (add, why) in [
        (MachineAdd::default(), "neither way"),
        (
            MachineAdd {
                via: Some("provider ssh".into()),
                ..target()
            },
            "both ways",
        ),
        (
            MachineAdd {
                via: Some("provider ssh".into()),
                target: None,
                ..MachineAdd::default()
            },
            "a command without a name",
        ),
        (
            MachineAdd {
                endpoints: vec!["studio.example.test".into()],
                ..target()
            },
            "an address of Rex",
        ),
        (
            MachineAdd {
                target: Some(String::new()),
                ..MachineAdd::default()
            },
            "an empty target",
        ),
    ] {
        let error = live.machine_add(&add, quick()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Protocol, "{why}: {error}");
        assert_eq!(
            error.action,
            Some(dogr_shell::ActionRequired::InvalidInput),
            "{why}"
        );
    }
    assert!(rig.of("machine.add").is_empty(), "nothing was sent");

    // A command with a name goes through.
    live.machine_add(
        &MachineAdd {
            via: Some("provider ssh".into()),
            name: Some("sandbox".into()),
            ..MachineAdd::default()
        },
        quick(),
    )
    .unwrap();
    assert_eq!(
        rig.of("machine.add"),
        [json!({"via": "provider ssh", "name": "sandbox"})]
    );
}

/// A core that does not list `machine.add` is unsupported for the add alone, and nothing is sent.
// TEST:commands_herdr[a_core_without_machine_add_is_unsupported_for_it_alone]
#[test]
fn a_core_without_machine_add_is_unsupported_for_it_alone() {
    let (rig, live) = start(hello(&["machine.add"]));
    assert!(!live.supports(CommandName::MachineAdd));
    assert!(live.supports(CommandName::MachineRm));
    let error = live
        .execute(
            &Command::MachineAdd {
                add: MachineAdd {
                    target: Some("me@new".into()),
                    ..MachineAdd::default()
                },
            },
            quick(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert!(rig.of("machine.add").is_empty());
}

/// A machine is renamed by the name or the id that `machine ls` shows; the core is asked by the name it has now, the
/// answer keeps the id, an empty name is refused before the core hears of it, a taken name is a conflict of its own
/// kind, and the core's own machine and an unknown one are refused without a call.
// TEST:commands_herdr[a_machine_is_renamed]
#[test]
fn a_machine_is_renamed() {
    let (rig, live) = start(hello(&[]));
    assert!(live.supports(CommandName::MachineRename));
    let rename = |machine: &str, name: &str| {
        live.execute(
            &Command::MachineRename {
                machine: machine.into(),
                name: name.into(),
            },
            quick(),
        )
    };

    // By the id: the core is asked by the name it has now, and the machine keeps its id under the new name.
    let Reply::MachineRename(renamed) = rename("box-id", "shelf").unwrap() else {
        panic!("not a rename")
    };
    assert_eq!(
        (renamed.name.as_str(), renamed.id.as_str()),
        ("shelf", "box-id")
    );
    assert_eq!(
        rig.of("machine.rename"),
        [json!({"machine": "box", "new_name": "shelf"})]
    );

    // Refused before the core hears of it: an empty name, the core's own machine, a machine nobody has.
    for (machine, name, kind) in [
        ("box", "  ", ErrorKind::Protocol),
        ("fake", "x", ErrorKind::Unsupported),
        ("nobody", "x", ErrorKind::NotFound),
    ] {
        let error = rename(machine, name).unwrap_err();
        assert_eq!(error.kind, kind, "{machine}: {error}");
    }
    assert_eq!(rig.of("machine.rename").len(), 1);

    // A name another machine has: the core says so and the kind tells the person what to change.
    let error = rename("box", "taken").unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict, "{error}");
    assert_eq!(error.action, Some(ActionRequired::NameTaken), "{error}");
}

/// A core without `machine.rename` is unsupported for the rename alone, and nothing is sent.
// TEST:commands_herdr[a_machine_is_renamed]
#[test]
fn a_core_without_machine_rename_is_unsupported_for_it_alone() {
    let (rig, live) = start(hello(&["machine.rename"]));
    assert!(!live.supports(CommandName::MachineRename));
    assert!(live.supports(CommandName::MachineRm));
    let error = live
        .execute(
            &Command::MachineRename {
                machine: "box".into(),
                name: "shelf".into(),
            },
            quick(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported, "{error}");
    assert!(rig.of("machine.rename").is_empty());
}

/// A program is run on the core's own machine or on one by name: the job is checked first, the core gets it in its own
/// words, what the program wrote comes back as text with the exact bytes beside it when they are not text, and a
/// program that fails is an answer, not an error.
// TEST:commands_herdr[a_program_is_run_on_a_machine]
#[test]
fn a_program_is_run_on_a_machine() {
    let (rig, live) = start(hello(&[]));
    assert!(live.supports(CommandName::Exec));
    let exec = |on: Option<&str>, job: ExecJob| {
        live.execute(
            &Command::Exec {
                on: on.map(str::to_owned),
                job,
            },
            quick(),
        )
    };
    let argv = |items: &[&str]| ExecJob {
        argv: items.iter().map(|s| (*s).to_owned()).collect(),
        ..ExecJob::default()
    };

    // On the core's own machine there is no `on`; the answer is the program's text and its time.
    let Reply::Exec(plain) = exec(None, argv(&["echo", "hi"])).unwrap() else {
        panic!("not an exec")
    };
    assert_eq!((plain.stdout.as_str(), plain.code), ("hi\n", Some(0)));
    assert!(plain.success() && plain.stdout_base64.is_none());
    assert_eq!(plain.elapsed_ms, 4);
    assert_eq!(
        rig.of("machine.exec"),
        [json!({"argv": ["echo", "hi"], "timeout": 60.0})]
    );

    // On a machine by name: the core names its machines by that name, and gets the folder, the variables and the input.
    let mut job = argv(&["echo", "hi"]);
    job.cwd = Some("/work".into());
    job.env.insert("A".into(), "1".into());
    job.set_input(b"hi\n");
    job.timeout_ms = Some(2_500);
    exec(Some("box"), job).unwrap();
    assert_eq!(
        rig.of("machine.exec")[1],
        json!({"argv": ["echo", "hi"], "timeout": 2.5, "on": "box", "cwd": "/work",
               "env": {"A": "1"}, "input": "aGkK"})
    );

    // A program that fails is a result: the code and what it wrote are the person's to read.
    let Reply::Exec(bad) = exec(None, argv(&["bad"])).unwrap() else {
        panic!("not an exec")
    };
    assert_eq!((bad.code, bad.stderr.as_str()), (Some(2), "oops"));
    assert!(!bad.success());

    // Bytes that are not text and a cut output are kept and reported, not hidden.
    let Reply::Exec(raw) = exec(None, argv(&["raw"])).unwrap() else {
        panic!("not an exec")
    };
    assert_eq!(raw.stdout_bytes().unwrap(), vec![0xff]);
    assert_eq!(raw.stdout_base64.as_deref(), Some("/w=="));
    assert!(raw.truncated);

    // Refused before the core hears of it: no program, both forms, and an empty machine name.
    let calls = rig.of("machine.exec").len();
    let neither = exec(None, ExecJob::default()).unwrap_err();
    assert_eq!(neither.action, Some(ActionRequired::InvalidInput));
    let mut both = argv(&["ls"]);
    both.line = Some("ls".into());
    assert_eq!(
        exec(None, both).unwrap_err().action,
        Some(ActionRequired::InvalidInput)
    );
    // (A machine the core does not know is the core's to refuse, as for `file read`: the live test checks its words.)
    let empty = exec(Some(""), argv(&["ls"])).unwrap_err();
    assert_eq!(empty.action, Some(ActionRequired::InvalidInput));
    assert_eq!(rig.of("machine.exec").len(), calls);
}

/// A core without `machine.exec` is unsupported for running a program alone, and nothing is sent.
// TEST:commands_herdr[a_program_is_run_on_a_machine]
#[test]
fn a_core_without_machine_exec_is_unsupported_for_it_alone() {
    let (rig, live) = start(hello(&["machine.exec"]));
    assert!(!live.supports(CommandName::Exec));
    assert!(live.supports(CommandName::FileRead));
    let error = live
        .execute(
            &Command::Exec {
                on: None,
                job: ExecJob {
                    argv: vec!["true".into()],
                    ..ExecJob::default()
                },
            },
            quick(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported, "{error}");
    assert!(rig.of("machine.exec").is_empty());
}

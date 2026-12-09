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
use dogr_shell::commands::{Command, CommandName, Key, ReadKind, ReadScope, Reply, Terminals};
use dogr_shell::herdr::HerdrLive;
use dogr_shell::herdr::frame::{self, kind};
use dogr_shell::live::{Route, StartOptions, Terminal};
use dogr_shell::{CallOptions, ConnectionId, ErrorKind, MachineId, PaneId, ScopedMachineId};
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
    ] {
        methods.push(json!(extra));
    }
    methods.retain(|m| !without.contains(&m.as_str().unwrap()));
    hello
}

/// A live terminal record with the two labels that place it.
fn terminal(address: &str) -> Value {
    json!({"address": address, "state": "live", "cols": 80, "rows": 24, "created_ms": 10,
           "labels": {"herdr.space": "work", "herdr.tab": "one"}})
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
                    "terminals": [terminal("t1"), terminal("t2")]})
            }
            "machine.list" => json!({"machines": []}),
            "doc.get" => json!({"value": null, "version": 1}),
            "terminal.run" => json!({"address": "t9"}),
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
